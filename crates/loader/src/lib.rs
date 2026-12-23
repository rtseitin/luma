//! Resource loading for Luma: turning URLs into bytes.
//!
//! [`load`] fetches a [`Url`] and returns its bytes as a [`Resource`].
//! [`resolve`] resolves a reference such as an `href` attribute against a
//! base URL, following the relative resolution algorithm of [RFC 3986
//! §5][rfc3986] as refined by the [WHATWG URL Standard][whatwg-url].
//! [`url_from_cli_arg`] turns a command-line argument, which may be either a
//! URL or a filesystem path, into an absolute URL.
//!
//! URL parsing and resolution are delegated to the [`url`] crate, which
//! implements the WHATWG URL Standard; nothing here hand-rolls URL syntax.
//!
//! [rfc3986]: https://www.rfc-editor.org/rfc/rfc3986#section-5
//! [whatwg-url]: https://url.spec.whatwg.org/
//! [rfc2397]: https://www.rfc-editor.org/rfc/rfc2397
//!
//! `file`, `http`, `https`, and `data` ([RFC 2397][rfc2397]) URLs are
//! supported. HTTP requests go
//! through [ureq] with rustls for TLS: redirects are followed (up to
//! [`http::MAX_REDIRECTS`]), every request has a [`http::TIMEOUT`], and
//! `User-Agent` is [`http::USER_AGENT`]. A loaded [`Resource`]'s URL is
//! the final one after redirects, which is what relative references in it
//! resolve against.
//!
//! # Simplifications
//!
//! - Every other scheme fails with [`LoadError::UnsupportedScheme`].
//! - The content type of a file is guessed from its extension.
//! - Text is always decoded as UTF-8 ([`Resource::text`]), lossily. A
//!   `charset` in an HTTP `Content-Type` is recorded in
//!   [`Resource::charset`] but not used to decode, so pages in legacy
//!   encodings such as `windows-1252` show replacement characters for
//!   non-ASCII text. There is no charset sniffing and `<meta charset>` is
//!   ignored.
//! - No caching. [`load`] is a `GET` for which a non-2xx response is an
//!   error ([`LoadError::Http`]); [`fetch`] can also `POST` a form and
//!   returns error responses with their bodies, as navigations need.
//!   Cookies live in memory for the life of the process ([`cookies`]).

use std::borrow::Cow;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

pub use url::Url;

pub mod cookies;
pub mod http;
pub mod replay;

/// A loaded resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// The URL the bytes were loaded from. Relative references inside the
    /// resource resolve against this.
    pub url: Url,
    /// The raw contents.
    pub bytes: Vec<u8>,
    /// MIME type, e.g. `text/html`, if known. Lowercase, without
    /// parameters.
    pub content_type: Option<String>,
    /// The `charset` parameter of an HTTP `Content-Type`, lowercased, if
    /// there was one. Informational only: see [`Resource::text`].
    pub charset: Option<String>,
}

impl Resource {
    /// The contents decoded as UTF-8, with invalid sequences replaced by
    /// U+FFFD and a leading byte order mark removed. This ignores
    /// [`Resource::charset`].
    pub fn text(&self) -> Cow<'_, str> {
        let bytes = self
            .bytes
            .strip_prefix(b"\xEF\xBB\xBF")
            .unwrap_or(&self.bytes);
        String::from_utf8_lossy(bytes)
    }

    /// The declared charset, if it is one that [`Resource::text`] will
    /// decode wrongly: anything other than UTF-8 or its ASCII subset.
    pub fn unsupported_charset(&self) -> Option<&str> {
        let label = self.charset.as_deref()?;
        let utf8 = matches!(
            label.trim(),
            "utf-8" | "utf8" | "unicode-1-1-utf-8" | "us-ascii" | "ascii"
        );
        (!utf8).then_some(label)
    }
}

