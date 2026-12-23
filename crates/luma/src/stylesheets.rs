//! Discovery and loading of `<link rel=stylesheet>` sheets.
//!
//! Follows the [HTML `link` type "stylesheet"][spec] closely enough for
//! static pages: `rel` is a case-insensitive, whitespace-separated token
//! list; alternate stylesheets are not applied; a missing or empty `href`
//! is ignored. A `media` attribute wraps the sheet in an `@media` rule; the
//! `disabled` and `type` attributes are ignored.
//!
//! [spec]: https://html.spec.whatwg.org/multipage/links.html#link-type-stylesheet

use luma_css::{MediaRule, Rule, Stylesheet};
use luma_dom::{Document, NodeId};
use luma_loader::Url;

/// A linked stylesheet that loaded successfully.
pub struct LinkedSheet {
    /// Where the sheet was loaded from.
    pub url: Url,
    /// The parsed sheet.
    pub sheet: Stylesheet,
    /// How many CSS parse errors were recovered from.
    pub error_count: usize,
}

/// Whether a `rel` attribute value asks for a (non-alternate) stylesheet.
pub fn is_stylesheet_rel(rel: &str) -> bool {
    let mut stylesheet = false;
    for token in rel.split_ascii_whitespace() {
        if token.eq_ignore_ascii_case("alternate") {
            return false;
        }
        stylesheet |= token.eq_ignore_ascii_case("stylesheet");
    }
    stylesheet
}

/// Whether `<link>` `el` is a stylesheet once its `onload` handler has
/// run: the common script-free idiom for loading CSS without blocking,
/// `<link rel=preload as=style onload="this.rel='stylesheet'">`. With no
/// script to run the handler, Luma recognises it instead.
fn preloaded_stylesheet(el: &luma_dom::Element) -> bool {
    let preload = el.attr("rel").is_some_and(|r| {
        r.split_ascii_whitespace()
            .any(|t| t.eq_ignore_ascii_case("preload"))
    });
    let style = el
        .attr("as")
        .is_some_and(|a| a.trim().eq_ignore_ascii_case("style"));
    let promotes = el.attr("onload").is_some_and(|h| {
        let h = h.to_ascii_lowercase();
        h.contains("rel") && h.contains("stylesheet")
    });
    preload && style && promotes
}

/// The `media` a stylesheet `<link>` ends up with: the
/// `media="print" onload="this.media='all'"` idiom (load without blocking,
/// then apply everywhere) applies everywhere.
pub fn link_media(el: &luma_dom::Element) -> Option<&str> {
    let media = el.attr("media")?;
    let onload = el.attr("onload").unwrap_or("").to_ascii_lowercase();
    let applies_everywhere = onload.contains("media") && onload.contains("all");
    (!applies_everywhere).then_some(media)
}

/// The `href` of every stylesheet `<link>` in the document, in tree order
/// (including ones a no-script `onload` idiom would make stylesheets).
pub fn stylesheet_links(doc: &Document) -> Vec<(NodeId, &str)> {
    doc.descendants(doc.root())
        .filter_map(|id| {
            let el = doc.element(id)?;
            if el.name != "link"
                || !(is_stylesheet_rel(el.attr("rel")?) || preloaded_stylesheet(el))
            {
                return None;
            }
            let href = el.attr("href")?;
            (!href.trim().is_empty()).then_some((id, href))
        })
        .collect()
}

/// Resolve, load, and parse every linked stylesheet, in document order.
///
/// Sheets that fail to resolve or load are skipped; a human-readable
/// warning for each is returned alongside the sheets that did load.
pub fn load_linked_stylesheets(doc: &Document, base: &Url) -> (Vec<LinkedSheet>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut targets = Vec::new();
    for (id, href) in stylesheet_links(doc) {
        let media = doc.element(id).and_then(link_media);
        match luma_loader::resolve(base, href) {
            Some(url) => targets.push((url, media, id)),
            None => warnings.push(format!("invalid stylesheet URL `{href}`")),
        }
    }
    // Fetch them all at once; parse and inline imports in order.
    let fetched =
        crate::images::parallel_map(&targets, |(url, ..)| luma_loader::load_for(url, base));
    let mut sheets = Vec::new();
    for ((url, media, id), result) in targets.into_iter().zip(fetched) {
        match result {
            Ok(resource) => {
                let (sheet, errors) = luma_css::parse_stylesheet_with_errors(&resource.text());
                let mut seen = vec![resource.url.clone()];
                let sheet = inline_imports(sheet, &resource.url, 0, &mut seen, &mut warnings);
                let mut sheet = match media {
                    Some(m) => with_media(sheet, m),
                    None => sheet,
                };
                sheet.owner = Some(id.index());
                sheets.push(LinkedSheet {
                    url,
                    sheet,
                    error_count: errors.len(),
                });
            }
            Err(e) => warnings.push(format!("could not load stylesheet {url}: {e}")),
        }
    }
    (sheets, warnings)
}

