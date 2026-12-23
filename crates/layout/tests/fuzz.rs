//! Random HTML + CSS soup must not panic, and every box must have a
//! finite, non-negative rectangle.

use luma_style::Viewport;
use luma_text::FontContext;

/// A tiny LCG so the crate does not depend on `rand`.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        self.0
    }

    fn usize(&mut self, n: usize) -> usize {
        (self.next() as usize) % n.max(1)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.usize(items.len())]
    }

    fn chance(&mut self, n: u32) -> bool {
        self.next().is_multiple_of(u64::from(n.max(1)))
    }
}

const TAGS: &[&str] = &[
    "div",
    "p",
    "span",
    "b",
    "i",
    "em",
    "strong",
    "a",
    "code",
    "pre",
    "ul",
    "ol",
    "li",
    "h1",
    "h2",
    "br",
    "blockquote",
    "table",
    "tr",
    "td",
    "th",
    "tbody",
    "thead",
    "tfoot",
    "caption",
    "col",
    "colgroup",
];

const ATTRS: &[&str] = &[
    "colspan=1000",
    "colspan=3",
    "rowspan=0",
    "rowspan=65534",
    "rowspan=2",
    "span=1000",
    "cellspacing=999999",
    "cellpadding=5",
    "border=7",
    "width=0",
    "width=50%",
    "width=1e9",
    "height=99999",
    "bgcolor=red",
    "valign=bottom",
    "align=center",
    "nowrap",
];

