//! An in-memory cookie jar ([RFC 6265][rfc]), shared by every request
//! of the process and forgotten when it exits.
//!
//! [rfc]: https://www.rfc-editor.org/rfc/rfc6265
//!
//! Supported: `Domain`, `Path`, `Secure`, `Max-Age`, and `Expires`.
//! Simplifications: there is no public suffix list (a `Domain` must
//! contain a dot and match the host), `SameSite` and cookie prefixes are
//! ignored, and nothing is stored on disk.

use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use url::Url;

#[derive(Debug, Clone)]
struct Cookie {
    name: String,
    value: String,
    domain: String,
    /// Only for exactly `domain`, not its subdomains.
    host_only: bool,
    path: String,
    secure: bool,
    /// Hidden from scripts (`HttpOnly`).
    http_only: bool,
    expires: Option<SystemTime>,
}

static JAR: Mutex<Vec<Cookie>> = Mutex::new(Vec::new());

/// The most cookies kept; the oldest go first.
const MAX_COOKIES: usize = 3000;

fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain || (host.ends_with(domain) && host[..host.len() - domain.len()].ends_with('.'))
}

fn path_matches(path: &str, cookie_path: &str) -> bool {
    path == cookie_path
        || (path.starts_with(cookie_path)
            && (cookie_path.ends_with('/') || path[cookie_path.len()..].starts_with('/')))
}

/// The `Cookie` header value for a request to `url`, if any cookies
/// apply.
pub(crate) fn header_for(url: &Url) -> Option<String> {
    matching(url, true)
}

/// What `document.cookie` reads on the page at `url`: its cookies,
/// without the `HttpOnly` ones.
pub fn for_script(url: &Url) -> String {
    matching(url, false).unwrap_or_default()
}

/// `document.cookie = cookie` on the page at `url`: store one cookie,
/// written like a `Set-Cookie` header. A script can't set (or replace) an
/// `HttpOnly` cookie.
pub fn set_from_script(url: &Url, cookie: &str) {
    let lower = cookie.to_ascii_lowercase();
    if lower.split(';').skip(1).any(|a| a.trim() == "httponly") {
        return;
    }
    let name = cookie.split('=').next().unwrap_or("").trim().to_owned();
    let hidden = JAR.lock().is_ok_and(|jar| {
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        jar.iter()
            .any(|c| c.http_only && c.name == name && domain_matches(&host, &c.domain))
    });
    if !hidden {
        store(url, &[cookie.to_owned()]);
    }
}

fn matching(url: &Url, http: bool) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let secure = url.scheme() == "https";
    let now = SystemTime::now();
    let mut jar = JAR.lock().ok()?;
    jar.retain(|c| c.expires.is_none_or(|e| e > now));
    let mut matching: Vec<&Cookie> = jar
        .iter()
        .filter(|c| {
            (if c.host_only {
                host == c.domain
            } else {
                domain_matches(&host, &c.domain)
            }) && path_matches(url.path(), &c.path)
                && (secure || !c.secure)
                && (http || !c.http_only)
        })
        .collect();
    if matching.is_empty() {
        return None;
    }
    // Longer paths first (RFC 6265 §5.4).
    matching.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
    Some(
        matching
            .iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Store the cookies of `Set-Cookie` header values received from `url`.
pub(crate) fn store(url: &Url, headers: &[String]) {
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return;
    };
    let Ok(mut jar) = JAR.lock() else {
        return;
    };
    for header in headers {
        let Some(cookie) = parse(header, &host, url) else {
            continue;
        };
        jar.retain(|c| {
            !(c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path)
        });
        if cookie.expires.is_none_or(|e| e > SystemTime::now()) {
            jar.push(cookie);
        }
    }
    let extra = jar.len().saturating_sub(MAX_COOKIES);
    jar.drain(..extra);
}

fn parse(header: &str, host: &str, url: &Url) -> Option<Cookie> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    // The default path is the request path's directory.
    let default_path = match url.path().rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(i) => url.path()[..i].to_owned(),
    };
    let mut cookie = Cookie {
        name: name.to_owned(),
        value: value.trim().trim_matches('"').to_owned(),
        domain: host.to_owned(),
        host_only: true,
        path: default_path,
        secure: false,
        http_only: false,
        expires: None,
    };
    let mut max_age = None;
    for attr in parts {
        let (key, val) = match attr.split_once('=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim()),
            None => (attr.trim().to_ascii_lowercase(), ""),
        };
        match key.as_str() {
            "domain" => {
                let d = val.trim_start_matches('.').to_ascii_lowercase();
                if d.is_empty() {
                    continue;
                }
                // Not for another site, and not for a whole top-level
                // domain.
                if !domain_matches(host, &d) || !d.contains('.') {
                    return None;
                }
                cookie.domain = d;
                cookie.host_only = false;
            }
            "path" if val.starts_with('/') => cookie.path = val.to_owned(),
            "secure" => cookie.secure = true,
            "httponly" => cookie.http_only = true,
            "max-age" => max_age = val.parse::<i64>().ok(),
            "expires" => cookie.expires = http_date(val),
            _ => {}
        }
    }
    if let Some(age) = max_age {
        cookie.expires = Some(if age <= 0 {
            UNIX_EPOCH
        } else {
            SystemTime::now() + Duration::from_secs(age.min(400 * 86_400) as u64)
        });
    }
    if cookie.secure && url.scheme() != "https" {
        return None;
    }
    Some(cookie)
}

