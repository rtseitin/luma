//! Responsive image source selection: `srcset`, `sizes`, and `<picture>`
//! ([HTML §4.8.4.3][select]).
//!
//! [select]: https://html.spec.whatwg.org/multipage/images.html#selecting-an-image-source
//!
//! The candidate whose pixel density is the smallest one at least the
//! device's is chosen (or the densest if none is). `w` descriptors become
//! densities through the `sizes` length. `<source>`s in a `<picture>` are
//! tried in order: the first whose `media` matches and whose `type` Luma
//! can decode supplies the candidates.

use luma_dom::{Document, NodeId};

/// The environment images are chosen for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageEnv {
    /// The viewport width in CSS pixels.
    pub viewport_width: f32,
    /// Device pixels per CSS pixel.
    pub scale: f32,
}

impl Default for ImageEnv {
    fn default() -> Self {
        Self {
            viewport_width: 1024.0,
            scale: 1.0,
        }
    }
}

/// A `srcset` candidate's descriptor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Descriptor {
    /// `2x`
    Density(f32),
    /// `640w`
    Width(f32),
}

/// One image candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// The URL as written.
    pub url: String,
    /// Its descriptor (`1x` if none).
    pub descriptor: Descriptor,
}

/// Parse a `srcset` attribute (HTML §4.8.4.3.10). Candidates with invalid
/// descriptors are dropped.
pub fn parse_srcset(input: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut rest = input;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if rest.is_empty() {
            return out;
        }
        let end = rest
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let mut url = &rest[..end];
        rest = &rest[end..];
        let mut descriptors = Vec::new();
        if url.ends_with(',') {
            url = url.trim_end_matches(',');
        } else {
            // Descriptors run to the next comma outside parentheses.
            let mut depth = 0;
            let mut stop = rest.len();
            for (i, c) in rest.char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => depth = (depth - 1).max(0),
                    ',' if depth == 0 => {
                        stop = i;
                        break;
                    }
                    _ => {}
                }
            }
            descriptors.extend(rest[..stop].split_ascii_whitespace());
            rest = &rest[stop..];
        }
        if url.is_empty() {
            continue;
        }
        let descriptor = match descriptors.as_slice() {
            [] => Some(Descriptor::Density(1.0)),
            [d] => parse_descriptor(d),
            // `w` with an `h` is allowed; `h` is ignored.
            [a, b] if b.ends_with('h') => {
                parse_descriptor(a).filter(|d| matches!(d, Descriptor::Width(_)))
            }
            _ => None,
        };
        if let Some(descriptor) = descriptor {
            out.push(Candidate {
                url: url.to_owned(),
                descriptor,
            });
        }
    }
}

fn parse_descriptor(d: &str) -> Option<Descriptor> {
    let (num, kind) = d.split_at(d.len().checked_sub(1)?);
    let v: f32 = num
        .parse()
        .ok()
        .filter(|v: &f32| v.is_finite() && *v > 0.0)?;
    match kind {
        "x" => Some(Descriptor::Density(v)),
        "w" if num.bytes().all(|b| b.is_ascii_digit()) => Some(Descriptor::Width(v)),
        _ => None,
    }
}

/// Evaluate a `sizes` attribute: the first `(media) length` whose media
/// matches, else the final length, else `100vw`.
pub fn source_size(sizes: Option<&str>, env: ImageEnv) -> f32 {
    let viewport = luma_style::Viewport {
        width: env.viewport_width,
        height: 768.0,
    };
    let length = |s: &str| -> Option<f32> {
        let s = s.trim();
        let (num, unit) = s.split_at(s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len()));
        let v: f32 = num.trim().parse().ok()?;
        let px = match unit.to_ascii_lowercase().as_str() {
            "px" | "" if v == 0.0 || !unit.is_empty() => v,
            "vw" => v * env.viewport_width / 100.0,
            "em" | "rem" => v * 16.0,
            _ => return None,
        };
        (px.is_finite() && px >= 0.0).then_some(px)
    };
    for part in sizes.unwrap_or("").split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        // The length is the last token; anything before it is a media
        // condition.
        let (cond, len) = match part.rfind(|c: char| c.is_ascii_whitespace() || c == ')') {
            Some(i) if part[..=i].trim_end().ends_with(')') => (part[..=i].trim(), &part[i + 1..]),
            _ => ("", part),
        };
        let Some(px) = length(len) else {
            continue;
        };
        let matches = cond.is_empty()
            || luma_css::parse_media_query_list(cond)
                .iter()
                .any(|q| luma_style::media_matches(q, viewport));
        if matches {
            return px;
        }
    }
    env.viewport_width
}

/// Pick a candidate: the smallest density at least `scale`, else the
/// densest. Returns its URL and density.
pub fn choose(
    candidates: &[Candidate],
    sizes: Option<&str>,
    env: ImageEnv,
) -> Option<(String, f32)> {
    let size = source_size(sizes, env).max(1.0);
    let with_density: Vec<(&Candidate, f32)> = candidates
        .iter()
        .map(|c| {
            let d = match c.descriptor {
                Descriptor::Density(d) => d,
                Descriptor::Width(w) => w / size,
            };
            (c, d)
        })
        .collect();
    let best = with_density
        .iter()
        .filter(|(_, d)| *d >= env.scale)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .or_else(|| with_density.iter().max_by(|a, b| a.1.total_cmp(&b.1)))?;
    Some((best.0.url.clone(), best.1))
}

