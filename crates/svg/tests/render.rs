//! Pixel-level tests of parsing and rendering.

use luma_svg::{
    Color, IntrinsicSize, Svg, SvgError, from_element, from_element_in_box, is_svg, parse,
    style::Rules,
};
use tiny_skia::Pixmap;

fn svg(src: &str) -> Svg {
    parse(src.as_bytes()).unwrap_or_else(|e| panic!("{e}: {src}"))
}

fn draw(src: &str, w: u32, h: u32) -> Pixmap {
    svg(src).render_to_pixmap(w, h).unwrap()
}

/// Straight (demultiplied) RGBA at `(x, y)`.
fn px(p: &Pixmap, x: u32, y: u32) -> [u8; 4] {
    let c = p.pixel(x, y).unwrap().demultiply();
    [c.red(), c.green(), c.blue(), c.alpha()]
}

const CLEAR: [u8; 4] = [0, 0, 0, 0];
const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

fn close(a: [u8; 4], b: [u8; 4], tolerance: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tolerance)
}

#[test]
fn filled_rect_has_exact_colours_and_clean_edges() {
    let p = draw(
        "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 10 10'><rect x='2' y='2' width='6' height='6' fill='red'/></svg>",
        10,
        10,
    );
    assert_eq!(px(&p, 5, 5), RED);
    assert_eq!(px(&p, 2, 2), RED);
    assert_eq!(px(&p, 7, 7), RED);
    assert_eq!(px(&p, 1, 5), CLEAR);
    assert_eq!(px(&p, 8, 5), CLEAR);
}

#[test]
fn vectors_stay_sharp_when_scaled() {
    let src = "<svg viewBox='0 0 10 10'><rect x='2' y='2' width='6' height='6' fill='red'/></svg>";
    let big = draw(src, 100, 100);
    // Edges land on pixel boundaries at 10x: one pixel in, fully red; one
    // pixel out, fully clear. A scaled-up bitmap would blur across ~10px.
    assert_eq!(px(&big, 20, 50), RED);
    assert_eq!(px(&big, 19, 50), CLEAR);
    assert_eq!(px(&big, 79, 50), RED);
    assert_eq!(px(&big, 80, 50), CLEAR);
}

#[test]
fn preserve_aspect_ratio_letterboxes() {
    // A 2:1 viewBox in a square: meet leaves bands above and below.
    let p = draw(
        "<svg viewBox='0 0 20 10'><rect width='20' height='10' fill='blue'/></svg>",
        20,
        20,
    );
    assert_eq!(px(&p, 10, 2), CLEAR);
    assert_eq!(px(&p, 10, 10), BLUE);
    assert_eq!(px(&p, 10, 17), CLEAR);
    // xMinYMin puts the band at the bottom only.
    let p = draw(
        "<svg viewBox='0 0 20 10' preserveAspectRatio='xMinYMin meet'><rect width='20' height='10' fill='blue'/></svg>",
        20,
        20,
    );
    assert_eq!(px(&p, 10, 2), BLUE);
    assert_eq!(px(&p, 10, 15), CLEAR);
    // none stretches to fill.
    let p = draw(
        "<svg viewBox='0 0 20 10' preserveAspectRatio='none'><rect width='20' height='10' fill='blue'/></svg>",
        20,
        20,
    );
    assert_eq!(px(&p, 10, 1), BLUE);
    assert_eq!(px(&p, 10, 18), BLUE);
}

#[test]
fn strokes_and_dashes() {
    let p = draw(
        "<svg viewBox='0 0 20 20'><line x1='0' y1='5' x2='20' y2='5' stroke='red' stroke-width='2'/>\
         <line x1='0' y1='15' x2='20' y2='15' stroke='blue' stroke-width='2' stroke-dasharray='4'/></svg>",
        20,
        20,
    );
    assert_eq!(px(&p, 10, 4), RED);
    assert_eq!(px(&p, 10, 5), RED);
    assert_eq!(px(&p, 10, 7), CLEAR);
    // Dashes: on 0–4, off 4–8, on 8–12.
    assert_eq!(px(&p, 2, 15), BLUE);
    assert_eq!(px(&p, 6, 15), CLEAR);
    assert_eq!(px(&p, 10, 15), BLUE);
}