/// Why a resource could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// Nothing exists at the URL.
    NotFound,
    /// The resource exists but could not be read. Holds the OS error text.
    Io(String),
    /// The URL's scheme is not one this loader handles. Holds the scheme.
    UnsupportedScheme(String),
    /// The server answered with a status outside 200–299, after following
    /// redirects.
    Http {
        /// The HTTP status code, e.g. 404.
        status: u16,
    },
    /// The request failed before a response arrived: DNS, connection, TLS,
    /// timeout, or too many redirects. Holds a description.
    Network(String),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::NotFound => f.write_str("not found"),
            LoadError::Io(msg) => f.write_str(msg),
            LoadError::UnsupportedScheme(scheme) => {
                write!(f, "unsupported URL scheme `{scheme}`")
            }
            LoadError::Http { status } => match status_reason(*status) {
                Some(reason) => write!(f, "HTTP {status} {reason}"),
                None => write!(f, "HTTP {status}"),
            },
            LoadError::Network(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<io::Error> for LoadError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::NotFound => LoadError::NotFound,
            _ => LoadError::Io(e.to_string()),
        }
    }
}

/// The reason phrase for common HTTP status codes.
fn status_reason(status: u16) -> Option<&'static str> {
    Some(match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        410 => "Gone",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => return None,
    })
}

/// Load the resource at `url`.
///
/// This blocks until the resource has loaded or failed; network requests
/// give up after [`http::TIMEOUT`].
pub fn load(url: &Url) -> Result<Resource, LoadError> {
    if matches!(url.scheme(), "http" | "https") {
        return http::load_http(url, None);
    }
    fetch(&Request::get(url.clone())).map(|(r, _)| r)
}

/// Whether the page at `from` may open or load `to`: only local pages (and
/// Luma's own) may reach local files.
pub fn may_open(from: &Url, to: &Url) -> bool {
    to.scheme() != "file" || matches!(from.scheme(), "file" | "about")
}

/// Load a subresource of the page at `page` (a stylesheet, image, or
/// font): like [`load`], with the `Referer` browsers send. Some servers
/// refuse requests without one.
pub fn load_for(url: &Url, page: &Url) -> Result<Resource, LoadError> {
    if !may_open(page, url) {
        return Err(LoadError::Io(
            "a web page may not load local files".to_owned(),
        ));
    }
    if matches!(url.scheme(), "http" | "https") {
        if let Some(hit) = cache::get(url) {
            return Ok(hit);
        }
        let resource = http::load_http(url, Some(page))?;
        cache::put(url, &resource);
        return Ok(resource);
    }
    load(url)
}

/// A cache of subresources ([`load_for`]) for the page being shown, so
/// that looking at a document's resources again (after its scripts
/// changed it) doesn't fetch each one again. Off until [`cache::enable`]
/// is called; whoever turns it on clears it when a new page loads.
pub mod cache {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::{Resource, Url};

    /// The most bytes kept; a full cache stops taking entries.
    const MAX_BYTES: usize = 256 * 1024 * 1024;

    struct Cache {
        entries: HashMap<String, Resource>,
        bytes: usize,
    }

    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

    /// Start caching subresources, with an empty cache.
    pub fn enable() {
        if let Ok(mut cache) = CACHE.lock() {
            *cache = Some(Cache {
                entries: HashMap::new(),
                bytes: 0,
            });
        }
    }

    /// Forget everything cached (a new page is loading). Does nothing if
    /// the cache is off.
    pub fn clear() {
        if let Ok(mut cache) = CACHE.lock()
            && cache.is_some()
        {
            *cache = Some(Cache {
                entries: HashMap::new(),
                bytes: 0,
            });
        }
    }

    pub(crate) fn get(url: &Url) -> Option<Resource> {
        CACHE
            .lock()
            .ok()?
            .as_ref()?
            .entries
            .get(url.as_str())
            .cloned()
    }

    pub(crate) fn put(url: &Url, resource: &Resource) {
        if let Ok(mut cache) = CACHE.lock()
            && let Some(cache) = cache.as_mut()
            && cache.bytes + resource.bytes.len() <= MAX_BYTES
            && !cache.entries.contains_key(url.as_str())
        {
            cache.bytes += resource.bytes.len();
            cache
                .entries
                .insert(url.as_str().to_owned(), resource.clone());
        }
    }
}

