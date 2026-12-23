//! Answering HTTP requests from a recorded archive instead of the network.
//!
//! The compatibility harness (`compat/`) records what Chrome fetched for a
//! page, then shows the same bytes to Chrome and to Luma, so that a
//! difference between the two is a difference between the engines and not
//! between two visits to a changing site. Once [`open`] has been called,
//! no HTTP request reaches the network: what the archive doesn't have
//! fails, and is listed by [`misses`].
//!
//! # Format
//!
//! An archive is a directory with an `index.tsv` and the response bodies.
//! Each line of the index is one response:
//!
//! ```text
//! METHOD <tab> STATUS <tab> BODY-FILE <tab> URL <tab> HEADERS
//! ```
//!
//! `BODY-FILE` is relative to the directory, and empty for no body.
//! `HEADERS` is `name=value` pairs joined by `&`, both percent-encoded.
//! Bodies are stored without any `Content-Encoding`.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use url::Url;

use crate::http::Exchange;
use crate::{LoadError, percent_decode};

struct Entry {
    status: u16,
    body: Option<PathBuf>,
    query: Option<String>,
    headers: Vec<(String, String)>,
}

struct Archive {
    /// By method and URL without its query and fragment: recordings in
    /// the order they were made.
    entries: HashMap<(String, String), Vec<Entry>>,
    misses: Mutex<BTreeSet<String>>,
    recorded: Option<String>,
}

static ARCHIVE: OnceLock<Archive> = OnceLock::new();

/// Answer every HTTP request from the archive in `dir` for the rest of the
/// process.
pub fn open(dir: &Path) -> Result<(), LoadError> {
    let archive = read(dir)?;
    // A second archive would be ignored; nothing opens two.
    let _ = ARCHIVE.set(archive);
    Ok(())
}

/// The requests the archive had no answer to, as `METHOD URL`, sorted.
pub fn misses() -> Vec<String> {
    ARCHIVE
        .get()
        .and_then(|a| a.misses.lock().ok().map(|m| m.iter().cloned().collect()))
        .unwrap_or_default()
}

/// When the open archive was recorded, in ISO 8601, for scripts that put
/// the time in what they ask for.
pub fn recorded() -> Option<&'static str> {
    ARCHIVE.get()?.recorded.as_deref()
}

fn read(dir: &Path) -> Result<Archive, LoadError> {
    let index = std::fs::read_to_string(dir.join("index.tsv"))?;
    let mut entries: HashMap<(String, String), Vec<Entry>> = HashMap::new();
    for line in index.lines() {
        let mut fields = line.split('\t');
        let (Some(method), Some(status), Some(body), Some(url)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Ok(status), Ok(url)) = (status.parse(), Url::parse(url)) else {
            continue;
        };
        let decode = |s: &str| String::from_utf8_lossy(&percent_decode(s)).into_owned();
        let headers = fields
            .next()
            .unwrap_or("")
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(k, v)| (decode(k).to_ascii_lowercase(), decode(v)))
            .collect();
        // Bodies are plain file names: an index can't point elsewhere.
        let body = Path::new(body);
        let plain = matches!(
            body.components().collect::<Vec<_>>()[..],
            [Component::Normal(_)]
        );
        entries
            .entry((method.to_ascii_uppercase(), without_query(&url)))
            .or_default()
            .push(Entry {
                status,
                body: plain.then(|| dir.join(body)),
                query: url.query().map(str::to_owned),
                headers,
            });
    }
    Ok(Archive {
        entries,
        misses: Mutex::default(),
        recorded: std::fs::read_to_string(dir.join("meta.json"))
            .ok()
            .and_then(|m| {
                Some(
                    m.split_once("\"recorded\": \"")?
                        .1
                        .split_once('"')?
                        .0
                        .to_owned(),
                )
            }),
    })
}