/// Parse an HTTP date such as `Wed, 21 Oct 2026 07:28:00 GMT` (or with
/// dashes, or a two-digit year). Unparsable dates mean a session cookie.
fn http_date(s: &str) -> Option<SystemTime> {
    let mut day = None;
    let mut month = None;
    let mut year = None;
    let mut time = None;
    for token in s.split([' ', ',', '-']) {
        if token.is_empty() {
            continue;
        }
        if token.contains(':') {
            let mut t = token.split(':').map(|p| p.parse::<u64>().ok());
            time = Some((t.next()??, t.next()??, t.next().flatten().unwrap_or(0)));
        } else if let Ok(n) = token.parse::<u64>() {
            if day.is_none() && n <= 31 {
                day = Some(n);
            } else {
                year = Some(match n {
                    0..=69 => n + 2000,
                    70..=99 => n + 1900,
                    _ => n,
                });
            }
        } else if month.is_none() {
            let m = token.get(..3)?.to_ascii_lowercase();
            month = [
                "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
            ]
            .iter()
            .position(|&n| n == m)
            .map(|i| i as u64 + 1);
        }
    }
    let (day, month, year) = (day?, month?, year?);
    let (h, min, sec) = time.unwrap_or((0, 0, 0));
    if !(1601..=9999).contains(&year) || !(1..=31).contains(&day) || h > 23 || min > 59 || sec > 60
    {
        return None;
    }
    if year < 1970 {
        return Some(UNIX_EPOCH);
    }
    // Days since 1970-01-01 (the civil-from-days algorithm, inverted).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(UNIX_EPOCH + Duration::from_secs(days * 86_400 + h * 3600 + min * 60 + sec))
}

/// Forget every cookie.
pub fn clear() {
    if let Ok(mut jar) = JAR.lock() {
        jar.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test: the jar is shared by the process.
    #[test]
    fn impossible_dates_are_not_dates() {
        assert!(http_date("Sun, 01 Mar 2026 00:00:00 GMT").is_some());
        for bad in [
            "Sun, 00 Mar 2026 00:00:00 GMT",
            "Sun, 32 Mar 2026 00:00:00 GMT",
            "Sun, 01 Mar 2026 24:00:00 GMT",
            "Sun, 01 Mar 2026 5000000000000000:00:00 GMT",
        ] {
            assert!(http_date(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn cookies_are_stored_matched_and_expired() {
        clear();
        let url = Url::parse("https://www.example.com/account/login").unwrap();
        store(
            &url,
            &[
                "sid=abc; Path=/; Secure; HttpOnly".to_owned(),
                "site=1; Domain=example.com; Path=/; Max-Age=3600".to_owned(),
                "deep=2".to_owned(),
                "evil=1; Domain=other.com".to_owned(),
                "tld=1; Domain=com".to_owned(),
                "old=1; Expires=Wed, 21 Oct 2015 07:28:00 GMT".to_owned(),
            ],
        );
        let h = |u: &str| header_for(&Url::parse(u).unwrap());
        assert_eq!(
            h("https://www.example.com/account/x").as_deref(),
            Some("deep=2; sid=abc; site=1")
        );
        assert_eq!(
            h("https://www.example.com/").as_deref(),
            Some("sid=abc; site=1")
        );
        assert_eq!(h("https://api.example.com/").as_deref(), Some("site=1"));
        assert_eq!(
            h("http://www.example.com/").as_deref(),
            Some("site=1"),
            "not secure"
        );
        assert_eq!(h("https://other.com/"), None);
        // Replacing and deleting.
        store(
            &url,
            &[
                "sid=new; Path=/; Secure".to_owned(),
                "site=; Domain=example.com; Path=/; Max-Age=0".to_owned(),
            ],
        );
        assert_eq!(h("https://www.example.com/").as_deref(), Some("sid=new"));
        // `deep` has the default path: the directory it was set from.
        assert_eq!(
            h("https://www.example.com/accounts"),
            Some("sid=new".to_owned())
        );
        assert_eq!(
            http_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(UNIX_EPOCH + Duration::from_secs(1_445_412_480))
        );
        assert_eq!(http_date("soon"), None);
        clear();
    }
}
