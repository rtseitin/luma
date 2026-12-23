//! Text shaping: characters to positioned glyphs.

use crate::context::{CACHE_LIMIT, FontContext, FontFeature, FontId, lock, sanitize_size, scale};

/// The glyphs for a run of text in one font at one size.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ShapedRun {
    /// Glyphs in visual (left-to-right drawing) order.
    pub glyphs: Vec<Glyph>,
    /// Total horizontal advance, in pixels: the sum of the glyph advances.
    pub advance: f32,
}

/// One positioned glyph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glyph {
    /// Glyph index in the font. 0 is `.notdef`, used for characters the
    /// font lacks.
    pub id: u16,
    /// Horizontal shift from the pen position when drawing, in pixels.
    pub x_offset: f32,
    /// Vertical shift from the baseline when drawing, in pixels; positive
    /// is up.
    pub y_offset: f32,
    /// How far the pen moves right after this glyph, in pixels.
    pub advance: f32,
    /// Byte index in the source text of the start of the cluster this
    /// glyph belongs to. Several glyphs can share a cluster (combining
    /// marks) and one glyph can cover several characters (ligatures).
    pub cluster: usize,
    /// The face to draw this glyph with, when it isn't the run's own: the
    /// run's font lacked the character and another face had it.
    pub fallback: Option<FontId>,
}

impl FontContext {
    /// Shape `text` with `font` at `size_px`.
    ///
    /// Kerning and standard ligatures are applied. Script and direction are
    /// guessed from the text; right-to-left text comes back in visual order
    /// with descending clusters. Results are cached.
    pub fn shape(&self, font: FontId, size_px: f32, text: &str) -> ShapedRun {
        self.shape_with_features(font, size_px, text, &[])
    }

    /// [`FontContext::shape`] with OpenType features turned on or off
    /// (`font-feature-settings`), over the whole run.
    pub fn shape_with_features(
        &self,
        font: FontId,
        size_px: f32,
        text: &str,
        features: &[FontFeature],
    ) -> ShapedRun {
        let size = sanitize_size(size_px);
        if text.is_empty() {
            return ShapedRun::default();
        }
        let key = (font, size.to_bits(), features.to_vec());
        if let Some(run) = lock(&self.shape_cache).get(&key).and_then(|m| m.get(text)) {
            return run.clone();
        }

        let mut run = self.with_face_at(font, size, |face| shape_with(face, size, text, features));
        if run.glyphs.iter().any(|g| g.id == 0) || text.contains(EMOJI_PRESENTATION) {
            self.apply_fallbacks(&mut run, size, text, features);
        }

        let mut cache = lock(&self.shape_cache);
        let runs = cache.entry(key).or_default();
        if runs.len() >= CACHE_LIMIT {
            runs.clear();
        }
        runs.insert(text.to_owned(), run.clone());
        run
    }
}

/// U+FE0F VARIATION SELECTOR-16: show the preceding character as emoji.
const EMOJI_PRESENTATION: char = '\u{FE0F}';

impl FontContext {
    /// Re-shape the clusters `run`'s font has no glyphs for with faces
    /// that have them, as browsers fall back per character.
    fn apply_fallbacks(
        &self,
        run: &mut ShapedRun,
        size: f32,
        text: &str,
        features: &[FontFeature],
    ) {
        let mut out: Vec<Glyph> = Vec::with_capacity(run.glyphs.len());
        let mut i = 0;
        while i < run.glyphs.len() {
            let g = run.glyphs[i];
            // The cluster's glyphs, and where its text ends.
            let mut j = i + 1;
            while j < run.glyphs.len() && run.glyphs[j].cluster == g.cluster {
                j += 1;
            }
            let end = run
                .glyphs
                .iter()
                .map(|o| o.cluster)
                .filter(|&c| c > g.cluster)
                .min()
                .unwrap_or(text.len());
            let cluster_text = text.get(g.cluster..end).unwrap_or("");
            let emoji = cluster_text.contains(EMOJI_PRESENTATION);
            let missing = emoji || run.glyphs[i..j].iter().any(|g| g.id == 0);
            // (Spaces too: a web font subset may lack even those.)
            let base = cluster_text
                .chars()
                .find(|c| !c.is_control())
                .filter(|_| missing);
            // An emoji variation selector asks for the color emoji glyph
            // even when the font has a plain one.
            let fallback = base.and_then(|c| {
                emoji.then(|| self.emoji_font_for(c)).flatten().or_else(|| {
                    run.glyphs[i..j]
                        .iter()
                        .any(|g| g.id == 0)
                        .then(|| self.fallback_for(c))
                        .flatten()
                })
            });
            match fallback {
                Some(fb) => {
                    let shaped = self.with_face_at(fb, size, |face| {
                        shape_with(face, size, cluster_text, features)
                    });
                    out.extend(shaped.glyphs.into_iter().map(|s| Glyph {
                        cluster: s.cluster + g.cluster,
                        fallback: Some(fb),
                        ..s
                    }));
                }
                None => out.extend_from_slice(&run.glyphs[i..j]),
            }
            i = j;
        }
        run.advance = out.iter().map(|g| g.advance).sum();
        run.glyphs = out;
    }
}

