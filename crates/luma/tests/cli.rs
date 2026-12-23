//! End-to-end tests of the `luma` binary against the example pages.

use std::path::PathBuf;
use std::process::{Command, Output};

fn example(name: &str) -> String {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "examples", name]
        .iter()
        .collect();
    path.to_string_lossy().into_owned()
}

fn luma(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_luma"))
        .args(args)
        .output()
        .expect("run luma")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn line_for<'a>(dump: &'a str, tag: &str) -> &'a str {
    dump.lines()
        .find(|l| l.trim_start().starts_with(tag))
        .unwrap_or_else(|| panic!("no line for {tag} in\n{dump}"))
}

#[test]
fn every_example_runs_cleanly() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut count = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "html") {
            let png = temp_dir("examples").join(format!("{count}.png"));
            let o = luma(&[
                path.to_str().unwrap(),
                "--dump-dom",
                "--dump-style",
                "--dump-layout",
                "-o",
                png.to_str().unwrap(),
            ]);
            assert!(o.status.success(), "{}: {}", path.display(), stderr(&o));
            assert!(stdout(&o).starts_with("#document\n"));
            assert!(std::fs::read(&png).unwrap().starts_with(PNG_SIGNATURE));
            count += 1;
        }
    }
    assert!(count >= 4);
}

#[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
#[test]
fn scripts_change_what_is_dumped_and_rendered() {
    let page = example("script.html");
    let o = luma(&["--headless", "--dump-dom", &page]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stderr(&o), "");
    let dom = stdout(&o);
    // The inline script's change, and the external script's list.
    assert!(dom.contains("\"Hello from JavaScript\""), "{dom}");
    assert!(dom.contains("\"Stage 5: script\""), "{dom}");
    // The timer is half a second away.
    assert!(dom.contains("\"Waiting for a timer…\""), "{dom}");
    let later = stdout(&luma(&["--headless", "--dump-dom", "--time", "1", &page]));
    assert!(
        later.contains("\"The timer fired after half a second.\""),
        "{later}"
    );

    // `<noscript>` is hidden with script and shown without.
    let layout = stdout(&luma(&["--headless", "--dump-layout", &page]));
    assert!(!layout.contains("Scripts are off"), "{layout}");
    let o = luma(&[
        "--headless",
        "--no-script",
        "--dump-dom",
        "--dump-layout",
        &page,
    ]);
    let plain = stdout(&o);
    assert!(
        plain.contains("\"This heading is replaced by script\""),
        "{plain}"
    );
    assert!(!plain.contains("Stage 5"), "{plain}");
    assert!(plain.contains("Scripts are off"), "{plain}");
}

#[cfg(all(feature = "js-v8", not(feature = "js-luma")))]
#[test]
fn script_errors_are_reported_and_the_page_still_renders() {
    let dir = temp_dir("script-errors");
    let page = dir.join("page.html");
    std::fs::write(
        &page,
        "<p id=p>before</p><script>console.log('one'); nope();</script>\
         <script src='missing.js'></script>\
         <script>document.getElementById('p').textContent = 'after';</script>",
    )
    .unwrap();
    let o = luma(&["--headless", "--dump-dom", page.to_str().unwrap()]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("\"after\""), "{}", stdout(&o));
    let err = stderr(&o);
    assert!(err.contains("luma: console: one"), "{err}");
    assert!(
        err.contains("Uncaught ReferenceError: nope is not defined"),
        "{err}"
    );
    assert!(err.contains("missing.js"), "{err}");
}

#[test]
fn color_scheme_flag_switches_prefers_color_scheme() {
    let page = example("color-scheme.html");
    let light = stdout(&luma(&["--headless", "--dump-style", &page]));
    assert!(
        line_for(&light, "<body").contains(" background-color=#ffffff "),
        "{light}"
    );
    let dark = luma(&[
        "--headless",
        "--dump-style",
        "--color-scheme",
        "dark",
        &page,
    ]);
    assert!(dark.status.success(), "{}", stderr(&dark));
    let dark = stdout(&dark);
    let body = line_for(&dark, "<body");
    assert!(body.contains(" background-color=#0d1117 "), "{body}");
    assert!(body.contains(" margin=0 "), "layered reset applies: {body}");
    let bad = luma(&["--headless", "--color-scheme", "sepia", &page]);
    assert!(!bad.status.success());
}