/// How deeply `@import`s may nest.
const MAX_IMPORT_DEPTH: usize = 8;

/// Replace each `@import` in `sheet` (resolved against `base`) with the
/// imported sheet's rules, recursively, wrapped in its `layer`,
/// `supports()` and media conditions. Imports after the first style rule
/// are invalid and dropped, as are cycles and imports nested too deeply.
///
/// Every `url()` in the sheet is made absolute against `base` first, since
/// the page that uses the sheet resolves them against its own URL.
pub fn inline_imports(
    mut sheet: Stylesheet,
    base: &Url,
    depth: usize,
    seen: &mut Vec<Url>,
    warnings: &mut Vec<String>,
) -> Stylesheet {
    absolutize_urls(&mut sheet.rules, base);
    let mut rules = Vec::with_capacity(sheet.rules.len());
    let mut imports_allowed = true;
    for rule in sheet.rules {
        let Rule::Import(import) = rule else {
            if !matches!(rule, Rule::LayerStatement(_)) {
                imports_allowed = false;
            }
            rules.push(rule);
            continue;
        };
        if !imports_allowed {
            continue;
        }
        let Some(url) = luma_loader::resolve(base, &import.url) else {
            warnings.push(format!("invalid stylesheet URL `{}`", import.url));
            continue;
        };
        if depth >= MAX_IMPORT_DEPTH || seen.contains(&url) {
            continue;
        }
        let resource = match luma_loader::load_for(&url, base) {
            Ok(r) => r,
            Err(e) => {
                warnings.push(format!("could not load stylesheet {url}: {e}"));
                continue;
            }
        };
        seen.push(url);
        let imported = luma_css::parse_stylesheet(&resource.text());
        let imported = inline_imports(imported, &resource.url, depth + 1, seen, warnings);
        let mut inner = imported.rules;
        if let Some(name) = import.layer {
            inner = vec![Rule::Layer(luma_css::LayerRule { name, rules: inner })];
        }
        if let Some(condition) = import.supports {
            inner = vec![Rule::Supports(luma_css::SupportsRule {
                condition,
                rules: inner,
            })];
        }
        if !import.media.is_empty() {
            inner = vec![Rule::Media(MediaRule {
                queries: import.media,
                rules: inner,
            })];
        }
        rules.extend(inner);
    }
    Stylesheet { rules, owner: None }
}

/// Make the `url()`s (and `src()`s) in `rules` absolute against `base`,
/// the URL of the sheet they come from. References to a fragment of the
/// document itself (`url(#clip)`) are left alone.
pub fn absolutize_urls(rules: &mut [Rule], base: &Url) {
    use luma_css::{ComponentValue, Token};
    fn fix(u: &mut String, base: &Url) {
        let t = u.trim();
        if t.is_empty() || t.starts_with('#') {
            return;
        }
        if let Some(abs) = luma_loader::resolve(base, t) {
            *u = abs.to_string();
        }
    }
    fn values(vs: &mut [ComponentValue], base: &Url) {
        for v in vs {
            match v {
                ComponentValue::Token(Token::Url(u)) => fix(u, base),
                ComponentValue::Function { name, args } => {
                    if name.eq_ignore_ascii_case("url") || name.eq_ignore_ascii_case("src") {
                        for a in args.iter_mut() {
                            if let ComponentValue::Token(Token::Str(s)) = a {
                                fix(s, base);
                            }
                        }
                    } else {
                        values(args, base);
                    }
                }
                ComponentValue::Block { content, .. } => values(content, base),
                ComponentValue::Token(_) => {}
            }
        }
    }
    fn decls(ds: &mut [luma_css::Declaration], base: &Url) {
        for d in ds {
            values(&mut d.value, base);
        }
    }
    for rule in rules {
        match rule {
            Rule::Style(s) => decls(&mut s.declarations, base),
            Rule::FontFace(d) => decls(d, base),
            Rule::Keyframes(k) => {
                for f in &mut k.frames {
                    decls(&mut f.declarations, base);
                }
            }
            Rule::Media(m) => absolutize_urls(&mut m.rules, base),
            Rule::Supports(s) => absolutize_urls(&mut s.rules, base),
            Rule::Layer(l) => absolutize_urls(&mut l.rules, base),
            Rule::Container(c) => absolutize_urls(&mut c.rules, base),
            Rule::LayerStatement(_) | Rule::Property(_) | Rule::Import(_) => {}
        }
    }
}

