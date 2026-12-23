//! Network requests made by scripts: `fetch`, `XMLHttpRequest`, dynamic
//! `<script>` elements and module imports ([Fetch Standard][fetch]).
//!
//! [fetch]: https://fetch.spec.whatwg.org/
//!
//! The loader shares one cookie jar between every site, so what a script
//! may send and read is decided here, by the same-origin policy:
//!
//! - A request to the page's own origin carries cookies and its response
//!   is readable.
//! - A cross-origin request carries no cookies unless the script asks
//!   (`credentials: 'include'`), and its response is readable only if the
//!   server allows this origin with `Access-Control-Allow-Origin` (CORS).
//!   Requests that aren't "simple" are preceded by a preflight.
//! - Scripts and modules are fetched without that check (their source is
//!   run, not handed to the page), and without cookies across origins.
//!
//! Requests run on their own threads; the host collects the results.

use luma_loader::Url;
pub(crate) use luma_loader::http::Credentials;
use luma_loader::http::{ScriptRequest, ScriptResponse};

/// How a response may be used ([Fetch §2.2.5][mode]).
///
/// [mode]: https://fetch.spec.whatwg.org/#concept-request-mode
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Readable if same-origin or allowed by CORS.
    Cors,
    /// Cross-origin responses are opaque: no status, headers or body.
    NoCors,
    /// Cross-origin requests fail.
    SameOrigin,
    /// A script or module: fetched from anywhere, run but not read.
    Script,
}

/// A script's request.
#[derive(Debug, Clone)]
pub(crate) struct Fetch {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub mode: Mode,
    pub credentials: Credentials,
    /// The document making the request.
    pub page: Url,
}

/// What the script gets back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FetchResponse {
    pub url: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub bytes: Vec<u8>,
}

/// Whether `a` and `b` are the same origin. Opaque origins (`file:`,
/// `data:`) are the same as nothing, not even themselves.
fn same_origin(a: &Url, b: &Url) -> bool {
    a.origin().is_tuple() && a.origin() == b.origin()
}

/// Request headers that never need a preflight
/// ([Fetch §2.2.2][safelisted]).
///
/// [safelisted]: https://fetch.spec.whatwg.org/#cors-safelisted-request-header
fn is_safelisted(name: &str, value: &str) -> bool {
    match name.to_ascii_lowercase().as_str() {
        "accept" | "accept-language" | "content-language" => true,
        "content-type" => {
            let essence = value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            matches!(
                essence.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        _ => false,
    }
}

/// Response headers a cross-origin script may always read.
const EXPOSED: &[&str] = &[
    "cache-control",
    "content-language",
    "content-length",
    "content-type",
    "expires",
    "last-modified",
    "pragma",
];

fn header<'a>(response: &'a ScriptResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.trim())
}

/// Whether `response` lets `origin` read it.
fn allows_origin(response: &ScriptResponse, origin: &str, credentials: bool) -> bool {
    match header(response, "access-control-allow-origin") {
        Some("*") => !credentials,
        Some(allowed) => {
            allowed == origin
                && (!credentials
                    || header(response, "access-control-allow-credentials") == Some("true"))
        }
        None => false,
    }
}

fn list_allows(list: Option<&str>, item: &str) -> bool {
    list.is_some_and(|l| {
        l.split(',')
            .any(|i| i.trim() == "*" || i.trim().eq_ignore_ascii_case(item))
    })
}