fn shape_with(
    face: ttf_parser::Face<'_>,
    size: f32,
    text: &str,
    features: &[FontFeature],
) -> ShapedRun {
    let s = scale(&face, size);
    let mut face = rustybuzz::Face::from_face(face);
    // Apple's fonts adjust their tracking to the size.
    face.set_points_per_em(Some(size));
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.guess_segment_properties();
    let features: Vec<rustybuzz::Feature> = features
        .iter()
        .map(|&(tag, value)| {
            rustybuzz::Feature::new(rustybuzz::ttf_parser::Tag::from_bytes(&tag), value, ..)
        })
        .collect();
    let output = rustybuzz::shape(&face, &features, buffer);

    let glyphs: Vec<Glyph> = output
        .glyph_infos()
        .iter()
        .zip(output.glyph_positions())
        .map(|(info, pos)| Glyph {
            id: u16::try_from(info.glyph_id).unwrap_or(0),
            x_offset: pos.x_offset as f32 * s,
            y_offset: pos.y_offset as f32 * s,
            advance: pos.x_advance as f32 * s,
            cluster: info.cluster as usize,
            fallback: None,
        })
        .collect();
    let advance = glyphs.iter().map(|g| g.advance).sum();
    ShapedRun { glyphs, advance }
}

#[cfg(test)]
mod tests {
    use crate::{FontContext, FontId, FontStyle};

    fn font(fonts: &FontContext, family: &str) -> FontId {
        fonts.select(&[family.to_owned()], 400, FontStyle::Normal)
    }

    #[test]
    fn missing_characters_fall_back_to_a_face_that_has_them() {
        let fonts = FontContext::new();
        let mono = font(&fonts, "monospace");
        let sans = font(&fonts, "DejaVu Sans");
        // Characters DejaVu Sans has and DejaVu Sans Mono lacks.
        let missing: Vec<char> = (0x2190u32..0x2c00)
            .filter_map(char::from_u32)
            .filter(|&c| fonts.with_face(mono, |f| f.glyph_index(c).is_none()))
            .filter(|&c| fonts.with_face(sans, |f| f.glyph_index(c).is_some()))
            .collect();
        let c = *missing.first().expect("a character only DejaVu Sans has");
        let text = format!("a{c}b");
        let run = fonts.shape(mono, 16.0, &text);
        assert_eq!(run.glyphs.len(), 3, "{run:?}");
        assert!(run.glyphs.iter().all(|g| g.id != 0), "{run:?}");
        assert_eq!(run.glyphs[0].fallback, None);
        assert_eq!(run.glyphs[1].fallback, Some(sans));
        assert_eq!(run.glyphs[1].cluster, 1);
        assert_eq!(run.glyphs[2].fallback, None);
        assert_eq!(run.glyphs[2].cluster, 1 + c.len_utf8());
        assert_eq!(
            run.advance,
            run.glyphs.iter().map(|g| g.advance).sum::<f32>()
        );
        // Nothing has a glyph for an unassigned character: it stays `.notdef`.
        let run = fonts.shape(mono, 16.0, "\u{E000}");
        assert_eq!(run.glyphs[0].id, 0);
    }