/// The sheets `@import`ed by the document's `<style>` elements, inlined,
/// in document order. `luma-style` parses `<style>` elements itself and
/// can't fetch, so these are passed with the linked sheets (which puts
/// them earlier in the cascade than their `<style>`, a simplification).
pub fn style_element_imports(doc: &Document, base: &Url) -> (Vec<Stylesheet>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut out = Vec::new();
    for id in doc.descendants(doc.root()) {
        if doc.element(id).is_none_or(|e| e.name != "style") {
            continue;
        }
        let sheet = luma_css::parse_stylesheet(&doc.text_content(id));
        let imports: Vec<Rule> = sheet
            .rules
            .into_iter()
            .take_while(|r| {
                matches!(
                    r,
                    Rule::Import(_) | Rule::LayerStatement(_) | Rule::Property(_)
                )
            })
            .filter(|r| matches!(r, Rule::Import(_)))
            .collect();
        if imports.is_empty() {
            continue;
        }
        let mut seen = Vec::new();
        let imports = Stylesheet {
            rules: imports,
            owner: None,
        };
        let mut sheet = inline_imports(imports, base, 0, &mut seen, &mut warnings);
        sheet.owner = Some(id.index());
        out.push(sheet);
    }
    (out, warnings)
}

/// The fonts of every `@font-face` rule in `sheets` (also inside
/// `@media`, `@supports` and `@layer`) whose `src` lists a TrueType,
/// OpenType, WOFF, or WOFF2 file that loads. `url()`s resolve against
/// `base`; `local()` and other formats (EOT, SVG) are skipped.
///
/// When several rules give the same family, weight and style for different
/// `unicode-range` subsets, only the one covering most of `page_text` is
/// used (and downloaded): a face is chosen per family, not per character.
/// Of a rule's sources, later ones are fetched only if earlier ones fail.
pub fn load_web_fonts(
    sheets: &[Stylesheet],
    base: &Url,
    page_text: &str,
    warnings: &mut Vec<String>,
) -> Vec<luma_text::WebFont> {
    fn walk<'a>(rules: &'a [Rule], out: &mut Vec<&'a [luma_css::Declaration]>) {
        for r in rules {
            match r {
                Rule::FontFace(d) => out.push(d),
                Rule::Media(m) => walk(&m.rules, out),
                Rule::Supports(s) => walk(&s.rules, out),
                Rule::Layer(l) => walk(&l.rules, out),
                _ => {}
            }
        }
    }
    let mut faces = Vec::new();
    for sheet in sheets {
        walk(&sheet.rules, &mut faces);
    }
    let faces: Vec<FaceSource> = faces
        .into_iter()
        .filter_map(|decls| face_source(decls, base))
        .collect();
    let faces = best_subsets(faces, page_text);
    // Fetch each face's first source, all at once; then the next source of
    // those that failed, and so on.
    let mut files: std::collections::HashMap<Url, std::sync::Arc<Vec<u8>>> =
        std::collections::HashMap::new();
    let mut failed: Vec<Url> = Vec::new();
    let mut errors: std::collections::HashMap<Url, String> = std::collections::HashMap::new();
    let mut chosen: Vec<Option<std::sync::Arc<Vec<u8>>>> = vec![None; faces.len()];
    let rounds = faces.iter().map(|f| f.candidates.len()).max().unwrap_or(0);
    for _ in 0..rounds {
        let mut urls: Vec<Url> = Vec::new();
        for (i, face) in faces.iter().enumerate() {
            if chosen[i].is_some() {
                continue;
            }
            // The first source not known to fail.
            if let Some(url) = face.candidates.iter().find(|u| !failed.contains(u))
                && !files.contains_key(url)
                && !urls.contains(url)
            {
                urls.push(url.clone());
            }
        }
        let fetched = crate::images::parallel_map(&urls, |url| {
            luma_loader::load_for(url, base).map(|r| std::sync::Arc::new(r.bytes))
        });
        for (url, result) in urls.into_iter().zip(fetched) {
            match result.map_err(|e| e.to_string()).and_then(|bytes| {
                font_file(&bytes).unwrap_or_else(|| Err("not a font file".to_owned()))
            }) {
                Ok(sfnt) => {
                    files.insert(url, sfnt);
                }
                Err(e) => {
                    errors.insert(url.clone(), e);
                    failed.push(url);
                }
            }
        }
        for (i, face) in faces.iter().enumerate() {
            if chosen[i].is_none() {
                chosen[i] = face
                    .candidates
                    .iter()
                    .find(|u| !failed.contains(u))
                    .and_then(|u| files.get(u))
                    .cloned();
            }
        }
    }
    // Report the faces that ended up with nothing, by their last source.
    for (face, bytes) in faces.iter().zip(&chosen) {
        if bytes.is_none()
            && let Some(url) = face.candidates.last()
            && let Some(e) = errors.get(url)
        {
            let message = format!("could not load font {url}: {e}");
            if !warnings.contains(&message) {
                warnings.push(message);
            }
        }
    }
    faces
        .into_iter()
        .zip(chosen)
        .filter_map(|(face, bytes)| {
            Some(luma_text::WebFont {
                family: face.family,
                bytes: bytes?,
                weight: face.weight,
                style: face.style,
            })
        })
        .collect()
}

