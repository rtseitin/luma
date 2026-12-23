//! Loading `http` and `https` URLs with [ureq].

use std::sync::OnceLock;
use std::time::Duration;

use url::Url;

use crate::{LoadError, Request, Resource};

/// The `User-Agent` header sent with every request.
///
/// It follows the pattern every browser uses (and names Chrome, whose CSS
/// support Luma's is closest to), because many sites refuse or degrade
/// pages for user agents they don't recognise.
pub const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
                              (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36 Luma/0.1";

/// How long a whole request may take, from connecting to the last byte of
/// the body, before it fails with [`LoadError::Network`].
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// The most redirects followed before giving up.
pub const MAX_REDIRECTS: u32 = 20;

/// Responses with bigger bodies fail rather than exhausting memory.
pub const MAX_BODY_BYTES: u64 = 32 * 1024 * 1024;

/// One agent for the whole process, so connections to the same host (a
/// page and its stylesheets) are reused. Redirects are followed by
/// [`fetch_http`] itself, so that cookies set along the way are kept.
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .user_agent(USER_AGENT)
            .max_redirects(0)
            .max_redirects_will_error(false)
            // Error statuses come back as responses so that they can be
            // reported as `LoadError::Http` with their status code.
            .http_status_as_error(false)
            .build()
            .into()
    })
}

/// One HTTP response, redirects not followed.
pub(crate) struct Exchange {
    pub status: u16,
    /// Names lowercased; a header sent twice is here twice.
    pub headers: Vec<(String, String)>,
    pub bytes: Vec<u8>,
}

impl Exchange {
    /// The first header called `name` (lowercase).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    fn set_cookies(&self) -> Vec<String> {
        self.headers
            .iter()
            .filter(|(n, _)| n == "set-cookie")
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// Where this response to `url` redirects to, if it does.
    fn redirect(&self, url: &Url) -> Option<Url> {
        matches!(self.status, 301 | 302 | 303 | 307 | 308)
            .then(|| self.header("location"))
            .flatten()
            .and_then(|l| url.join(l).ok())
    }

    /// The MIME type and the `charset` of `Content-Type`, lowercased.
    fn content_type(&self) -> (Option<String>, Option<String>) {
        let mut parts = self.header("content-type").unwrap_or("").split(';');
        let mime = parts.next().map(|m| m.trim().to_ascii_lowercase());
        let charset = parts.find_map(|p| {
            let (name, value) = p.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| value.trim().trim_matches(['"', '\'']).to_ascii_lowercase())
        });
        (mime.filter(|m| !m.is_empty()), charset)
    }
}

/// Send one request to `url` with `body`, to the network or to the open
/// [`crate::replay`] archive.
fn exchange(
    builder: ureq::http::request::Builder,
    body: Vec<u8>,
    url: &Url,
) -> Result<Exchange, LoadError> {
    let request = builder
        .body(body)
        .map_err(|e| LoadError::Network(e.to_string()))?;
    if let Some(answer) = crate::replay::answer(request.method().as_str(), url) {
        return answer;
    }
    let mut response = agent().run(request).map_err(network_error)?;
    let headers = response
        .headers()
        .iter()
        .filter_map(|(name, value)| {
            Some((
                name.as_str().to_ascii_lowercase(),
                value.to_str().ok()?.to_owned(),
            ))
        })
        .collect();
    let bytes = response
        .body_mut()
        .with_config()
        .limit(MAX_BODY_BYTES)
        .read_to_vec()
        .map_err(network_error)?;
    Ok(Exchange {
        status: response.status().as_u16(),
        headers,
        bytes,
    })
}

pub(crate) fn load_http(url: &Url, referrer: Option<&Url>) -> Result<Resource, LoadError> {
    let request = Request {
        referrer: referrer.cloned(),
        ..Request::get(url.clone())
    };
    let (resource, status) = fetch_http(&request)?;
    if !(200..300).contains(&status) {
        return Err(LoadError::Http { status });
    }
    Ok(resource)
}