    #[test]
    fn hello() {
        let fonts = FontContext::new();
        let run = fonts.shape(font(&fonts, "sans-serif"), 16.0, "Hello");
        assert_eq!(run.glyphs.len(), 5);
        assert!(run.advance > 0.0);
        let clusters: Vec<usize> = run.glyphs.iter().map(|g| g.cluster).collect();
        assert_eq!(clusters, [0, 1, 2, 3, 4]);
        assert!(run.glyphs.iter().all(|g| g.id != 0 && g.advance > 0.0));
        // Both `l`s are the same glyph.
        assert_eq!(run.glyphs[2].id, run.glyphs[3].id);
    }

    #[test]
    fn ligatures_may_merge_glyphs() {
        let fonts = FontContext::new();
        let run = fonts.shape(font(&fonts, "sans-serif"), 16.0, "ff");
        assert!((1..=2).contains(&run.glyphs.len()), "{run:?}");
        assert!(run.advance > 0.0);
    }

    #[test]
    fn advance_scales_with_size() {
        let fonts = FontContext::new();
        let f = font(&fonts, "sans-serif");
        let a = fonts.shape(f, 10.0, "Hello world").advance;
        let b = fonts.shape(f, 30.0, "Hello world").advance;
        assert!((b - 3.0 * a).abs() < 1e-3, "{a} {b}");
    }

    #[test]
    fn monospace_ascii_advances_are_equal() {
        let fonts = FontContext::new();
        let f = font(&fonts, "monospace");
        let expected = fonts.shape(f, 16.0, "M").advance;
        assert!(expected > 0.0);
        for c in ' '..='~' {
            let run = fonts.shape(f, 16.0, &c.to_string());
            assert_eq!(run.glyphs.len(), 1, "{c:?}");
            assert_eq!(run.advance, expected, "{c:?}");
        }
        let line = fonts.shape(f, 16.0, "iiii WWWW");
        assert!((line.advance - 9.0 * expected).abs() < 1e-3);
    }

    #[test]
    fn clusters_are_byte_indices() {
        let fonts = FontContext::new();
        let run = fonts.shape(font(&fonts, "sans-serif"), 16.0, "aé b");
        let clusters: Vec<usize> = run.glyphs.iter().map(|g| g.cluster).collect();
        assert_eq!(clusters, [0, 1, 3, 4]);
    }

    #[test]
    fn right_to_left_is_visual_order() {
        let fonts = FontContext::new();
        let run = fonts.shape(font(&fonts, "sans-serif"), 16.0, "שלום");
        assert_eq!(run.glyphs.len(), 4);
        assert!(
            run.glyphs.windows(2).all(|w| w[0].cluster > w[1].cluster),
            "{run:?}"
        );
    }

    #[test]
    fn missing_characters_become_notdef() {
        let fonts = FontContext::new();
        let run = fonts.shape(font(&fonts, "sans-serif"), 16.0, "漢");
        assert_eq!(run.glyphs.len(), 1);
        assert_eq!(run.glyphs[0].id, 0);
        assert!(run.advance > 0.0);
    }

    #[test]
    fn empty_and_degenerate_input() {
        let fonts = FontContext::new();
        let f = font(&fonts, "sans-serif");
        assert_eq!(fonts.shape(f, 16.0, ""), Default::default());
        for size in [0.0, -5.0, f32::NAN, f32::INFINITY] {
            let run = fonts.shape(f, size, "abc");
            assert_eq!(run.advance, 0.0);
            assert!(run.glyphs.iter().all(|g| g.advance == 0.0));
        }
        let run = fonts.shape(f, 1e30, "abc");
        assert!(run.advance.is_finite() && run.advance > 0.0);
        let run = fonts.shape(f, 16.0, "\0\u{7}\t\n\r\u{200B}\u{FEFF}\u{10FFFF}");
        assert!(run.advance.is_finite());
    }

    #[test]
    fn repeated_shaping_is_cached_and_identical() {
        let fonts = FontContext::new();
        let f = font(&fonts, "sans-serif");
        let a = fonts.shape(f, 16.0, "cached");
        let b = fonts.shape(f, 16.0, "cached");
        assert_eq!(a, b);
    }
}