/// Of faces that share a family, weight and style but cover different
/// `unicode-range`s, keep the one that covers the most of `page_text`
/// (the last on a tie, as Google Fonts lists the Latin subset last).
/// Faces without a `unicode-range` are all kept.
fn best_subsets(faces: Vec<FaceSource>, page_text: &str) -> Vec<FaceSource> {
    let mut counts: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    for c in page_text.chars().filter(|c| !c.is_whitespace()) {
        *counts.entry(c as u32).or_default() += 1;
    }
    // Generated content and form controls use ASCII even on a page
    // without any.
    let score = |face: &FaceSource| -> usize {
        face.ranges
            .iter()
            .map(|&(lo, hi)| {
                let ascii = if lo <= 0x7a && hi >= 0x61 { 1 } else { 0 };
                ascii
                    + counts
                        .iter()
                        .filter(|(c, _)| (lo..=hi).contains(*c))
                        .map(|(_, n)| n)
                        .sum::<usize>()
            })
            .sum()
    };
    let key = |f: &FaceSource| (f.family.to_lowercase(), f.weight, f.style.map(|s| s as u8));
    let mut best: std::collections::HashMap<_, (usize, usize)> = std::collections::HashMap::new();
    for (i, face) in faces.iter().enumerate() {
        if face.ranges.is_empty() {
            continue;
        }
        let s = score(face);
        let entry = best.entry(key(face)).or_insert((i, s));
        if s >= entry.1 {
            *entry = (i, s);
        }
    }
    faces
        .into_iter()
        .enumerate()
        .filter(|(i, face)| {
            face.ranges.is_empty() || best.get(&key(face)).is_some_and(|&(b, _)| b == *i)
        })
        .map(|(_, face)| face)
        .collect()
}

/// A `unicode-range` descriptor's ranges: `U+26`, `U+0-7F`, `U+4??`.
fn parse_unicode_ranges(value: &[luma_css::ComponentValue]) -> Vec<(u32, u32)> {
    value
        .iter()
        .filter_map(|cv| cv.as_ident())
        .filter_map(|s| {
            let s = s.strip_prefix("U+").or_else(|| s.strip_prefix("u+"))?;
            let (lo, hi) = match s.split_once('-') {
                Some((a, b)) => (
                    u32::from_str_radix(a, 16).ok()?,
                    u32::from_str_radix(b, 16).ok()?,
                ),
                None if s.contains('?') => (
                    u32::from_str_radix(&s.replace('?', "0"), 16).ok()?,
                    u32::from_str_radix(&s.replace('?', "F"), 16).ok()?,
                ),
                None => {
                    let v = u32::from_str_radix(s, 16).ok()?;
                    (v, v)
                }
            };
            (lo <= hi).then_some((lo, hi))
        })
        .collect()
}