/// A request for a document: a `GET`, or a `POST` with a body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Where to send it.
    pub url: Url,
    /// For a `POST`: the `Content-Type` and the body.
    pub body: Option<(String, Vec<u8>)>,
    /// The page the request comes from, for the `Referer` header.
    pub referrer: Option<Url>,
}

impl Request {
    /// A plain `GET`.
    pub fn get(url: Url) -> Self {
        Request {
            url,
            body: None,
            referrer: None,
        }
    }
}

/// Send `request` and return the response with its HTTP status (200 for
/// other schemes), following redirects. Unlike [`load`], an error status
/// is not an error: the response body is what a browser shows.
pub fn fetch(request: &Request) -> Result<(Resource, u16), LoadError> {
    let url = &request.url;
    match url.scheme() {
        "file" => load_file(url).map(|r| (r, 200)),
        "http" | "https" => http::fetch_http(request),
        "data" => load_data(url).map(|r| (r, 200)),
        other => Err(LoadError::UnsupportedScheme(other.to_owned())),
    }
}

/// Send a request made by a page's script. `http` and `https` go to the
/// network; `data:` URLs are decoded; `file:` URLs are read (the caller
/// decides whether the page may). The response has no headers except a
/// `content-type` for the latter two.
pub fn script_request(request: &http::ScriptRequest) -> Result<http::ScriptResponse, LoadError> {
    match request.url.scheme() {
        "http" | "https" => http::script_request(request),
        "data" | "file" => {
            let resource = if request.url.scheme() == "data" {
                load_data(&request.url)?
            } else {
                load_file(&request.url)?
            };
            Ok(http::ScriptResponse {
                url: resource.url,
                status: 200,
                headers: resource
                    .content_type
                    .map(|t| ("content-type".to_owned(), t))
                    .into_iter()
                    .collect(),
                bytes: resource.bytes,
            })
        }
        other => Err(LoadError::UnsupportedScheme(other.to_owned())),
    }
}

/// A `data:` URL: `data:[<mediatype>][;base64],<data>`, its data
/// percent-decoded and, with `;base64`, base64-decoded (whitespace
/// ignored). The media type defaults to `text/plain`.
fn load_data(url: &Url) -> Result<Resource, LoadError> {
    let invalid = || LoadError::Io(format!("malformed data URL `{}`", truncated(url.as_str())));
    let rest = &url.as_str()["data:".len()..];
    let (header, data) = rest.split_once(',').ok_or_else(invalid)?;
    let mut params = header.split(';').map(str::trim);
    let media = params.next().unwrap_or("").to_ascii_lowercase();
    let mut base64 = false;
    let mut charset = None;
    for p in params {
        if p.eq_ignore_ascii_case("base64") {
            base64 = true;
        } else if let Some((k, v)) = p.split_once('=')
            && k.trim().eq_ignore_ascii_case("charset")
        {
            charset = Some(v.trim().trim_matches('"').to_ascii_lowercase());
        }
    }
    let raw = percent_decode(data);
    let bytes = if base64 {
        base64_decode(&raw).ok_or_else(invalid)?
    } else {
        raw
    };
    Ok(Resource {
        url: url.clone(),
        bytes,
        content_type: Some(if media.is_empty() {
            "text/plain".to_owned()
        } else {
            media
        }),
        charset,
    })
}