#[test]
fn linear_gradient_runs_left_to_right() {
    let p = draw(
        "<svg viewBox='0 0 100 10'><defs><linearGradient id='g'>\
         <stop offset='0' stop-color='red'/><stop offset='1' stop-color='blue'/>\
         </linearGradient></defs><rect width='100' height='10' fill='url(#g)'/></svg>",
        100,
        10,
    );
    assert!(close(px(&p, 0, 5), RED, 6), "{:?}", px(&p, 0, 5));
    assert!(close(px(&p, 99, 5), BLUE, 6), "{:?}", px(&p, 99, 5));
    let [r, _, b, a] = px(&p, 50, 5);
    assert!(r > 100 && b > 100 && a == 255, "{r} {b}");
}

#[test]
fn radial_gradient_centre_and_edge() {
    let p = draw(
        "<svg viewBox='0 0 100 100'><radialGradient id='g'>\
         <stop offset='0' stop-color='red'/><stop offset='1' stop-color='blue'/>\
         </radialGradient><rect width='100' height='100' fill='url(#g)'/></svg>",
        100,
        100,
    );
    assert!(close(px(&p, 50, 50), RED, 8), "{:?}", px(&p, 50, 50));
    assert!(close(px(&p, 1, 1), BLUE, 2), "padded beyond the radius");
}

#[test]
fn clip_paths_mask_their_target() {
    let p = draw(
        "<svg viewBox='0 0 20 20'><clipPath id='c'><circle cx='10' cy='10' r='5'/></clipPath>\
         <rect width='20' height='20' fill='red' clip-path='url(#c)'/></svg>",
        20,
        20,
    );
    assert_eq!(px(&p, 10, 10), RED);
    assert_eq!(px(&p, 1, 1), CLEAR);
    assert_eq!(px(&p, 10, 2), CLEAR);
}

#[test]
fn bbox_unit_clip_paths_follow_the_shape() {
    let p = draw(
        "<svg viewBox='0 0 20 20'><clipPath id='c' clipPathUnits='objectBoundingBox'>\
         <rect width='0.5' height='1'/></clipPath>\
         <rect x='10' width='10' height='20' fill='red' clip-path='url(#c)'/></svg>",
        20,
        20,
    );
    assert_eq!(px(&p, 12, 10), RED);
    assert_eq!(px(&p, 17, 10), CLEAR);
    assert_eq!(px(&p, 5, 10), CLEAR);
}

#[test]
fn group_opacity_composites_once() {
    let p = draw(
        "<svg viewBox='0 0 30 10'><g opacity='0.5'>\
         <rect width='20' height='10' fill='red'/><rect x='10' width='20' height='10' fill='red'/></g></svg>",
        30,
        10,
    );
    // The overlap is no more opaque than the rest.
    let alone = px(&p, 5, 5);
    let overlap = px(&p, 15, 5);
    assert_eq!(alone, overlap);
    assert!((126..=129).contains(&alone[3]), "{alone:?}");
}

#[test]
fn use_symbol_and_transforms_place_content() {
    let p = draw(
        "<svg viewBox='0 0 20 20'><defs><symbol id='s' viewBox='0 0 1 1'><rect width='1' height='1' fill='blue'/></symbol></defs>\
         <use href='#s' x='10' y='10' width='5' height='5'/>\
         <g transform='translate(2 2) scale(2)'><rect width='2' height='2' fill='red'/></g></svg>",
        20,
        20,
    );
    assert_eq!(px(&p, 12, 12), BLUE);
    assert_eq!(px(&p, 16, 16), CLEAR);
    assert_eq!(px(&p, 3, 3), RED);
    assert_eq!(px(&p, 5, 5), RED);
    assert_eq!(px(&p, 7, 7), CLEAR);
}

#[test]
fn current_color_follows_the_host_element() {
    let doc = luma_html::parse(
        "<p><svg viewBox='0 0 4 4'><rect width='4' height='4' fill='currentColor'/></svg>",
    );
    let svg_id = doc
        .descendants(doc.root())
        .find(|&n| doc.element(n).is_some_and(|e| e.name == "svg"))
        .unwrap();
    let svg = from_element(&doc, svg_id, &[], Color::rgb(0, 0, 255)).unwrap();
    let p = svg.render_to_pixmap(4, 4).unwrap();
    assert_eq!(px(&p, 2, 2), BLUE);
}