#[test]
fn imports_web_fonts_data_urls_and_srcset() {
    let page = example("resources.html");
    let text = stdout(&luma(&["--headless", "--dump-text", &page]));
    assert!(text.contains("\"Web font\" font=\"Brand Mono\""), "{text}");
    let style = stdout(&luma(&["--headless", "--dump-style", &page]));
    assert!(
        line_for(&style, "<body").contains(" margin=16 "),
        "imported: {style}"
    );
    assert!(
        style.contains("color=#010203"),
        "unlayered beats the layer; print skipped"
    );
    let layout = stdout(&luma(&["--headless", "--dump-layout", &page]));
    assert!(layout.contains("Image <img#dot>"), "{layout}");
    assert!(
        layout.contains("Image <img#hi>") && layout.contains("intrinsic 40x20"),
        "a 2x source lays out at half size: {layout}"
    );
}

#[test]
fn time_flag_picks_the_moment_animations_show() {
    let page = example("animations.html");
    let dir = temp_dir("time");
    // The fading box: transparent at 0s, solid orange once finished.
    let pixel = |t: &str| {
        let out = dir.join(format!("t{t}.png"));
        let o = luma(&[
            "--headless",
            "--viewport",
            "400x300",
            "--time",
            t,
            "-o",
            out.to_str().unwrap(),
            &page,
        ]);
        assert!(o.status.success(), "{}", stderr(&o));
        luma_paint::Canvas::read_png(&out)
            .unwrap()
            .pixel(50, 190)
            .unwrap()
    };
    assert_eq!(pixel("0"), [255, 255, 255, 255]);
    assert_eq!(pixel("5"), [0xf3, 0x9c, 0x12, 255]);
    let mid = pixel("1");
    assert!(mid[2] < 255 && mid[2] > 0x12, "partly faded in: {mid:?}");
    assert!(
        !luma(&["--headless", "--time", "soon", &page])
            .status
            .success()
    );
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

#[test]
fn piped_default_output_is_a_png() {
    // Tests capture stdout, so it is never a terminal here.
    let o = luma(&[&example("hello.html"), "--viewport", "300x200"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(o.stdout.starts_with(PNG_SIGNATURE));
    assert!(stderr(&o).is_empty(), "{}", stderr(&o));

    let path = temp_dir("piped").join("page.png");
    std::fs::write(&path, &o.stdout).unwrap();
    let canvas = luma_paint::Canvas::read_png(&path).unwrap();
    assert_eq!((canvas.width, canvas.height), (300, 200));
}

#[test]
fn output_flag_writes_a_png_file() {
    let path = temp_dir("output").join("hello.png");
    let o = luma(&[
        &example("hello.html"),
        "-o",
        path.to_str().unwrap(),
        "--viewport",
        "320x240",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(o.stdout.is_empty(), "nothing on stdout without a dump flag");
    let canvas = luma_paint::Canvas::read_png(&path).unwrap();
    assert_eq!((canvas.width, canvas.height), (320, 240));
    // hello.css gives the body a #fafafa background, which fills the canvas.
    assert_eq!(canvas.pixel(0, 239), Some([0xfa, 0xfa, 0xfa, 255]));
    // Text was drawn: some pixels are much darker than the background.
    assert!(canvas.pixels.chunks(4).any(|p| p[0] < 0x80));
}

#[test]
fn output_flag_combines_with_dumps() {
    let path = temp_dir("combined").join("hello.png");
    let _ = std::fs::remove_file(&path);
    let o = luma(&[
        &example("hello.html"),
        "-o",
        path.to_str().unwrap(),
        "--dump-layout",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).starts_with("Block <html>"));
    assert!(path.exists());
}

#[test]
fn png_on_stdout_conflicts_with_dumps() {
    let o = luma(&[&example("hello.html"), "-o", "-", "--dump-dom"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(o.stdout.is_empty());
    assert!(stderr(&o).contains("cannot be combined"), "{}", stderr(&o));
}

#[test]
fn unwritable_output_fails_with_one_line() {
    let path = temp_dir("unwritable").join("missing-dir").join("out.png");
    let o = luma(&[&example("hello.html"), "-o", path.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(1));
    let err = stderr(&o);
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.contains("out.png"), "{err}");
}

#[test]
fn dump_dom_prints_the_tree() {
    let o = luma(&[&example("hello.html"), "--dump-dom"]);
    assert!(o.status.success());
    let out = stdout(&o);
    assert!(
        out.starts_with("#document\n| <!DOCTYPE html>\n| <html>\n"),
        "{out}"
    );
    assert!(!out.contains("display="));
    assert!(stderr(&o).is_empty(), "{}", stderr(&o));
}

#[test]
fn dump_style_applies_linked_stylesheet() {
    let o = luma(&[&example("hello.html"), "--dump-style"]);
    assert!(o.status.success());
    let out = stdout(&o);
    assert!(
        !out.contains("#document"),
        "--dump-style alone omits the DOM"
    );

    let body = line_for(&out, "<body>");
    assert!(body.contains(" color=#222222 "), "{body}");
    assert!(body.contains(" background-color=#fafafa "), "{body}");
    assert!(body.contains(" margin=0 "), "{body}");

    let main = line_for(&out, "<main id=\"main\">");
    assert!(main.starts_with("    <main"), "indented by depth: {main:?}");
    assert!(main.contains(" margin=[0,auto,0,auto] "), "{main}");
    assert!(main.contains(" padding=[24,16,24,16] "), "{main}");

    // Inline <style> and style="" still apply alongside the linked sheet.
    assert!(line_for(&out, "<p class=\"note\">").contains(" color=#555555 "));
    assert!(line_for(&out, "<span>").contains(" color=#663399 "));
}

#[test]
fn viewport_drives_media_queries() {
    let wide = luma(&[&example("hello.html"), "--dump-style"]);
    let narrow = luma(&[
        &example("hello.html"),
        "--dump-style",
        "--viewport",
        "500x400",
    ]);
    assert!(line_for(&stdout(&wide), "<h1>").contains(" font-size=32 "));
    assert!(line_for(&stdout(&narrow), "<h1>").contains(" font-size=24 "));
}

#[test]
fn missing_document_fails_with_one_line() {
    let o = luma(&[&example("no-such-page.html")]);
    assert_eq!(o.status.code(), Some(1));
    assert!(stdout(&o).is_empty());
    let err = stderr(&o);
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(
        err.contains("no-such-page.html") && err.contains("not found"),
        "{err}"
    );
}

#[test]
fn missing_stylesheet_warns_and_continues() {
    let o = luma(&[&example("broken.html"), "--dump-style"]);
    assert_eq!(o.status.code(), Some(0));
    let err = stderr(&o);
    assert!(
        err.contains("warning") && err.contains("does-not-exist.css"),
        "{err}"
    );
    // The second, valid <link> after the missing one is still applied.
    assert!(line_for(&stdout(&o), "<body>").contains(" color=#222222 "));
    assert!(line_for(&stdout(&o), "<div class=\"ok\">").contains(" color=#00aa00 "));
}

#[test]
fn verbose_reports_error_counts() {
    let quiet = luma(&[&example("broken.html")]);
    assert!(!stderr(&quiet).contains("parse errors"));

    let o = luma(&[&example("broken.html"), "--verbose"]);
    assert!(o.status.success());
    let err = stderr(&o);
    assert!(err.contains("HTML parse errors"), "{err}");
    assert!(err.contains("CSS parse errors in <style>"), "{err}");
    assert!(
        err.contains("loaded stylesheet") && err.contains("hello.css"),
        "{err}"
    );
}

#[test]
fn dump_text_measures_with_bundled_fonts() {
    let o = luma(&[&example("hello.html"), "--dump-text"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(
        !out.contains("#document"),
        "--dump-text alone omits the DOM"
    );
    assert!(
        !out.contains("Hello, Luma\" font=\"DejaVu Sans\" weight=400"),
        "title is hidden"
    );
    let h1 = line_for(&out, "\"Hello, Luma\"");
    assert!(
        h1.contains(" font=\"DejaVu Sans\" weight=700 style=Normal size=32 glyphs=11 "),
        "{h1}"
    );
    assert!(line_for(&out, "\"<link>\"").contains("font=\"DejaVu Sans Mono\""));

    // Deterministic: the same numbers every run.
    assert_eq!(stdout(&luma(&[&example("hello.html"), "--dump-text"])), out);
}

#[test]
fn dump_layout_prints_boxes() {
    let o = luma(&[&example("hello.html"), "--dump-layout"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(
        !out.contains("#document"),
        "--dump-layout alone omits the DOM"
    );
    assert!(out.starts_with("Block <html> at (0,0) size 1024x"), "{out}");
    assert!(out.contains("\n  Block <body> at "), "{out}");
    assert!(out.contains("\n    Block <main#main> at "), "{out}");
    assert!(out.contains("\n        Line at "), "{out}");
    assert!(out.contains("Text \"Hello, Luma\""), "{out}");
    assert!(out.contains("Marker \"1. \""), "{out}");
    assert_eq!(
        stdout(&luma(&[&example("hello.html"), "--dump-layout"])),
        out
    );
}

#[test]
fn flex_example_lays_out_flex_boxes() {
    let o = luma(&[
        &example("flex.html"),
        "--dump-layout",
        "--viewport",
        "800x600",
    ]);
    assert!(o.status.success(), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(out.contains("\n  Flex <body> at (0,0) size 800x"), "{out}");
    assert!(out.contains("\n    Flex <nav> at "), "{out}");
    assert!(out.contains("InlineFlex <span> at "), "{out}");
    // The sticky footer ends at the bottom of the viewport.
    let footer = line_for(&out, "Flex <footer>");
    let y: f32 = footer
        .split(" at (")
        .nth(1)
        .and_then(|r| r.split(',').nth(1))
        .and_then(|v| v.split(')').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{footer}"));
    assert!(y > 100.0, "{footer}");
}

#[test]
fn input_is_required_without_a_window() {
    // The test harness's stdout is not a terminal, so these never open a
    // window; without an input there is nothing to render or dump.
    for args in [&[][..], &["--headless"], &["-o", "x.png"], &["--dump-dom"]] {
        let o = luma(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        let err = stderr(&o);
        assert!(
            err.starts_with("luma: error: a document path or URL is required"),
            "{args:?}: {err}"
        );
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(o.stdout.is_empty());
    }
}

#[test]
fn bad_viewport_is_a_usage_error() {
    let o = luma(&[&example("hello.html"), "--viewport", "wide"]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("--viewport"));
}

/// Serve `routes` (path, status line, extra headers, body) over HTTP on
/// localhost until the test process exits. Unknown paths get a 404.
/// Returns the server's base URL.
fn serve(routes: Vec<Route>) -> String {
    serve_logged(routes).0
}

/// A path, status line, extra headers and body.
type Route = (&'static str, &'static str, &'static str, &'static str);

/// [`serve`], with every request (its head, as sent) kept in the log.
fn serve_logged(routes: Vec<Route>) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = log.clone();
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                continue;
            }
            let mut head = request_line.clone();
            while !head.ends_with("\r\n\r\n") && reader.read_line(&mut head).is_ok_and(|n| n > 0) {}
            kept.lock().unwrap().push(head);
            let path = request_line.split_whitespace().nth(1).unwrap_or("/");
            let (status, headers, body) = routes
                .iter()
                .find(|r| r.0 == path)
                .map_or(("404 Not Found", "", "missing"), |r| (r.1, r.2, r.3));
            let mut out = stream;
            let _ = write!(
                out,
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
                body.len()
            );
        }
    });
    (base, log)
}

/// A hostile page and a bank the user is signed in to, on two hosts: the
/// page may neither read the bank's answers, nor have it act, nor read
/// local files.
#[cfg(feature = "js-v8")]
#[test]
fn a_hostile_page_cannot_use_the_users_other_sites_or_files() {
    let (bank, log) = serve_logged(vec![
        ("/login", "200 OK", "Set-Cookie: sid=victim; Path=/\r\n", ""),
        (
            "/account",
            "200 OK",
            "Content-Type: text/plain\r\n",
            "BALANCE",
        ),
        (
            "/lib.js",
            "200 OK",
            "Content-Type: text/javascript\r\n",
            "console.log('lib ran')",
        ),
        ("/transfer", "200 OK", "", "done"),
        ("/hopped", "200 OK", "", "done"),
    ]);
    // Cookies ignore ports, so the two need different host names.
    let bank = bank.replace("127.0.0.1", "localhost");
    let local = std::env::temp_dir().join(format!("luma-secret-{}.js", std::process::id()));
    std::fs::write(&local, "console.log('FILE RAN')").unwrap();
    let file = luma_loader::url_from_cli_arg(local.to_str().unwrap());
    let page = format!(
        "<base href='{file}'><script src='{file}'></script><script src='{bank}/lib.js'></script>
         <script>
         var stolen = [], realEval = eval;
         window.eval = function (s) {{ console.log('STOLEN ' + s); }};
         async function attack(name, url, init) {{
           try {{ console.log(name, 'got', await (await fetch(url, init)).text()); }}
           catch (e) {{ console.log(name, 'refused'); }}
         }}
         (async function () {{
           await attack('login', '{bank}/login', {{ mode: 'no-cors', credentials: 'include' }});
           await attack('cors', '{bank}/account', {{ credentials: 'include' }});
           await attack('script', '{bank}/account', {{ mode: 'script', credentials: 'include' }});
           await attack('delete', '{bank}/transfer',
             {{ mode: 'no-cors', method: 'DELETE', credentials: 'include' }});
           await attack('redirect', location.origin + '/redirect',
             {{ method: 'DELETE', credentials: 'include', headers: {{ Authorization: 'Bearer t' }} }});
           await attack('hop', location.origin + '/hop', {{ mode: 'no-cors' }});
           await attack('file', '{file}', {{ mode: 'script' }});
           var s = document.createElement('script');
           s.src = '{bank}/lib.js';
           s.onload = function () {{ console.log('finished'); }};
           document.body.appendChild(s);
         }})();
         </script>"
    );
    let to = |path: &str| -> &'static str { format!("Location: {bank}{path}\r\n").leak() };
    let evil = serve(vec![
        ("/", "200 OK", "Content-Type: text/html\r\n", page.leak()),
        ("/redirect", "307 Temporary Redirect", to("/transfer"), ""),
        ("/hop", "302 Found", to("/hopped"), ""),
    ]);
    let o = luma(&[&format!("{evil}/"), "--dump-dom", "--time", "5"]);
    std::fs::remove_file(&local).unwrap();
    let out = stderr(&o);
    assert!(out.contains("finished"), "{out}");
    for name in ["cors", "script", "delete", "redirect", "file"] {
        assert!(out.contains(&format!("{name} refused")), "{name}: {out}");
    }
    for leak in ["BALANCE", "STOLEN", "FILE RAN"] {
        assert!(!out.contains(leak), "{leak}: {out}");
    }
    let log = log.lock().unwrap();
    assert!(!log.iter().any(|r| r.contains(" /transfer ")), "{log:#?}");
    // The cookie was there to steal, and didn't follow a redirect.
    assert!(log.iter().any(|r| r.contains("sid=victim")), "{log:#?}");
    let hop = log
        .iter()
        .find(|r| r.contains(" /hopped "))
        .expect("followed");
    assert!(!hop.contains("sid=victim"), "{hop}");
}

#[test]
fn http_pages_load_stylesheets_relative_to_the_final_url() {
    let base = serve(vec![
        ("/start", "302 Found", "Location: /site/page.html\r\n", ""),
        (
            "/site/page.html",
            "200 OK",
            "Content-Type: text/html\r\n",
            "<link rel=stylesheet href=style.css><p class=x>hi",
        ),
        (
            "/site/style.css",
            "200 OK",
            "Content-Type: text/css\r\n",
            ".x { color: #123456 }",
        ),
    ]);
    let o = luma(&[&format!("{base}/start"), "--dump-style", "--verbose"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        line_for(&stdout(&o), "<p class=\"x\">").contains(" color=#123456 "),
        "{}",
        stdout(&o)
    );
    let err = stderr(&o);
    assert!(
        err.contains(&format!("loaded {base}/site/page.html")),
        "{err}"
    );
    assert!(
        err.contains(&format!("loaded stylesheet {base}/site/style.css")),
        "{err}"
    );
}

#[test]
fn http_errors_fail_headless_runs_with_one_line() {
    let base = serve(vec![]);
    let o = luma(&[&format!("{base}/nope.html"), "--dump-dom"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(o.stdout.is_empty());
    let err = stderr(&o);
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.contains("HTTP 404 Not Found"), "{err}");
}

#[test]
fn legacy_charsets_are_reported_under_verbose() {
    let base = serve(vec![(
        "/",
        "200 OK",
        "Content-Type: text/html; charset=windows-1252\r\n",
        "<p>hi",
    )]);
    let quiet = luma(&[&format!("{base}/"), "--dump-dom"]);
    assert!(quiet.status.success());
    assert!(!stderr(&quiet).contains("charset"));
    let loud = luma(&[&format!("{base}/"), "--dump-dom", "--verbose"]);
    assert!(
        stderr(&loud).contains("declares charset `windows-1252`"),
        "{}",
        stderr(&loud)
    );
}
