//! A generated page explaining why a document could not be loaded, shown in
//! the window instead of exiting so the window stays usable.

use luma_loader::{LoadError, Resource, Url};

/// A self-contained HTML page describing `error` for `url`.
///
/// The resource's URL is `url`, so the page "is" the address that failed.
pub fn error_page(url: &Url, error: &LoadError) -> Resource {
    let heading = match error {
        LoadError::NotFound => "File not found",
        LoadError::Io(_) => "Couldn't read this file",
        LoadError::UnsupportedScheme(_) => "Luma can't open this kind of address",
        LoadError::Http { status: 404 | 410 } => "Page not found",
        LoadError::Http { status } if *status >= 500 => "The server had a problem",
        LoadError::Http { .. } => "The server refused the request",
        LoadError::Network(_) => "Couldn't reach the server",
    };
    let html = format!(
        "<!DOCTYPE html>\n\
         <html><head><title>{title}</title>\n\
         <style>\n\
         body {{ margin: 0; padding: 48px 32px; background: #f6f6f4; color: #222;\n\
                 font-family: sans-serif; line-height: 1.5 }}\n\
         main {{ max-width: 600px; margin: 0 auto }}\n\
         h1 {{ font-size: 24px; margin: 0 0 16px 0 }}\n\
         .url {{ font-family: monospace; color: #555 }}\n\
         .detail {{ padding: 12px 16px; background: #fff; border: 1px solid #ddd;\n\
                    border-left: 4px solid #c0392b; font-family: monospace }}\n\
         </style></head>\n\
         <body><main>\n\
         <h1>{heading}</h1>\n\
         <p class=\"url\">{url}</p>\n\
         <p class=\"detail\">{detail}</p>\n\
         </main></body></html>\n",
        title = escape(&format!("{heading} - Luma")),
        heading = escape(heading),
        url = escape(url.as_str()),
        detail = escape(&error.to_string()),
    );
    Resource {
        url: url.clone(),
        bytes: html.into_bytes(),
        content_type: Some("text/html".to_owned()),
        charset: None,
    }
}

/// Escape text for use in HTML content or a quoted attribute.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn describes_the_error_and_the_address() {
        let page = error_page(
            &url("https://example.com/missing"),
            &LoadError::Http { status: 404 },
        );
        let doc = luma_html::parse(&page.text());
        let text = doc.text_content(doc.root());
        assert!(text.contains("Page not found"), "{text}");
        assert!(text.contains("https://example.com/missing"), "{text}");
        assert!(text.contains("HTTP 404 Not Found"), "{text}");
        assert_eq!(page.url, url("https://example.com/missing"));
    }

    #[test]
    fn headings_follow_the_kind_of_error() {
        let heading = |e: LoadError| {
            let page = error_page(&url("https://a.example/"), &e);
            let doc = luma_html::parse(&page.text());
            let h1 = doc
                .descendants(doc.root())
                .find(|&id| doc.element(id).is_some_and(|e| e.name == "h1"))
                .unwrap();
            doc.text_content(h1)
        };
        assert_eq!(
            heading(LoadError::Http { status: 503 }),
            "The server had a problem"
        );
        assert_eq!(
            heading(LoadError::Http { status: 403 }),
            "The server refused the request"
        );
        assert_eq!(
            heading(LoadError::Network("x".into())),
            "Couldn't reach the server"
        );
        assert_eq!(heading(LoadError::NotFound), "File not found");
    }

    #[test]
    fn untrusted_text_is_escaped() {
        let page = error_page(
            &url("https://a.example/"),
            &LoadError::Network("<script>alert('x')</script> & \"q\"".into()),
        );
        let html = page.text();
        assert!(!html.contains("<script>"), "{html}");
        assert!(
            html.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; &quot;q&quot;"),
            "{html}"
        );
    }
}