/// Image types Luma decodes.
fn supported_type(t: &str) -> bool {
    matches!(
        t.trim().to_ascii_lowercase().as_str(),
        "image/png"
            | "image/jpeg"
            | "image/jpg"
            | "image/gif"
            | "image/webp"
            | "image/avif"
            | "image/bmp"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
            | "image/svg+xml"
    )
}

/// The source of `<img>` element `img`: its `<picture>`'s first usable
/// `<source>`, else its own `srcset` (with `src` as a `1x` candidate),
/// else `src`. Returns the URL as written and its pixel density.
pub fn select_source(doc: &Document, img: NodeId, env: ImageEnv) -> Option<(String, f32)> {
    let el = doc.element(img)?;
    let viewport = luma_style::Viewport {
        width: env.viewport_width,
        height: 768.0,
    };
    if let Some(parent) = doc.get(img).parent()
        && doc.element(parent).is_some_and(|p| p.name == "picture")
    {
        for sibling in doc.children(parent) {
            if sibling == img {
                break;
            }
            let Some(source) = doc.element(sibling).filter(|e| e.name == "source") else {
                continue;
            };
            let media_ok = source.attr("media").is_none_or(|m| {
                luma_css::parse_media_query_list(m)
                    .iter()
                    .any(|q| luma_style::media_matches(q, viewport))
            });
            let type_ok = source.attr("type").is_none_or(supported_type);
            if !(media_ok && type_ok) {
                continue;
            }
            let candidates = parse_srcset(source.attr("srcset").unwrap_or(""));
            if let Some(chosen) = choose(&candidates, source.attr("sizes"), env) {
                return Some(chosen);
            }
        }
    }
    let src = el.attr("src").map(str::trim).filter(|s| !s.is_empty());
    let mut candidates = parse_srcset(el.attr("srcset").unwrap_or(""));
    let has_1x = candidates
        .iter()
        .any(|c| matches!(c.descriptor, Descriptor::Density(d) if d == 1.0));
    let has_w = candidates
        .iter()
        .any(|c| matches!(c.descriptor, Descriptor::Width(_)));
    if let Some(src) = src
        && !has_1x
        && !has_w
    {
        candidates.push(Candidate {
            url: src.to_owned(),
            descriptor: Descriptor::Density(1.0),
        });
    }
    choose(&candidates, el.attr("sizes"), env).or_else(|| src.map(|s| (s.to_owned(), 1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(url: &str, descriptor: Descriptor) -> Candidate {
        Candidate {
            url: url.into(),
            descriptor,
        }
    }

    #[test]
    fn parses_srcset() {
        assert_eq!(
            parse_srcset(" a.png 1x, b.png 2x,c.png 640w , d.png"),
            [
                d("a.png", Descriptor::Density(1.0)),
                d("b.png", Descriptor::Density(2.0)),
                d("c.png", Descriptor::Width(640.0)),
                d("d.png", Descriptor::Density(1.0)),
            ]
        );
        assert_eq!(
            parse_srcset("data:image/png;base64,AAA, x.png 3x"),
            [
                d("data:image/png;base64,AAA", Descriptor::Density(1.0)),
                d("x.png", Descriptor::Density(3.0)),
            ]
        );
        assert_eq!(
            parse_srcset("a.png 0x, b.png -2x, c.png 1.5w, e.png 2q"),
            []
        );
        assert_eq!(
            parse_srcset("a.png 100w 50h"),
            [d("a.png", Descriptor::Width(100.0))]
        );
    }

    #[test]
    fn sizes_and_choice() {
        let env = ImageEnv {
            viewport_width: 800.0,
            scale: 1.0,
        };
        assert_eq!(
            source_size(Some("(max-width: 600px) 100vw, 400px"), env),
            400.0
        );
        assert_eq!(
            source_size(Some("(min-width: 600px) 50vw, 100vw"), env),
            400.0
        );
        assert_eq!(source_size(None, env), 800.0);
        let c = [
            d("s.png", Descriptor::Width(400.0)),
            d("m.png", Descriptor::Width(800.0)),
            d("l.png", Descriptor::Width(1600.0)),
        ];
        assert_eq!(choose(&c, Some("400px"), env), Some(("s.png".into(), 1.0)));
        let hidpi = ImageEnv { scale: 2.0, ..env };
        assert_eq!(
            choose(&c, Some("400px"), hidpi),
            Some(("m.png".into(), 2.0))
        );
        assert_eq!(
            choose(&c, Some("1000px"), hidpi),
            Some(("l.png".into(), 1.6)),
            "densest"
        );
    }

    #[test]
    fn picture_sources() {
        let doc = luma_html::parse(
            "<picture><source media='(min-width: 2000px)' srcset='huge.png'>\
             <source type='image/jxl' srcset='x.jxl'>\
             <source srcset='mid.png 1x, mid2.png 2x'><img id=i src='fallback.png'></picture>\
             <img id=j src='a.png' srcset='a2.png 2x'>",
        );
        let find = |id: &str| {
            doc.descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
                .unwrap()
        };
        let env = ImageEnv::default();
        assert_eq!(
            select_source(&doc, find("i"), env),
            Some(("mid.png".into(), 1.0))
        );
        let hidpi = ImageEnv { scale: 2.0, ..env };
        assert_eq!(
            select_source(&doc, find("j"), hidpi),
            Some(("a2.png".into(), 2.0))
        );
        assert_eq!(
            select_source(&doc, find("j"), env),
            Some(("a.png".into(), 1.0))
        );
    }
}