const PROPS: &[&str] = &[
    "display:block",
    "display:inline",
    "display:inline-block",
    "display:none",
    "display:list-item",
    "display:flex",
    "width:50%",
    "width:20px",
    "width:auto",
    "width:200%",
    "height:10px",
    "height:50%",
    "min-width:30px",
    "max-width:80px",
    "min-height:5px",
    "max-height:40px",
    "margin:0",
    "margin:10px",
    "margin:0 auto",
    "margin:-8px 4px",
    "padding:4px",
    "padding:10%",
    "border:2px solid red",
    "border:1px dashed",
    "font-size:12px",
    "font-size:2em",
    "font-family:monospace",
    "font-weight:700",
    "font-style:italic",
    "line-height:1.2",
    "line-height:0",
    "text-align:center",
    "text-align:right",
    "text-align:justify",
    "white-space:pre",
    "white-space:nowrap",
    "white-space:pre-line",
    "white-space:pre-wrap",
    "display:inline-flex",
    "display:flex; flex-wrap:wrap",
    "flex:1",
    "flex:none",
    "flex:1e30 1e30 0",
    "flex:0 1e38 1e9px",
    "flex-basis:50%",
    "flex-basis:content",
    "flex-direction:column",
    "flex-direction:row-reverse",
    "flex-direction:column-reverse",
    "flex-wrap:wrap-reverse",
    "order:-3",
    "order:2147483647",
    "justify-content:space-between",
    "justify-content:right",
    "align-items:baseline",
    "align-items:center",
    "align-self:flex-end",
    "align-content:space-evenly",
    "gap:10px 1e9px",
    "min-width:1e9px",
    "min-height:100vh",
    "margin:auto",
    "width:calc(100% - 1e30px)",
    "padding:calc(1px / 0)",
    "height:min(50%, 10px)",
    "max-width:max(10%, 1e9px)",
    "margin:calc(-1px / 0) calc(0px / 0)",
    "flex-grow:calc(1 / 0)",
    "border:calc(1px * 1e38 * 1e38) solid",
    "width:calc(50% + min(10%, 20px) * -1)",
    "font-size:calc(1em * 1e30)",
    "line-height:calc(1em / 0)",
    "gap:calc(10% - 5px)",
    "flex-basis:calc(-50% - 1px)",
    "box-sizing:border-box",
    "box-sizing:border-box; padding:30% 1e9px",
    "font:italic bold 12px/2 monospace",
    "--x:calc(1px / 0); width:var(--x)",
    "position:absolute",
    "position:relative; top:10px; left:-5px",
    "position:fixed; inset:0",
    "position:absolute; right:0; bottom:0",
    "position:sticky; top:0",
    "position:absolute; z-index:2147483647",
    "position:relative; z-index:-2147483647",
    "position:absolute; inset:0; margin:auto; width:50%",
    "position:relative; top:50%; bottom:1e9px",
    "position:absolute; left:-1e9px; top:1e30px",
    "position:absolute; left:10px; right:1e9px; min-width:20px",
    "position:fixed; bottom:-10%; height:200%",
    "overflow:hidden",
    "overflow:clip visible",
    "overflow:scroll; display:flex",
    "opacity:0.3",
    "opacity:0",
    "visibility:hidden",
    "clip-path:circle(50%)",
    "clip-path:polygon(0 0, 1e9px 0, 50% 100%)",
    "text-overflow:ellipsis; overflow:hidden; white-space:nowrap; width:13px",
    "position:absolute; clip:rect(0, 0, 0, 0)",
    "display:grid",
    "display:inline-grid; grid-template-columns:auto 1fr",
    "display:grid; grid-template-columns:repeat(10000, 1px)",
    "display:grid; grid-template-columns:repeat(auto-fill, minmax(20px, 1fr)); gap:3px",
    "display:grid; grid-template-columns:1e30fr 1e-30fr min-content",
    "grid-row:999999 / span 99999",
    "grid-column:-5 / span 3",
    "grid-area:a",
    "display:grid; grid-template-areas:'a a' 'b c'; grid-template-rows:1e9px",
    "display:grid; grid-template-areas:''",
    "display:grid; grid-auto-flow:column dense; grid-auto-rows:minmax(0, 1fr)",
    "justify-self:end; align-self:center",
    "display:grid; justify-content:space-evenly; align-content:space-around; height:50%",
    "vertical-align:top",
    "vertical-align:bottom; display:inline-block; height:1e9px",
    "vertical-align:-1e30px",
    "vertical-align:middle; font-size:0",
    "letter-spacing:-1e9px",
    "word-spacing:1e30px",
    "word-break:break-all",
    "overflow-wrap:anywhere; width:0",
    "text-transform:capitalize",
    "list-style:upper-roman",
    "float:left",
    "float:right; width:60%",
    "float:left; width:1e9px; height:1e9px",
    "float:right; margin:-1e9px",
    "float:left; clear:both; height:calc(1px / 0)",
    "clear:left",
    "clear:both; margin-top:-20px",
    "display:flow-root",
    "float:inline-start; display:inline-flex",
    "display:table",
    "display:inline-table",
    "display:table-row",
    "display:table-cell",
    "display:table-row-group",
    "display:table-caption",
    "display:table-column",
    "border-collapse:collapse; border:3px double",
    "border-collapse:collapse; border:hidden",
    "border-spacing:1e9px 1e30px",
    "border-spacing:calc(1px / 0)",
    "table-layout:fixed; width:50%",
    "table-layout:fixed; width:1e9px",
    "caption-side:bottom",
    "vertical-align:middle; height:1e9px",
    "transform:rotate(45deg)",
    "transform:scale(0)",
    "transform:scale(1e30) translate(1e9px, -50%)",
    "transform:matrix(1e38, 1e38, 1e38, 1e38, 1e38, 1e38)",
    "transform:rotate3d(1, 1, 0, 89deg) skew(89.9deg)",
    "transform:translate(calc(1px / 0))",
    "transform-origin:-1e9px 200%",
    "translate:50% 1e9px; rotate:x 90deg; scale:-1",
    "position:fixed; transform:none; rotate:1turn",
    "animation:k 1s infinite alternate",
    "animation:k 0s both; animation-delay:-1e30s",
    "animation:k 1e-30s steps(3, jump-none) 1e30 reverse backwards",
    "animation:k 2s linear(0, 2 50%, -1) paused",
    "transition:all 1s; display:grid",
    "container-type:inline-size",
    "container:c / size; height:1e9px",
    "container-type:size; width:calc(100% - 1e30px)",
    "width:50cqw; height:1e9cqh; font-size:10cqmin",
    "display:grid; grid-template-columns:subgrid; grid-column:span 3",
    "display:grid; grid-template-rows:subgrid [a] [b]; grid-row:1 / -1; padding:1e9px",
    "display:grid; grid-template:subgrid / subgrid; grid-area:2 / 2 / span 999 / span 999",
];