fn without_query(url: &Url) -> String {
    let mut url = url.clone();
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

/// The recorded answer to a request, or `None` when no archive is open.
pub(crate) fn answer(method: &str, url: &Url) -> Option<Result<Exchange, LoadError>> {
    Some(ARCHIVE.get()?.answer(method, url))
}

impl Archive {
    fn answer(&self, method: &str, url: &Url) -> Result<Exchange, LoadError> {
        let method = method.to_ascii_uppercase();
        if let Some(entry) = self.find(&method, url) {
            return Ok(Exchange {
                status: entry.status,
                headers: entry.headers.clone(),
                bytes: match &entry.body {
                    Some(path) => std::fs::read(path)?,
                    None => Vec::new(),
                },
            });
        }
        if method == "OPTIONS" {
            // Chrome doesn't show its CORS preflights to the recorder.
            // They evidently passed for whatever was recorded.
            let allow = |name: &str, value: &str| (name.to_owned(), value.to_owned());
            return Ok(Exchange {
                status: 204,
                headers: vec![
                    allow("access-control-allow-origin", "*"),
                    allow("access-control-allow-methods", "*"),
                    allow("access-control-allow-headers", "*"),
                ],
                bytes: Vec::new(),
            });
        }
        if let Ok(mut misses) = self.misses.lock() {
            misses.insert(format!("{method} {url}"));
        }
        Err(LoadError::Network("not in the replay archive".into()))
    }

    /// The recording of exactly this URL or else, since scripts put
    /// timestamps and random numbers in queries, the one of the same path
    /// that shares the most query parameters (at least one, or half).
    fn find(&self, method: &str, url: &Url) -> Option<&Entry> {
        let entries = self.entries.get(&(method.to_owned(), without_query(url)))?;
        if let Some(exact) = entries.iter().find(|e| e.query.as_deref() == url.query()) {
            return Some(exact);
        }
        let wanted: Vec<&str> = url.query().unwrap_or("").split('&').collect();
        let shared = |e: &Entry| {
            let have: Vec<&str> = e.query.as_deref().unwrap_or("").split('&').collect();
            let shared = wanted.iter().filter(|p| have.contains(p)).count();
            (shared, have.len().max(wanted.len()))
        };
        entries
            .iter()
            .map(|e| (shared(e), e))
            .filter(|((n, of), _)| n * 2 >= *of)
            .max_by_key(|((n, _), _)| *n)
            .map(|(_, e)| e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(name: &str, index: &str) -> Archive {
        let dir = std::env::temp_dir().join(format!("luma-replay-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.tsv"), index).unwrap();
        std::fs::write(dir.join("1.body"), "hello").unwrap();
        read(&dir).unwrap()
    }

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn answers_come_from_the_archive_only() {
        let a = archive(
            "basic",
            "GET\t200\t1.body\thttps://a.example/x?v=1&t=5\tContent-Type=text%2Fplain&set-cookie=a%3Db\n\
             GET\t302\t\thttps://a.example/\tlocation=%2Fx\n\
             GET\t200\t../../etc/passwd\thttps://a.example/evil\t\n\
             garbage\n",
        );
        let hit = a
            .answer("get", &url("https://a.example/x?v=1&t=5"))
            .unwrap();
        assert_eq!((hit.status, hit.bytes.as_slice()), (200, &b"hello"[..]));
        assert_eq!(hit.header("content-type"), Some("text/plain"));
        // A different timestamp is the same resource; nothing shared isn't.
        assert!(a.answer("GET", &url("https://a.example/x?v=1&t=6")).is_ok());
        assert!(a.answer("GET", &url("https://a.example/x?q=9")).is_err());
        assert!(
            a.answer("GET", &url("https://a.example/"))
                .unwrap()
                .bytes
                .is_empty()
        );
        assert!(
            a.answer("GET", &url("https://a.example/evil"))
                .unwrap()
                .bytes
                .is_empty()
        );
        assert!(a.answer("GET", &url("https://b.example/")).is_err());
        assert_eq!(
            a.answer("OPTIONS", &url("https://a.example/x"))
                .unwrap()
                .status,
            204
        );
        assert_eq!(
            a.misses.lock().unwrap().iter().cloned().collect::<Vec<_>>(),
            ["GET https://a.example/x?q=9", "GET https://b.example/"]
        );
    }
}
