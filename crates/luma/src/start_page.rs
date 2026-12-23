//! The page the window opens on when no document is given: how to use the
//! address bar, the keyboard shortcuts, and links to the example pages.

use std::path::Path;

use luma_loader::Url;

/// The start page's address. The address bar shows it as empty.
pub const START_URL: &str = "about:start";

/// The start page's URL.
pub fn start_url() -> Url {
    Url::parse(START_URL).expect("`about:start` is a valid URL")
}

/// The start page's HTML. The example pages are listed when Luma runs from
/// its source tree, where they exist.
pub fn start_page() -> String {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let mut pages: Vec<_> = std::fs::read_dir(&examples)
        .map(|dir| {
            dir.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "html"))
                .collect()
        })
        .unwrap_or_default();
    pages.sort();
    let list: String = pages
        .iter()
        .filter_map(|p| {
            let url = Url::from_file_path(p).ok()?;
            let name = p.file_name()?.to_string_lossy().into_owned();
            Some(format!(
                "<li><a href=\"{url}\">{}</a></li>\n",
                escape(&name)
            ))
        })
        .collect();
    let examples = if list.is_empty() {
        String::new()
    } else {
        format!("<h2>Examples</h2>\n<ul>\n{list}</ul>\n")
    };
    format!(
        "<!DOCTYPE html>\n\
         <html><head><title>New page</title>\n\
         <style>\n\
         body {{ margin: 0; padding: 48px 32px; background: #fafafa; color: #222;\n\
                 font-family: sans-serif; line-height: 1.5 }}\n\
         main {{ max-width: 600px; margin: 0 auto }}\n\
         h1 {{ font-size: 32px; margin: 0 0 8px 0 }}\n\
         h2 {{ font-size: 18px; margin: 32px 0 8px 0 }}\n\
         .lead {{ color: #555; margin: 0 }}\n\
         ul {{ margin: 0; padding-left: 24px }}\n\
         .keys {{ display: flex; flex-wrap: wrap; gap: 4px 16px }}\n\
         .keys div {{ flex: 1 1 260px }}\n\
         kbd {{ font-family: monospace; padding: 0 4px; border: 1px solid #ccc; background: white }}\n\
         </style></head>\n\
         <body><main>\n\
         <h1>Luma</h1>\n\
         <p class=\"lead\">Type a path or URL in the address bar above and press Enter.</p>\n\
         {examples}\
         <h2>Keys</h2>\n\
         <div class=\"keys\">\n\
         <div><kbd>{cmd}+L</kbd> address bar</div>\n\
         <div><kbd>{cmd}+V</kbd> paste an address</div>\n\
         <div><kbd>{cmd}+[</kbd> <kbd>{cmd}+]</kbd> back and forward</div>\n\
         <div><kbd>{cmd}+R</kbd> reload</div>\n\
         <div><kbd>Space</kbd> <kbd>Page Down</kbd> scroll</div>\n\
         <div><kbd>Esc</kbd> stop loading, or quit</div>\n\
         </div>\n\
         </main></body></html>\n",
        cmd = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        },
    )
}

/// Escape text for inclusion in HTML.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_the_examples_as_file_links() {
        let html = start_page();
        assert!(html.contains("<title>New page</title>"));
        assert!(
            html.contains("examples/hello.html\">hello.html</a>"),
            "{html}"
        );
        let doc = luma_html::parse(&html);
        let links = doc
            .descendants(doc.root())
            .filter(|&n| doc.element(n).is_some_and(|e| e.name == "a"))
            .count();
        assert!(links >= 7, "one per example: {links}");
    }
}
