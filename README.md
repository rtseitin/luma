# The Luma Browser Engine

Luma is an experimental browser engine written in Rust. It aims to explore how web pages are parsed, styled, laid out, and rendered by building each major stage of the rendering pipeline from scratch.

The project starts with a small subset of HTML and CSS, with the goal of gradually expanding into a more complete rendering engine over time. Rather than trying to become a production browser, Luma focuses on clarity, performance-minded design, and understanding the systems that turn source documents into pixels.

Luma is mainly a learning project for Rust, systems programming, and browser internals. It is still in the early stages and is not intended for real-world browsing.

## Features

-   HTML tokenization
-   DOM tree construction
-   CSS parsing
-   Basic selector matching
-   Style computation
-   Block layout
-   Flexbox layout
-   Box model calculations
-   Software-based painting
-   Local document loading
-   JavaScript (V8, or a pluggable engine of Luma's own)

## Roadmap

> In no particular order

-   [x] HTML parser
-   [x] DOM representation
-   [x] CSS parser
-   [x] Selector matching
-   [x] Style tree
-   [x] Block layout
-   [x] Box model support
-   [x] Text rendering
-   [x] Painting pipeline
-   [x] Window output
-   [x] Local file loading
-   [x] Basic networking
-   [x] Images (PNG, JPEG, GIF, WebP, AVIF, BMP, ICO)
-   [x] SVG rendering
-   [x] Browser UI
-   [x] Flexbox layout
-   [x] Custom properties and `var()`
-   [x] Math functions, `box-sizing`, and the `font` shorthand
-   [x] `@supports`, `@layer`, and more media features
-   [x] Positioned layout
-   [x] Visibility, opacity, overflow, and clipping
-   [x] Generated content (`::before`, `::after`)
-   [x] CSS Grid
-   [x] Visual polish: radii, shadows, gradients, background images, outlines, `vertical-align`
-   [x] `data:` URLs, `srcset`/`<picture>`, `@import`, `<base href>`
-   [x] Web fonts (`@font-face` TTF/OTF/WOFF/WOFF2, `unicode-range` subsets) and per-character font fallback, including color emoji
-   [x] HTML foster parenting; `:hover`, `:active`, `:focus` in the window
-   [x] Floats and `clear`
-   [x] Tables (automatic and fixed layout, both border models)
-   [x] 2D transforms
-   [x] CSS animations and transitions (paint-only changes repaint just the dirty areas), smooth scrolling
-   [x] Container queries
-   [x] Subgrid (with inherited line names, nested subgrids, and their own gaps)
-   [x] `:has()`, `fit-content`/`min-content`/`max-content` widths
-   [x] `background-clip: text`, `backdrop-filter: blur()`, `font-feature-settings`, `clip-path: inset(… round …)`
-   [x] Forms, cookies, and login flows
-   [x] SVG text, patterns, markers, masks, filters, images, and SMIL at time 0
-   [x] JavaScript: page scripts, DOM bindings, events, and timers, on V8 [^1]
-   [ ] Luma's own JavaScript engine (the build option exists; the engine doesn't yet)
-   [x] `filter`, `<dialog>` and popovers, `::part()`, CSS nesting, `text-wrap: balance`, `text-indent`
-   [x] Rendering snapshots
-   [ ] Right-to-left text, line breaking inside Chinese and Japanese text
-   [x] Benchmarks