/// A downloaded font file as OpenType: as it is, or decoded from WOFF or
/// WOFF2. `None` for other formats.
fn font_file(bytes: &std::sync::Arc<Vec<u8>>) -> Option<Result<std::sync::Arc<Vec<u8>>, String>> {
    match bytes.get(..4).unwrap_or(&[]) {
        [0, 1, 0, 0] | b"OTTO" | b"true" => Some(Ok(bytes.clone())),
        b"wOFF" => Some(
            wuff::decompress_woff1(bytes)
                .map(std::sync::Arc::new)
                .map_err(|e| format!("{e:?}")),
        ),
        b"wOF2" => Some(
            wuff::decompress_woff2(bytes)
                .map(std::sync::Arc::new)
                .map_err(|e| format!("{e:?}")),
        ),
        _ => None,
    }
}

/// An `@font-face` rule: its descriptors and the files Luma could use, in
/// order of preference.
struct FaceSource {
    family: String,
    /// `unicode-range`; empty means all characters.
    ranges: Vec<(u32, u32)>,
    /// The lightest and heaviest `font-weight` it is for.
    weight: Option<(u16, u16)>,
    style: Option<luma_style::FontStyle>,
    candidates: Vec<Url>,
}

/// One `@font-face` rule's font, if it has a usable source.
/// The family, descriptors and usable sources (TrueType or OpenType) of
/// an `@font-face` rule.
fn face_source(decls: &[luma_css::Declaration], base: &Url) -> Option<FaceSource> {
    use luma_css::{ComponentValue, Token};
    let get = |name: &str| {
        decls
            .iter()
            .rev()
            .find(|d| d.name == name)
            .map(|d| &d.value)
    };
    let family = match get("font-family")?.as_slice() {
        [ComponentValue::Token(Token::Str(s))] => s.clone(),
        idents => idents
            .iter()
            .map(|cv| cv.as_ident())
            .collect::<Option<Vec<_>>>()?
            .join(" "),
    };
    let weights: Vec<u16> = get("font-weight")
        .into_iter()
        .flatten()
        .filter_map(|cv| match cv {
            ComponentValue::Token(Token::Number { value, .. }) => Some(*value as u16),
            cv => match cv.as_ident()?.to_ascii_lowercase().as_str() {
                "normal" => Some(400),
                "bold" => Some(700),
                _ => None,
            },
        })
        .collect();
    let weight = match weights[..] {
        [weight] => Some((weight, weight)),
        [a, b] => Some((a.min(b), a.max(b))),
        _ => None,
    };
    let style = match get("font-style")
        .and_then(|v| v.first())
        .and_then(|cv| cv.as_ident())
    {
        Some(s) if s.eq_ignore_ascii_case("italic") => Some(luma_style::FontStyle::Italic),
        Some(s) if s.eq_ignore_ascii_case("oblique") => Some(luma_style::FontStyle::Oblique),
        Some(s) if s.eq_ignore_ascii_case("normal") => Some(luma_style::FontStyle::Normal),
        _ => None,
    };
    let mut candidates = Vec::new();
    for source in get("src")?.split(|cv| matches!(cv, ComponentValue::Token(Token::Comma))) {
        let mut url = None;
        let mut format_ok = true;
        for cv in source {
            match cv {
                ComponentValue::Token(Token::Url(u)) => url = Some(u.clone()),
                ComponentValue::Function { name, args } => {
                    let arg = args.iter().find_map(|a| match a {
                        ComponentValue::Token(Token::Str(s)) => Some(s.to_ascii_lowercase()),
                        ComponentValue::Token(Token::Ident(s)) => Some(s.to_ascii_lowercase()),
                        _ => None,
                    });
                    match name.to_ascii_lowercase().as_str() {
                        "url" => {
                            url = args.iter().find_map(|a| match a {
                                ComponentValue::Token(Token::Str(s)) => Some(s.clone()),
                                _ => None,
                            });
                        }
                        "format" => {
                            format_ok = matches!(
                                arg.as_deref(),
                                Some("truetype" | "opentype" | "ttf" | "otf" | "woff" | "woff2")
                            );
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        let Some(url) = url.filter(|_| format_ok) else {
            continue;
        };
        // Formats Luma can't read, by extension (ignoring any query).
        let path = url
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if [".eot", ".svg", ".svgz"]
            .iter()
            .any(|ext| path.ends_with(ext))
        {
            continue;
        }
        if let Some(resolved) = luma_loader::resolve(base, &url)
            && !candidates.contains(&resolved)
        {
            candidates.push(resolved);
        }
    }
    let ranges = get("unicode-range")
        .map(|v| parse_unicode_ranges(v))
        .unwrap_or_default();
    (!candidates.is_empty()).then_some(FaceSource {
        family,
        ranges,
        weight,
        style,
        candidates,
    })
}

/// `sheet` applied only where `media` (a media query list) matches.
pub fn with_media(sheet: Stylesheet, media: &str) -> Stylesheet {
    if media.trim().is_empty() {
        return sheet;
    }
    Stylesheet {
        rules: vec![Rule::Media(MediaRule {
            queries: luma_css::parse_media_query_list(media),
            rules: sheet.rules,
        })],
        owner: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rel_tokens() {
        assert!(is_stylesheet_rel("stylesheet"));
        assert!(is_stylesheet_rel("StyleSheet"));
        assert!(is_stylesheet_rel("  preload\tstylesheet\n"));
        assert!(!is_stylesheet_rel("alternate stylesheet"));
        assert!(!is_stylesheet_rel("stylesheet ALTERNATE"));
        assert!(!is_stylesheet_rel("stylesheets"));
        assert!(!is_stylesheet_rel("icon"));
        assert!(!is_stylesheet_rel(""));
    }

    #[test]
    fn links_in_document_order() {
        let doc = luma_html::parse(
            r#"<link rel=stylesheet href=a.css>
               <link rel=icon href=favicon.ico>
               <link rel="STYLESHEET" href="b.css">
               <link rel=stylesheet>
               <link rel=stylesheet href="  ">
               <link href=c.css>
               <body><link rel="stylesheet" href="d.css"></body>"#,
        );
        let hrefs: Vec<&str> = stylesheet_links(&doc).into_iter().map(|(_, h)| h).collect();
        assert_eq!(hrefs, ["a.css", "b.css", "d.css"]);
    }

    #[test]
    fn media_attribute_wraps_the_sheet() {
        let sheet = luma_css::parse_stylesheet("p { color: red }");
        let doc = luma_html::parse("<p>x</p>");
        let color = |sheet: &Stylesheet, width: f32| {
            let viewport = luma_style::Viewport {
                width,
                height: 600.0,
            };
            let styles = luma_style::style_document(&doc, std::slice::from_ref(sheet), viewport);
            let p = doc
                .descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.name == "p"))
                .unwrap();
            styles.get(p).unwrap().color
        };
        let red = luma_style::Color::rgb(255, 0, 0);
        assert_eq!(color(&with_media(sheet.clone(), "all"), 800.0), red);
        assert_eq!(color(&with_media(sheet.clone(), " "), 800.0), red);
        assert_ne!(color(&with_media(sheet.clone(), "print"), 800.0), red);
        let wide = with_media(sheet, "(min-width: 700px)");
        assert_eq!(color(&wide, 800.0), red);
        assert_ne!(color(&wide, 600.0), red);
    }

    #[test]
    fn unicode_range_subsets_pick_the_page_script() {
        let sheet = luma_css::parse_stylesheet(
            "@font-face { font-family: F; src: url(cyr.woff2) format('woff2'); \
               unicode-range: U+0400-045F, U+2116 }\
             @font-face { font-family: F; src: url(latin.woff2) format('woff2'); \
               unicode-range: U+0000-00FF, U+0131 }\
             @font-face { font-family: G; src: url(g.ttf), url(g.woff) }",
        );
        let base = Url::parse("https://example.test/").unwrap();
        let mut faces = Vec::new();
        for rule in &sheet.rules {
            if let Rule::FontFace(d) = rule {
                faces.extend(face_source(d, &base));
            }
        }
        assert_eq!(faces[0].ranges, [(0x400, 0x45f), (0x2116, 0x2116)]);
        assert_eq!(faces[2].candidates.len(), 2, "WOFF is usable now");
        let file = |f: &FaceSource| f.candidates[0].path().to_owned();
        let latin: Vec<String> =
            best_subsets(faces.iter().map(clone_face).collect(), "Hello, world")
                .iter()
                .map(file)
                .collect();
        assert_eq!(latin, ["/latin.woff2", "/g.ttf"]);
        let cyrillic: Vec<String> =
            best_subsets(faces.iter().map(clone_face).collect(), "Привет, мир")
                .iter()
                .map(file)
                .collect();
        assert_eq!(cyrillic, ["/cyr.woff2", "/g.ttf"]);
    }

    fn clone_face(f: &FaceSource) -> FaceSource {
        FaceSource {
            family: f.family.clone(),
            ranges: f.ranges.clone(),
            weight: f.weight,
            style: f.style,
            candidates: f.candidates.clone(),
        }
    }

    #[test]
    fn script_free_async_css_idioms_are_stylesheets() {
        let doc = luma_html::parse(
            "<link rel=preload as=style href=a.css onload=\"this.onload=null;this.rel='stylesheet'\">\
             <link rel=preload as=style href=b.css>\
             <link rel=preload as=font href=c.woff2 onload=\"this.rel='stylesheet'\">\
             <link rel=stylesheet href=d.css media=print onload=\"this.media='all'\">\
             <link rel=stylesheet href=e.css media=print>",
        );
        let links = stylesheet_links(&doc);
        let hrefs: Vec<&str> = links.iter().map(|(_, h)| *h).collect();
        assert_eq!(hrefs, ["a.css", "d.css", "e.css"]);
        let media: Vec<Option<&str>> = links
            .iter()
            .map(|&(id, _)| doc.element(id).and_then(link_media))
            .collect();
        assert_eq!(media, [None, None, Some("print")]);
    }

    #[test]
    fn urls_resolve_against_the_sheet() {
        let mut sheet = luma_css::parse_stylesheet(
            "@font-face { src: url(fonts/a.ttf) format('truetype'), url(\"../b.ttf\") }\
             @media screen { p { background: url(img/bg.png), image-set(url('x.png') 1x) } }\
             rect { clip-path: url(#clip); mask: url(data:image/png;base64,AA==) }",
        );
        let base = Url::parse("https://cdn.example/static/css/site.css").unwrap();
        absolutize_urls(&mut sheet.rules, &base);
        let text = format!("{sheet:?}");
        for expected in [
            "https://cdn.example/static/css/fonts/a.ttf",
            "https://cdn.example/static/b.ttf",
            "https://cdn.example/static/css/img/bg.png",
            "https://cdn.example/static/css/x.png",
            "\"#clip\"",
            "data:image/png;base64,AA==",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
    }

    #[test]
    fn missing_sheets_are_warnings() {
        let doc = luma_html::parse(r#"<link rel=stylesheet href="nope.css">"#);
        let base = Url::parse("file:///definitely/not/here/index.html").unwrap();
        let (sheets, warnings) = load_linked_stylesheets(&doc, &base);
        assert!(sheets.is_empty());
        assert_eq!(
            warnings,
            ["could not load stylesheet file:///definitely/not/here/nope.css: not found"]
        );
    }

    #[test]
    fn imports_inline_once_and_stop_at_cycles() {
        let dir = std::env::temp_dir().join(format!("luma-imports-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.css"), "@import 'b.css'; .a { color: red }").unwrap();
        std::fs::write(dir.join("b.css"), "@import 'a.css'; .b { color: blue }").unwrap();
        let base = Url::from_file_path(dir.join("page.html")).unwrap();
        let sheet = luma_css::parse_stylesheet("@import 'a.css'; p { x: 1 } @import 'b.css';");
        let mut warnings = Vec::new();
        let out = inline_imports(sheet, &base, 0, &mut Vec::new(), &mut warnings);
        let selectors: Vec<String> = out
            .rules
            .iter()
            .filter_map(|r| match r {
                Rule::Style(s) => Some(format!("{:?}", s.selectors[0])),
                _ => None,
            })
            .collect();
        // b, a (from a), then p; the late import is dropped; the cycle
        // back to a stops.
        assert_eq!(selectors.len(), 3, "{out:?}");
        assert!(
            selectors[0].contains("\"b\"") && selectors[1].contains("\"a\""),
            "{selectors:?}"
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