const WORDS: &[&str] = &[
    "a",
    "aa",
    "word",
    "longerword",
    "x y z",
    "  spaces  ",
    "one\ntwo",
    "\t\ttab",
    "aaaaaaaaaaaaaaaaaaaa",
    "\u{200B}\u{FEFF}",
];

fn soup(rng: &mut Rng) -> String {
    let mut out = String::from(
        "<style>@keyframes k { from { width: 1e9px; transform: rotate(1turn) } \
         37% { display: none; margin: calc(1px / 0); font-size: 1e30px } \
         to { width: auto; opacity: 2; color: var(--x, red); grid-template-columns: 1fr 1fr } }\
         @container (width > 100px) { div { display: flex; width: 50cqw } }\
         @container c (height < 1e9px) or (orientation: portrait) { p { display: none } span { container-type: size } }",
    );
    for _ in 0..rng.usize(4) {
        let _ = std::fmt::write(
            &mut out,
            format_args!("{} {{ {}; }}\n", rng.pick(TAGS), rng.pick(PROPS)),
        );
    }
    for _ in 0..rng.usize(3) {
        let _ = std::fmt::write(
            &mut out,
            format_args!(
                "{}::{} {{ content: {}; {}; counter-increment: c }}\n",
                rng.pick(TAGS),
                rng.pick(&["before", "after"]),
                rng.pick(&[
                    "''",
                    "'x y'",
                    "counter(c) '.'",
                    "counters(c, '-')",
                    "attr(id)",
                    "open-quote",
                    "none",
                    "normal"
                ]),
                rng.pick(PROPS)
            ),
        );
    }
    out.push_str("</style>");
    let depth = rng.usize(8);
    for _ in 0..depth {
        let tag = *rng.pick(TAGS);
        if tag == "br" {
            out.push_str("<br>");
            continue;
        }
        let style = if rng.chance(2) {
            format!(" style='{}'", rng.pick(PROPS))
        } else {
            String::new()
        };
        let attr = if rng.chance(3) {
            format!(" {}", rng.pick(ATTRS))
        } else {
            String::new()
        };
        let _ = std::fmt::write(&mut out, format_args!("<{tag}{style}{attr}>"));
        if rng.chance(2) {
            out.push_str(rng.pick(WORDS));
        }
    }
    if rng.chance(3) {
        out.push_str(rng.pick(WORDS));
    }
    out
}

#[test]
fn random_soup_does_not_panic() {
    let fonts = FontContext::new();
    let viewport = Viewport {
        width: 320.0,
        height: 240.0,
    };
    for seed in 0..400u64 {
        let html = soup(&mut Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1));
        let doc = luma_html::parse(&html);
        let (_, tree) = luma_layout::style_and_layout(
            &doc,
            &[],
            &luma_style::MediaEnvironment::new(viewport),
            &mut luma_style::Timeline::new(),
            &fonts,
            &luma_layout::ImageMap::new(),
        );
        for (_, b) in tree.iter() {
            let r = b.content;
            assert!(
                r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite(),
                "seed {seed}: {r:?}\n{html}"
            );
            assert!(
                r.width >= 0.0 && r.height >= 0.0,
                "seed {seed}: {r:?}\n{html}"
            );
        }
        assert!(
            tree.document_height().is_finite(),
            "seed {seed}: height\n{html}"
        );
    }
}