[^1]: See [JavaScript](#javascript) for what is and isn't supported.

## JavaScript

Pages run their scripts: classic scripts, ES modules (static and dynamic `import`, `import.meta.url`, import maps) and `onclick`-style attributes, including scripts that other scripts insert. Try `cargo run -- crates/luma/examples/script.html`.

What scripts get:

-   **The DOM**: `document`, elements, `querySelector`, `innerHTML`, `classList`, `style`, `dataset`, templates, fragments, `MutationObserver`, tree walkers, custom elements, and shadow roots (with `<slot>`s, `:host`, `::slotted()` and constructed stylesheets).
-   **Events**: capture and bubbling; `click` (with `pointerdown`/`mousedown`/`mouseup`), `keydown`/`keyup`, `input`, `change`, `submit`, `scroll`, `resize`, `DOMContentLoaded`, `load`, and `error`.
-   **Layout**: `getComputedStyle`, `getBoundingClientRect`, `offsetWidth` and friends, `elementFromPoint`, `matchMedia`, scrolling (the window's, and elements' `scrollLeft`/`scrollTop`), `IntersectionObserver`, `ResizeObserver`. Asking lays the page out as the script has left it.
-   **The network**: `fetch`, `XMLHttpRequest`, `AbortController`, under the same-origin policy with CORS (including preflights). Cookies go only where the policy allows, and `HttpOnly` cookies stay hidden from `document.cookie`.
-   **The rest**: timers, `requestAnimationFrame`, promises, `URL`, `history.pushState`, `localStorage`/`sessionStorage` (kept for the session, not on disk), `MessageChannel`, `TextEncoder`, `crypto.getRandomValues`, `structuredClone`, `console`.

Elements with `overflow: auto` or `scroll` scroll in the window: the wheel or trackpad scrolls the scrollable element under the pointer, or the page when that element can go no further that way. They follow CSS Scroll Snap (`scroll-snap-type`, `scroll-snap-align`, `scroll-padding`), coming to rest at a snap position after a script scrolls them and once the user stops scrolling. Scrolling by script fires `scroll` on the next frame, as in browsers. SMIL animations a script starts with `beginElement()` end on their final value; the frames in between are not drawn.

For renders and dumps, scripts run before the page is styled; `--time SECONDS` runs the timers due by then on a virtual clock, and requests the scripts make are waited for. Console output and uncaught errors go to stderr (in the window, only with `--verbose`). `--no-script` turns scripts off. In the window, stylesheets and images that scripts add are fetched in the background.

### Performance

Layout is not incremental: a change to the document restyles and lays out the whole page. Three things keep that from happening more than it must:

-   A script that only changes elements' inline `transform`, `opacity` and other paint-only properties (what scroll-driven animations do every frame) has just those elements restyled and repainted.
-   Changes to elements that aren't in the document, and writes of values that are already there, cost nothing.
-   A script that alternates changes and geometry reads gets at most 100 ms of forced layouts per task; after that, reads in the same task see the last layout.

Requests run in parallel, at most 64 at a time per page (more wait their turn), and the modules a page imports are fetched ahead, level by level.

Known gaps:

-   Scripts run after the whole document is parsed, so there is no `document.write`.
-   Shadow DOM is emulated in the one document tree. Shadow styles are scoped to their host's shadow tree, but page styles still reach into shadow trees, and `:host-context()` matches nothing.
-   Layout queries ignore transforms, and `elementFromPoint` ignores paint order (`z-index`).
-   No `<iframe>` content: `contentWindow` and `contentDocument` are `null`.
-   Request and response bodies are text; binary uploads are not sent faithfully.
-   No `<canvas>` contexts, media playback, workers, WebSockets, service workers, or IndexedDB. Collections such as `children` are snapshots, not live.
-   `window.onerror` hears errors from callbacks, not from a script's top level.

### Choosing the engine

The JavaScript engine is a build option, a Cargo feature of the `luma` crate:

| Build                                                    | Engine                                        |
| -------------------------------------------------------- | --------------------------------------------- |
| `cargo build` (default, feature `js-v8`)                 | [V8](https://v8.dev)                          |
| `cargo build --no-default-features --features js-luma`   | Luma's own engine                             |
| `cargo build --no-default-features`                      | none: pages are shown without script          |

The first V8 build downloads a prebuilt V8 static library.

Luma's own engine is not written yet. The `js-luma` build compiles and runs, but reports that scripts were not run. The engine plugs in at `crates/js/src/engine/luma.rs`, which documents the contract. It is small because the web platform is not bound to the engine object by object: all of it is plain ES5 JavaScript (`crates/js/src/prelude.js`) over a single host function, so an engine only has to evaluate source text, expose that one function, and (for modules) link module graphs. The same tests then check any engine:

```sh
cargo test -p luma-js --no-default-features --features luma-engine -- --ignored
```