/// Send `request`, following redirects, and return the final response
/// with its status. Cookies from the jar are sent, and cookies set by
/// each response (including redirects) are stored.
pub(crate) fn fetch_http(request: &Request) -> Result<(Resource, u16), LoadError> {
    let mut url = request.url.clone();
    let mut body = request.body.clone();
    let mut referrer = request.referrer.clone();
    let mut origin = referrer.as_ref().map_or("null".to_owned(), origin_of);
    for _ in 0..=MAX_REDIRECTS {
        let mut builder = ureq::http::Request::builder()
            .method(if body.is_some() { "POST" } else { "GET" })
            .uri(url.as_str())
            .header("Accept", ACCEPT)
            .header("Accept-Language", "en-US,en;q=0.9");
        if let Some((content_type, _)) = &body {
            builder = builder
                .header("Content-Type", content_type.as_str())
                .header("Origin", origin.as_str());
        }
        if let Some(cookie) = crate::cookies::header_for(&url) {
            builder = builder.header("Cookie", cookie.as_str());
        }
        if let Some(r) = referrer.as_ref().and_then(|r| referer_header(r, &url)) {
            builder = builder.header("Referer", r.as_str());
        }
        let bytes = body.as_ref().map(|(_, b)| b.clone()).unwrap_or_default();
        let response = exchange(builder, bytes, &url)?;
        crate::cookies::store(&url, &response.set_cookies());

        let status = response.status;
        if let Some(next) = response.redirect(&url) {
            if !matches!(next.scheme(), "http" | "https") {
                return Err(LoadError::UnsupportedScheme(next.scheme().to_owned()));
            }
            // 307 and 308 repeat the request; the others become a GET.
            if !matches!(status, 307 | 308) {
                body = None;
            }
            // Once another site has redirected it, no one site made the
            // request (Fetch §4.4).
            if next.origin() != url.origin() && origin != origin_of(&url) {
                origin = "null".to_owned();
            }
            referrer = Some(url);
            url = next;
            continue;
        }

        // Relative references in the page resolve against where it ended
        // up, not where the request started. Fragments are never sent to
        // the server, so a redirect cannot change them; keep the original
        // (Fetch §4.4 step 19).
        let mut final_url = url.clone();
        if final_url.fragment().is_none() {
            final_url.set_fragment(request.url.fragment());
        }
        let (content_type, charset) = response.content_type();
        return Ok((
            Resource {
                url: final_url,
                bytes: response.bytes,
                content_type,
                charset,
            },
            status,
        ));
    }
    Err(LoadError::Network(format!(
        "more than {MAX_REDIRECTS} redirects"
    )))
}

/// Whether cookies go with a script's request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Credentials {
    /// Never.
    Omit,
    /// Only to the page's own origin.
    SameOrigin,
    /// To every origin.
    Include,
}

/// A request made by a page's script (`fetch`, `XMLHttpRequest`, a module
/// import).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRequest {
    /// `GET`, `POST`, ...
    pub method: String,
    /// Where to send it.
    pub url: Url,
    /// Request headers, as the script gave them.
    pub headers: Vec<(String, String)>,
    /// The body, if any.
    pub body: Option<Vec<u8>>,
    /// Headers the browser itself adds (CORS preflight headers), which
    /// scripts may not set.
    pub browser_headers: Vec<(String, String)>,
    /// Whether to send and store cookies.
    pub credentials: Credentials,
    /// Whether any page may send this to any site unasked (a "simple"
    /// request). One that isn't is not redirected to another origin, which
    /// hasn't agreed to it.
    pub simple: bool,
    /// The page making the request, for `Referer` and `Origin`.
    pub page: Url,
}

/// The response to a [`ScriptRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptResponse {
    /// The final URL, after redirects.
    pub url: Url,
    /// The HTTP status.
    pub status: u16,
    /// Response headers, names lowercased.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub bytes: Vec<u8>,
}

/// Headers a script may not set ([Fetch §2.2.2][forbidden]); the loader
/// owns them.
///
/// [forbidden]: https://fetch.spec.whatwg.org/#forbidden-request-header
fn is_forbidden_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("proxy-")
        || name.starts_with("sec-")
        || matches!(
            name.as_str(),
            "accept-charset"
                | "accept-encoding"
                | "access-control-request-headers"
                | "access-control-request-method"
                | "connection"
                | "content-length"
                | "cookie"
                | "cookie2"
                | "date"
                | "dnt"
                | "expect"
                | "host"
                | "keep-alive"
                | "origin"
                | "referer"
                | "set-cookie"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "user-agent"
                | "via"
        )
}