#[test]
fn inline_svgs_use_sprite_sheets_and_size_to_their_css_box() {
    // The symbol lives in a separate, hidden `<svg>`; the icon has no size
    // of its own beyond its CSS box, which the `<use>` fills (100%).
    let doc = luma_html::parse(
        "<svg style='display:none'><symbol id=icon viewBox='0 0 2 2'>\
         <rect width='1' height='2' fill='red'/></symbol></svg>\
         <p><svg id=host><use href='#icon'/></svg>",
    );
    let host = doc
        .descendants(doc.root())
        .find(|&n| doc.element(n).is_some_and(|e| e.attr("id") == Some("host")))
        .unwrap();
    let svg = from_element_in_box(
        &doc,
        host,
        &Rules::new(&[]),
        Color::BLACK,
        Some((20.0, 20.0)),
    )
    .unwrap();
    let mut p = Pixmap::new(20, 20).unwrap();
    let dest = tiny_skia::Rect::from_xywh(0.0, 0.0, 20.0, 20.0).unwrap();
    svg.render(&mut p.as_mut(), dest, 1.0);
    assert_eq!(px(&p, 5, 15), RED, "left half filled across the whole box");
    assert_eq!(px(&p, 15, 5), CLEAR);
}

#[test]
fn external_references_are_never_followed() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let src = format!(
        "<svg viewBox='0 0 10 10'><image href='file://{path}' width='10' height='10'/>\
         <image href='file:///etc/hosts' width='10' height='10'/>\
         <use href='other.svg#x'/><use href='file:///etc/hosts#x'/>\
         <rect width='10' height='10' fill='url(other.svg#g)'/></svg>"
    );
    let p = draw(&src, 10, 10);
    assert!(p.pixels().iter().all(|c| c.alpha() == 0));
}

#[test]
fn intrinsic_sizes() {
    let i = |s: &str| svg(s).intrinsic();
    assert_eq!(
        i("<svg width='20' height='10'/>"),
        IntrinsicSize {
            width: Some(20.0),
            height: Some(10.0),
            ratio: Some(2.0)
        }
    );
    assert_eq!(
        i("<svg viewBox='0 0 30 10'/>"),
        IntrinsicSize {
            width: None,
            height: None,
            ratio: Some(3.0)
        }
    );
    assert_eq!(
        i("<svg width='1in' viewBox='0 0 30 10'/>"),
        IntrinsicSize {
            width: Some(96.0),
            height: None,
            ratio: Some(3.0)
        }
    );
    assert_eq!(
        i("<svg width='50%'/>"),
        IntrinsicSize {
            width: None,
            height: None,
            ratio: None
        }
    );
}

#[test]
fn detection_and_errors() {
    assert!(is_svg(b"<svg xmlns='x'/>", Some("text/plain")));
    assert!(is_svg(
        b"\xEF\xBB\xBF<?xml version='1.0'?>\n<!-- c -->\n<!DOCTYPE svg>\n<svg>",
        None
    ));
    assert!(is_svg(b"anything", Some("image/svg+xml")));
    assert!(!is_svg(b"<svgx/>", None));
    assert!(!is_svg(b"<html>", None));
    assert!(!is_svg(b"\x89PNG\r\n", None));
    assert_eq!(parse(b"<html/>").unwrap_err(), SvgError::NotSvg);
    assert!(matches!(parse(b"<svg>").unwrap_err(), SvgError::Xml(_)));
}

#[test]
fn rendering_is_clipped_to_the_destination() {
    let s = svg(
        "<svg viewBox='0 0 10 10'><rect x='-50' y='-50' width='200' height='200' fill='red'/></svg>",
    );
    let mut target = Pixmap::new(30, 30).unwrap();
    s.render(
        &mut target.as_mut(),
        tiny_skia::Rect::from_xywh(10.0, 10.0, 10.0, 10.0).unwrap(),
        1.0,
    );
    assert_eq!(px(&target, 15, 15), RED);
    assert_eq!(px(&target, 5, 15), CLEAR);
    assert_eq!(px(&target, 25, 15), CLEAR);
    // Partly off-target destinations draw their visible part.
    let mut target = Pixmap::new(10, 10).unwrap();
    s.render(
        &mut target.as_mut(),
        tiny_skia::Rect::from_xywh(-5.0, -5.0, 10.0, 10.0).unwrap(),
        1.0,
    );
    assert_eq!(px(&target, 2, 2), RED);
    assert_eq!(px(&target, 7, 7), CLEAR);
}