impl Fetch {
    /// Perform the request, blocking. `Err` is a network error, which
    /// scripts see as a rejected `fetch` with no detail; the message is
    /// for the console.
    pub fn run(&self) -> Result<FetchResponse, String> {
        let page_is_local = self.page.scheme() == "file";
        match self.url.scheme() {
            "http" | "https" | "data" => {}
            // Local pages may load their own scripts and modules, and
            // nothing else may read files.
            "file" if page_is_local && self.mode == Mode::Script => {}
            scheme => return Err(format!("{}: scheme `{scheme}` is not allowed", self.url)),
        }
        let data = self.url.scheme() == "data";
        let same = data || same_origin(&self.page, &self.url);
        if !same && self.mode == Mode::SameOrigin {
            return Err(format!("{}: not the same origin", self.url));
        }
        let origin = self.page.origin().ascii_serialization();
        let cors = !same && self.mode == Mode::Cors;
        let method = self.method.to_ascii_uppercase();
        if matches!(method.as_str(), "CONNECT" | "TRACE" | "TRACK") {
            return Err(format!("{method} is not allowed"));
        }
        // A server that isn't asked first gets only what a form could send.
        let mut headers = self.headers.clone();
        if self.mode == Mode::NoCors {
            if !matches!(method.as_str(), "GET" | "HEAD" | "POST") {
                return Err(format!("{method} is not allowed in no-cors mode"));
            }
            headers.retain(|(n, v)| is_safelisted(n, v));
        }
        let unsafe_headers: Vec<&str> = headers
            .iter()
            .filter(|(n, v)| !is_safelisted(n, v))
            .map(|(n, _)| n.as_str())
            .collect();
        let simple =
            matches!(method.as_str(), "GET" | "HEAD" | "POST") && unsafe_headers.is_empty();
        if cors && !simple {
            let mut asks = vec![("Access-Control-Request-Method".to_owned(), method.clone())];
            if !unsafe_headers.is_empty() {
                asks.push((
                    "Access-Control-Request-Headers".to_owned(),
                    unsafe_headers.join(",").to_ascii_lowercase(),
                ));
            }
            let preflight = luma_loader::script_request(&ScriptRequest {
                method: "OPTIONS".to_owned(),
                url: self.url.clone(),
                headers: Vec::new(),
                browser_headers: asks,
                body: None,
                credentials: Credentials::Omit,
                simple: false,
                page: self.page.clone(),
            })
            .map_err(|e| format!("{}: {e}", self.url))?;
            let allowed = preflight.url == self.url
                && (200..300).contains(&preflight.status)
                && allows_origin(
                    &preflight,
                    &origin,
                    self.credentials == Credentials::Include,
                )
                && (matches!(method.as_str(), "GET" | "HEAD" | "POST")
                    || list_allows(header(&preflight, "access-control-allow-methods"), &method))
                && unsafe_headers
                    .iter()
                    .all(|h| list_allows(header(&preflight, "access-control-allow-headers"), h));
            if !allowed {
                return Err(format!("{}: blocked by CORS policy (preflight)", self.url));
            }
        }
        let response = luma_loader::script_request(&ScriptRequest {
            method,
            url: self.url.clone(),
            headers: headers.clone(),
            browser_headers: Vec::new(),
            body: self.body.clone(),
            credentials: self.credentials,
            simple,
            page: self.page.clone(),
        })
        .map_err(|e| format!("{}: {e}", self.url))?;
        // Redirects may have crossed origins.
        let same = data || same_origin(&self.page, &response.url);
        if same || self.mode == Mode::Script {
            return Ok(FetchResponse {
                url: response.url.to_string(),
                status: response.status,
                headers: response.headers,
                bytes: response.bytes,
            });
        }
        match self.mode {
            Mode::NoCors => Ok(FetchResponse {
                url: String::new(),
                status: 0,
                headers: Vec::new(),
                bytes: Vec::new(),
            }),
            Mode::Cors
                if allows_origin(&response, &origin, self.credentials == Credentials::Include) =>
            {
                let exposed = header(&response, "access-control-expose-headers").map(str::to_owned);
                let headers = response
                    .headers
                    .iter()
                    .filter(|(n, _)| {
                        EXPOSED.contains(&n.as_str()) || list_allows(exposed.as_deref(), n)
                    })
                    .cloned()
                    .collect();
                Ok(FetchResponse {
                    url: response.url.to_string(),
                    status: response.status,
                    headers,
                    bytes: response.bytes,
                })
            }
            _ => Err(format!("{}: blocked by CORS policy", self.url)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(headers: &[(&str, &str)]) -> ScriptResponse {
        ScriptResponse {
            url: Url::parse("https://b.test/").unwrap(),
            status: 200,
            headers: headers
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
            bytes: Vec::new(),
        }
    }

    #[test]
    fn cors_headers_decide_who_reads() {
        let origin = "https://a.test";
        assert!(!allows_origin(&response(&[]), origin, false));
        let star = response(&[("access-control-allow-origin", "*")]);
        assert!(allows_origin(&star, origin, false));
        assert!(
            !allows_origin(&star, origin, true),
            "no wildcard with cookies"
        );
        let named = response(&[("access-control-allow-origin", "https://a.test")]);
        assert!(allows_origin(&named, origin, false));
        assert!(!allows_origin(&named, origin, true));
        let with_credentials = response(&[
            ("access-control-allow-origin", "https://a.test"),
            ("access-control-allow-credentials", "true"),
        ]);
        assert!(allows_origin(&with_credentials, origin, true));
        let other = response(&[("access-control-allow-origin", "https://c.test")]);
        assert!(!allows_origin(&other, origin, false));
    }

    #[test]
    fn origins_and_simple_requests() {
        let url = |s: &str| Url::parse(s).unwrap();
        assert!(same_origin(
            &url("https://a.test/x"),
            &url("https://a.test/y")
        ));
        assert!(!same_origin(
            &url("https://a.test/"),
            &url("http://a.test/")
        ));
        assert!(!same_origin(
            &url("https://a.test/"),
            &url("https://a.test:8443/")
        ));
        assert!(!same_origin(&url("file:///a"), &url("file:///a")));
        assert!(is_safelisted("Content-Type", "text/plain; charset=utf-8"));
        assert!(!is_safelisted("content-type", "application/json"));
        assert!(!is_safelisted("x-requested-with", "1"));
    }

    #[test]
    fn files_and_other_schemes_are_refused() {
        let fetch = |page: &str, url: &str, mode| Fetch {
            method: "GET".to_owned(),
            url: Url::parse(url).unwrap(),
            headers: Vec::new(),
            body: None,
            mode,
            credentials: Credentials::SameOrigin,
            page: Url::parse(page).unwrap(),
        };
        // A web page can't read files, whatever the mode.
        assert!(
            fetch("https://a.test/", "file:///etc/passwd", Mode::Script)
                .run()
                .is_err()
        );
        // A local page can't `fetch` files either; it can load its scripts.
        assert!(
            fetch("file:///dir/page.html", "file:///etc/passwd", Mode::Cors)
                .run()
                .is_err()
        );
        assert!(
            fetch("https://a.test/", "ftp://a.test/x", Mode::Cors)
                .run()
                .is_err()
        );
        let data = fetch("https://a.test/", "data:text/plain,hi", Mode::Cors)
            .run()
            .unwrap();
        assert_eq!(data.bytes, b"hi");
    }
}