/// Send a script's request, following redirects. Any status is a
/// response; only a failed exchange is an error. Cookies are sent and
/// stored only as `credentials` says, for each redirect anew.
pub(crate) fn script_request(request: &ScriptRequest) -> Result<ScriptResponse, LoadError> {
    let mut url = request.url.clone();
    let mut method = request.method.to_ascii_uppercase();
    let mut body = request.body.clone();
    let origin = origin_of(&request.page);
    for _ in 0..=MAX_REDIRECTS {
        let credentials = match request.credentials {
            Credentials::Omit => false,
            Credentials::SameOrigin => request.page.origin() == url.origin(),
            Credentials::Include => true,
        };
        let mut builder = ureq::http::Request::builder()
            .method(method.as_str())
            .uri(url.as_str())
            .header("Accept-Language", "en-US,en;q=0.9");
        let mut has_accept = false;
        for (name, value) in &request.headers {
            if is_forbidden_header(name) {
                continue;
            }
            has_accept |= name.eq_ignore_ascii_case("accept");
            builder = builder.header(name.as_str(), value.as_str());
        }
        if !has_accept {
            builder = builder.header("Accept", "*/*");
        }
        for (name, value) in &request.browser_headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        if matches!(request.page.scheme(), "http" | "https")
            && (request.page.origin() != url.origin() || !matches!(method.as_str(), "GET" | "HEAD"))
        {
            builder = builder.header("Origin", origin.as_str());
        }
        if credentials && let Some(cookie) = crate::cookies::header_for(&url) {
            builder = builder.header("Cookie", cookie.as_str());
        }
        if let Some(referer) = referer_header(&request.page, &url) {
            builder = builder.header("Referer", referer.as_str());
        }
        let bytes = body.clone().unwrap_or_default();
        let response = exchange(builder, bytes, &url)?;
        if credentials {
            crate::cookies::store(&url, &response.set_cookies());
        }
        let status = response.status;
        if let Some(next) = response.redirect(&url) {
            if !matches!(next.scheme(), "http" | "https") {
                return Err(LoadError::UnsupportedScheme(next.scheme().to_owned()));
            }
            if !request.simple && next.origin() != url.origin() {
                return Err(LoadError::Network(
                    "redirected to another origin, which this request needs permission for"
                        .to_owned(),
                ));
            }
            if !matches!(status, 307 | 308) && method != "HEAD" {
                method = "GET".to_owned();
                body = None;
            }
            url = next;
            continue;
        }
        let headers = response
            .headers
            .into_iter()
            // Scripts never see cookies being set.
            .filter(|(name, _)| !name.starts_with("set-cookie"))
            .collect();
        let bytes = response.bytes;
        return Ok(ScriptResponse {
            url,
            status,
            headers,
            bytes,
        });
    }
    Err(LoadError::Network(format!(
        "more than {MAX_REDIRECTS} redirects"
    )))
}

/// The `Accept` header: documents first, anything else after.
const ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,image/webp,*/*;q=0.8";

/// The `Referer` sent from page `from` to `to`, by the default
/// `strict-origin-when-cross-origin` policy: the full URL (without its
/// fragment or credentials) within an origin, just the origin across
/// origins, and nothing from HTTPS to HTTP.
pub(crate) fn referer_header(from: &Url, to: &Url) -> Option<String> {
    if !matches!(from.scheme(), "http" | "https") {
        return None;
    }
    if from.scheme() == "https" && to.scheme() == "http" {
        return None;
    }
    if from.origin() == to.origin() {
        let mut u = from.clone();
        u.set_fragment(None);
        let _ = u.set_username("");
        let _ = u.set_password(None);
        Some(u.to_string())
    } else {
        Some(format!("{}/", origin_of(from)))
    }
}

/// `scheme://host[:port]`, for the `Origin` header.
fn origin_of(url: &Url) -> String {
    url.origin().ascii_serialization()
}

fn network_error(e: ureq::Error) -> LoadError {
    match e {
        ureq::Error::StatusCode(status) => LoadError::Http { status },
        ureq::Error::HostNotFound => LoadError::Network("host not found".into()),
        ureq::Error::Timeout(_) => {
            LoadError::Network(format!("timed out after {}s", TIMEOUT.as_secs()))
        }
        ureq::Error::TooManyRedirects => {
            LoadError::Network(format!("more than {MAX_REDIRECTS} redirects"))
        }
        ureq::Error::BodyExceedsLimit(_) => LoadError::Network(format!(
            "response larger than {} MiB",
            MAX_BODY_BYTES / (1024 * 1024)
        )),
        ureq::Error::Io(e) => LoadError::Network(e.to_string()),
        other => LoadError::Network(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referrers_follow_strict_origin_when_cross_origin() {
        let page = Url::parse("https://user:pw@www.example.com/a/b?q=1#frag").unwrap();
        let to = |s: &str| referer_header(&page, &Url::parse(s).unwrap());
        assert_eq!(
            to("https://www.example.com/style.css").as_deref(),
            Some("https://www.example.com/a/b?q=1")
        );
        assert_eq!(
            to("https://cdn.example.net/x.png").as_deref(),
            Some("https://www.example.com/")
        );
        assert_eq!(to("http://www.example.com/x.png"), None, "no downgrade");
        let file = Url::parse("file:///tmp/page.html").unwrap();
        assert_eq!(
            referer_header(&file, &Url::parse("https://a.example/").unwrap()),
            None
        );
    }
}
