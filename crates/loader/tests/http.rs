//! HTTP loading against a server on localhost: no live internet needed.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use luma_loader::{LoadError, Url, load};

/// What the test server answers for one path.
struct Route {
    path: &'static str,
    status: &'static str,
    headers: Vec<String>,
    body: Vec<u8>,
}

fn route(path: &'static str, status: &'static str, headers: &[&str], body: &str) -> Route {
    Route {
        path,
        status,
        headers: headers.iter().map(|h| (*h).to_owned()).collect(),
        body: body.as_bytes().to_vec(),
    }
}

/// A tiny HTTP/1.1 server on a random local port. It records the request
/// heads it receives and answers from `routes`, 404 otherwise.
struct Server {
    base: Url,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start(routes: Vec<Route>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let routes = Arc::new(routes);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let routes = routes.clone();
                let log = log.clone();
                thread::spawn(move || serve(stream, &routes, &log));
            }
        });
        Server { base, requests }
    }

    fn url(&self, path: &str) -> Url {
        self.base.join(path).unwrap()
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// Answer requests on one connection until the client closes it.
fn serve(stream: TcpStream, routes: &[Route], log: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut out = stream;
    loop {
        let mut head = String::new();
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            if line == "\r\n" {
                break;
            }
            head.push_str(&line);
        }
        let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
        log.lock().unwrap().push(head);
        let not_found = route("", "404 Not Found", &[], "nope");
        let r = routes.iter().find(|r| r.path == path).unwrap_or(&not_found);
        let mut response = format!(
            "HTTP/1.1 {}\r\nContent-Length: {}\r\n",
            r.status,
            r.body.len()
        );
        for h in &r.headers {
            response.push_str(h);
            response.push_str("\r\n");
        }
        response.push_str("\r\n");
        if out.write_all(response.as_bytes()).is_err() || out.write_all(&r.body).is_err() {
            return;
        }
    }
}

#[test]
fn loads_a_page_with_its_content_type() {
    let server = Server::start(vec![route(
        "/page.html",
        "200 OK",
        &["Content-Type: Text/HTML; charset=UTF-8"],
        "<p>héllo",
    )]);
    let r = load(&server.url("page.html")).unwrap();
    assert_eq!(r.url, server.url("page.html"));
    assert_eq!(r.text(), "<p>héllo");
    assert_eq!(r.content_type.as_deref(), Some("text/html"));
    assert_eq!(r.charset.as_deref(), Some("utf-8"));
    assert_eq!(r.unsupported_charset(), None);
}

#[test]
fn sends_the_luma_user_agent() {
    let server = Server::start(vec![route("/", "200 OK", &[], "ok")]);
    load(&server.url("/")).unwrap();
    let requests = server.requests();
    let head = requests[0].to_ascii_lowercase();
    assert!(head.starts_with("get / http/1.1\r\n"), "{head}");
    // A browser-shaped user agent that still names Luma.
    assert!(head.contains("\r\nuser-agent: mozilla/5.0 "), "{head}");
    assert!(head.contains(" luma/0.1\r\n"), "{head}");
}

#[test]
fn follows_redirects_and_reports_the_final_url() {
    let server = Server::start(vec![
        route("/old", "301 Moved Permanently", &["Location: /mid"], ""),
        route("/mid", "302 Found", &["Location: /docs/new.html"], ""),
        route(
            "/docs/new.html",
            "200 OK",
            &["Content-Type: text/html"],
            "moved",
        ),
    ]);
    let r = load(&server.url("old#section")).unwrap();
    assert_eq!(r.text(), "moved");
    assert_eq!(r.url, server.url("docs/new.html#section"), "fragment kept");
    // Relative references now resolve against the new location.
    assert_eq!(
        luma_loader::resolve(&r.url, "style.css").unwrap(),
        server.url("docs/style.css")
    );
}

#[test]
fn redirect_loops_give_up() {
    let server = Server::start(vec![route("/loop", "302 Found", &["Location: /loop"], "")]);
    match load(&server.url("loop")) {
        Err(LoadError::Network(msg)) => assert!(msg.contains("redirects"), "{msg}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn error_statuses_are_http_errors() {
    let server = Server::start(vec![route("/boom", "500 Internal Server Error", &[], "x")]);
    assert_eq!(
        load(&server.url("missing")),
        Err(LoadError::Http { status: 404 })
    );
    let err = load(&server.url("boom")).unwrap_err();
    assert_eq!(err, LoadError::Http { status: 500 });
    assert_eq!(err.to_string(), "HTTP 500 Internal Server Error");
}

#[test]
fn legacy_charsets_are_flagged_and_decoded_lossily() {
    let server = Server::start(vec![Route {
        path: "/latin1",
        status: "200 OK",
        headers: vec!["Content-Type: text/html; charset=ISO-8859-1".into()],
        body: b"caf\xE9".to_vec(),
    }]);
    let r = load(&server.url("latin1")).unwrap();
    assert_eq!(r.unsupported_charset(), Some("iso-8859-1"));
    assert_eq!(r.text(), "caf\u{FFFD}");
}

#[test]
fn refused_connections_are_network_errors() {
    // Bind and drop a listener to find a port nothing is listening on.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    assert!(matches!(load(&url), Err(LoadError::Network(_))));
}