/// The start of a long URL, for messages.
fn truncated(s: &str) -> String {
    match s.char_indices().nth(64) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// `%XX` escapes to bytes; anything malformed is kept as is.
pub fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// Forgiving base64 (WHATWG Infra): whitespace is skipped, padding is
/// optional; `None` for other invalid input.
fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let mut data: Vec<u8> = input
        .iter()
        .copied()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if data.len().is_multiple_of(4) {
        while data.last() == Some(&b'=') {
            data.pop();
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    for chunk in data.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= value(c)? << (18 - 6 * i);
        }
        let n = chunk.len() - 1;
        for i in 0..n {
            out.push((acc >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

fn load_file(url: &Url) -> Result<Resource, LoadError> {
    let path = url
        .to_file_path()
        .map_err(|()| LoadError::Io(format!("`{url}` is not a local file path")))?;
    let bytes = std::fs::read(&path)?;
    Ok(Resource {
        url: url.clone(),
        bytes,
        content_type: content_type_for(&path).map(str::to_owned),
        charset: None,
    })
}

fn content_type_for(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "html" | "htm" | "xhtml" => "text/html",
        "css" => "text/css",
        "txt" => "text/plain",
        _ => return None,
    })
}

/// Resolve `reference` (e.g. an `href` value) against `base`.
///
/// Absolute references replace the base entirely; relative ones are merged
/// with it, and `.`/`..` segments are removed. Leading and trailing spaces
/// in `reference` are ignored, as in HTML attributes. Returns `None` if the
/// reference cannot be parsed.
pub fn resolve(base: &Url, reference: &str) -> Option<Url> {
    base.join(reference).ok()
}

/// Interpret a command-line argument as a URL.
///
/// An argument that names an existing file is always a path, even if it
/// also looks like a URL. Otherwise, anything that parses as an absolute URL
/// with a scheme longer than one character (so that Windows drive letters
/// like `C:` are not mistaken for schemes) is a URL. Everything else is a
/// path, made absolute against the current directory and canonicalised if it
/// exists, then converted to a `file://` URL.
pub fn url_from_cli_arg(arg: &str) -> Url {
    let path = Path::new(arg);
    if !path.exists()
        && let Ok(url) = Url::parse(arg)
        && url.scheme().len() > 1
    {
        return url;
    }
    file_url(path)
}

fn file_url(path: &Path) -> Url {
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    let absolute = path
        .canonicalize()
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| PathBuf::from("/"));
    Url::from_file_path(&absolute)
        .unwrap_or_else(|()| Url::parse("file:///").expect("`file:///` is a valid URL"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn resolved(base: &str, reference: &str) -> String {
        resolve(&url(base), reference).unwrap().to_string()
    }

    const PAGE: &str = "file:///site/docs/index.html";

    #[test]
    fn resolve_sibling() {
        assert_eq!(resolved(PAGE, "style.css"), "file:///site/docs/style.css");
        assert_eq!(resolved(PAGE, "./style.css"), "file:///site/docs/style.css");
        assert_eq!(
            resolved(PAGE, "css/main.css"),
            "file:///site/docs/css/main.css"
        );
    }

    #[test]
    fn resolve_dot_dot() {
        assert_eq!(resolved(PAGE, "../style.css"), "file:///site/style.css");
        assert_eq!(
            resolved(PAGE, "a/../b/./c.css"),
            "file:///site/docs/b/c.css"
        );
        // `..` cannot climb above the root.
        assert_eq!(resolved(PAGE, "../../../../x.css"), "file:///x.css");
    }

    #[test]
    fn resolve_root_relative() {
        assert_eq!(resolved(PAGE, "/assets/x.css"), "file:///assets/x.css");
    }

    #[test]
    fn resolve_query_and_fragment() {
        assert_eq!(resolved(PAGE, "?v=2"), "file:///site/docs/index.html?v=2");
        assert_eq!(resolved(PAGE, "#top"), "file:///site/docs/index.html#top");
        assert_eq!(
            resolved("file:///a/b.html?q=1#f", "c.css?v=3#x"),
            "file:///a/c.css?v=3#x"
        );
        // A fragment-only reference keeps the base's query.
        assert_eq!(
            resolved("file:///a/b.html?q=1", "#x"),
            "file:///a/b.html?q=1#x"
        );
    }

    #[test]
    fn resolve_empty_reference_is_base_without_fragment() {
        assert_eq!(resolved("file:///a/b.html#f", ""), "file:///a/b.html");
    }

    #[test]
    fn resolve_absolute_overrides_base() {
        assert_eq!(
            resolved(PAGE, "https://example.com/x.css"),
            "https://example.com/x.css"
        );
        assert_eq!(resolved(PAGE, "file:///other.css"), "file:///other.css");
        assert_eq!(
            resolved("https://a.example/p/q", "//b.example/x"),
            "https://b.example/x"
        );
    }

    #[test]
    fn resolve_rfc3986_examples() {
        // RFC 3986 §5.4.1, normal examples.
        let base = "http://a/b/c/d;p?q";
        for (reference, expected) in [
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g/"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("g#s", "http://a/b/c/g#s"),
            (";x", "http://a/b/c/;x"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../..", "http://a/"),
            ("../../g", "http://a/g"),
        ] {
            assert_eq!(
                resolved(base, reference),
                expected,
                "reference {reference:?}"
            );
        }
    }

    #[test]
    fn resolve_against_http_bases() {
        let post = "https://example.com/blog/post?id=7";
        assert_eq!(
            resolved(post, "style.css"),
            "https://example.com/blog/style.css"
        );
        assert_eq!(resolved(post, "/a.css"), "https://example.com/a.css");
        assert_eq!(resolved(post, "../x.css"), "https://example.com/x.css");
        assert_eq!(
            resolved(post, "//cdn.example.net/x.css"),
            "https://cdn.example.net/x.css",
            "scheme-relative references keep https"
        );
        assert_eq!(
            resolved("http://example.com/a/", "b.css"),
            "http://example.com/a/b.css"
        );
        // A bare host has the path `/`.
        assert_eq!(
            resolved("https://example.com", "style.css"),
            "https://example.com/style.css"
        );
        // Ports and userinfo are kept; host case is normalised.
        assert_eq!(
            resolved("http://u@EXAMPLE.com:8080/a/b", "c"),
            "http://u@example.com:8080/a/c"
        );
    }

    #[test]
    fn resolve_trims_whitespace_and_rejects_garbage() {
        assert_eq!(
            resolved(PAGE, "  style.css \n"),
            "file:///site/docs/style.css"
        );
        assert_eq!(resolve(&url("https://a.example/"), "http://[::1"), None);
    }

    #[test]
    fn cli_arg_existing_relative_path() {
        // Tests run with the crate directory as the working directory.
        let u = url_from_cli_arg("Cargo.toml");
        assert_eq!(u.scheme(), "file");
        assert!(u.path().ends_with("/crates/loader/Cargo.toml"), "{u}");
        let path = u.to_file_path().unwrap();
        assert!(path.is_absolute());
        assert!(path.exists());
    }

    #[test]
    fn cli_arg_is_canonicalised() {
        assert_eq!(
            url_from_cli_arg("src/../Cargo.toml"),
            url_from_cli_arg("Cargo.toml")
        );
        assert_eq!(
            url_from_cli_arg("./Cargo.toml"),
            url_from_cli_arg("Cargo.toml")
        );
    }

    #[test]
    fn cli_arg_absolute_path() {
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        assert_eq!(url_from_cli_arg(manifest), url_from_cli_arg("Cargo.toml"));
    }

    #[test]
    fn cli_arg_missing_path_is_still_absolute() {
        let u = url_from_cli_arg("does/not/exist.html");
        assert_eq!(u.scheme(), "file");
        assert!(
            u.path().ends_with("/crates/loader/does/not/exist.html"),
            "{u}"
        );
        assert_eq!(load(&u), Err(LoadError::NotFound));
    }

    #[test]
    fn cli_arg_path_with_spaces_is_percent_encoded() {
        let u = url_from_cli_arg("my page.html");
        assert!(u.path().ends_with("/my%20page.html"), "{u}");
        assert!(u.to_file_path().unwrap().ends_with("my page.html"));
    }

    #[test]
    fn cli_arg_url_is_kept() {
        assert_eq!(
            url_from_cli_arg("https://example.com/a?b#c").as_str(),
            "https://example.com/a?b#c"
        );
        assert_eq!(
            url_from_cli_arg("file:///tmp/x.html").as_str(),
            "file:///tmp/x.html"
        );
    }

    #[test]
    fn cli_arg_drive_letter_is_not_a_scheme() {
        assert_eq!(url_from_cli_arg("c:/nope.html").scheme(), "file");
    }

    #[test]
    fn cli_arg_empty_is_current_directory() {
        assert_eq!(url_from_cli_arg(""), url_from_cli_arg("."));
    }

    #[test]
    fn load_file() {
        let u = url_from_cli_arg("Cargo.toml");
        let r = load(&u).unwrap();
        assert_eq!(r.url, u);
        assert!(r.text().contains("name = \"luma-loader\""));
        assert_eq!(r.content_type, None);
    }

    #[test]
    fn load_unsupported_scheme() {
        assert_eq!(
            load(&url("ftp://example.com/x.html")),
            Err(LoadError::UnsupportedScheme("ftp".into()))
        );
        assert_eq!(
            load(&url("mailto:a@example.com")),
            Err(LoadError::UnsupportedScheme("mailto".into()))
        );
    }

    #[test]
    fn http_errors_display_status_and_reason() {
        assert_eq!(
            LoadError::Http { status: 404 }.to_string(),
            "HTTP 404 Not Found"
        );
        assert_eq!(LoadError::Http { status: 599 }.to_string(), "HTTP 599");
        assert_eq!(
            LoadError::Network("host not found".into()).to_string(),
            "host not found"
        );
    }

    #[test]
    fn unsupported_charsets() {
        let with = |charset: Option<&str>| Resource {
            url: url("https://example.com/"),
            bytes: Vec::new(),
            content_type: Some("text/html".into()),
            charset: charset.map(str::to_owned),
        };
        assert_eq!(with(None).unsupported_charset(), None);
        assert_eq!(with(Some("utf-8")).unsupported_charset(), None);
        assert_eq!(with(Some("us-ascii")).unsupported_charset(), None);
        assert_eq!(
            with(Some("windows-1252")).unsupported_charset(),
            Some("windows-1252")
        );
    }

    #[test]
    fn load_directory_is_io_error() {
        assert!(matches!(
            load(&url_from_cli_arg("src")),
            Err(LoadError::Io(_))
        ));
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type_for(Path::new("a/b.HTML")), Some("text/html"));
        assert_eq!(content_type_for(Path::new("b.css")), Some("text/css"));
        assert_eq!(content_type_for(Path::new("b")), None);
    }

    #[test]
    fn text_is_lossy_and_strips_bom() {
        let r = Resource {
            url: url("file:///x"),
            bytes: b"\xEF\xBB\xBFa\xFFb".to_vec(),
            content_type: None,
            charset: None,
        };
        assert_eq!(r.text(), "a\u{FFFD}b");
    }

    #[test]
    fn data_urls() {
        let load_str = |s: &str| load(&Url::parse(s).unwrap());
        let r = load_str("data:,Hello%2C%20World%21").unwrap();
        assert_eq!(r.bytes, b"Hello, World!");
        assert_eq!(r.content_type.as_deref(), Some("text/plain"));
        let r = load_str("data:text/html;charset=UTF-8;base64,PGI+aGk8L2I+").unwrap();
        assert_eq!(r.text(), "<b>hi</b>");
        assert_eq!(r.charset.as_deref(), Some("utf-8"));
        let r = load_str("data:image/png;base64,iVBO Rw0K\nGgo=").unwrap();
        assert_eq!(r.bytes, b"\x89PNG\r\n\x1a\n");
        assert_eq!(r.content_type.as_deref(), Some("image/png"));
        let r = load_str("data:;base64,YQ").unwrap();
        assert_eq!(r.bytes, b"a", "padding optional");
        assert!(load_str("data:;base64,a").is_err());
        assert!(load_str("data:;base64,@@@@").is_err());
        assert!(load_str("data:no-comma").is_err());
        let r = load_str("data:,%zz%4").unwrap();
        assert_eq!(r.bytes, b"%zz%4", "malformed escapes kept");
    }
}
