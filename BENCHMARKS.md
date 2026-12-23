# Benchmarks

Times for each pipeline stage, measured with [criterion](https://crates.io/crates/criterion)
by `crates/luma/benches/pipeline.rs`. Each stage is timed on its own, starting
from the previous stages' output, so the rows of a page add up to roughly the
cost of rendering it once.

```sh
cargo bench -p luma --bench pipeline              # everything (~10 minutes)
cargo bench -p luma --bench pipeline -- flex/     # a subset, by name prefix
```

**Machine:** Apple M5 Pro (18 cores; the benchmarks are single-threaded),
24 GB RAM, macOS 26.6. Rust 1.96.1, release profile. Recorded 2026-10-18,
after Phase 9 (flexbox).

Numbers are criterion's median estimate; the confidence intervals were all
within ±2%. Viewport 1024 × 768 at device scale 1. `raster` paints the first
screen (1024 × 768) of the display list.

## Generated 5 000-row page

A 1.1 MB list: a styled header, then 5 000 `<li>` rows. Each row holds an
inline-block id, a link, a bordered tag, emphasis, wrapping text, and a
paragraph. The stylesheet uses type, class, id, descendant, child and
`:nth-child` selectors.

| Stage | Time |
|---|---:|
| HTML parse | 10.8 ms |
| CSS parse | 12.1 µs |
| Style | 83.8 ms |
| Layout | 52.4 ms |
| Display list | 2.6 ms |
| Raster (first screen) | 8.3 ms |
| **Total** | **≈ 158 ms** |

Style is the largest cost. The cascade tests every flattened rule against
every element (no rule hashing by id, class or tag yet), and each element
allocates a fresh `ComputedStyle`. Layout is next. Rasterising only the
first screen is cheap because items outside the canvas are skipped early.

## Example pages

`crates/luma/examples/*.html`, with linked stylesheets and images loaded
from disk beforehand (loading isn't timed).

| Page | HTML parse | CSS parse | Style | Layout | Display list | Raster |
|---|---:|---:|---:|---:|---:|---:|
| `boxes.html` | 11.4 µs | 20.6 µs | 64.8 µs | 17.0 µs | 0.65 µs | 1.81 ms |
| `broken.html` | 5.7 µs | 10.9 µs | 35.4 µs | 16.3 µs | 0.52 µs | 1.36 ms |
| `flex.html` | 24.1 µs | 32.3 µs | 118.6 µs | 166.7 µs | 2.56 µs | 1.45 ms |
| `hello.html` | 8.9 µs | 8.4 µs | 35.7 µs | 24.5 µs | 1.11 µs | 1.39 ms |
| `images.html` | 9.2 µs | 8.3 µs | 43.7 µs | 18.0 µs | 0.61 µs | 1.60 ms |
| `svg.html` | 11.3 µs | 6.5 µs | 47.2 µs | 19.3 µs | 0.68 µs | 2.01 ms |
| `text.html` | 11.7 µs | 5.9 µs | 47.2 µs | 45.8 µs | 2.35 µs | 1.42 ms |

On small pages, rasterisation (≈ 1.3 ms) is mostly the fixed cost of
clearing and filling a 1024 × 768 canvas. Everything before it takes well
under a millisecond.

## Images

| Benchmark | Time |
|---|---:|
| Decode `checker.png` (252 B) | 4.2 µs |
| Decode `dot.png` (791 B) | 8.9 µs |
| Decode `gradient.png` (665 B) | 37.8 µs |
| Decode `landscape.jpg` (4.8 KB) | 118.2 µs |
| Paint `images.html` (display list + raster) | 1.60 ms |

## SVG

| Benchmark | Time |
|---|---:|
| Parse `logo.svg` | 10.9 µs |
| Rasterise `logo.svg` at 512 × 512 | 1.20 ms |
| Parse `icon.svg` | 3.3 µs |
| Rasterise `icon.svg` at 512 × 512 | 1.03 ms |

## Flex layout

| Benchmark | Time |
|---|---:|
| Layout `flex.html` | 168.4 µs |
| Layout of a nested flex tree (see below) | 30.4 ms |

The nested tree is 6 levels of flex containers alternating between rows and
columns, each with 4 children: 1 365 containers over 4 096 text leaves, with
`flex`, `gap`, `align-items` and `justify-content` set. Items are laid out
several times (measure, final size, stretch); the measurement cache in
`Ctx::measure_block_at` keeps the work linear in depth rather than
exponential.

## Notes for next time

- Re-run on the same machine before comparing; numbers from different
  hardware aren't comparable.
- The likely first optimisation target is style: index rules by their
  rightmost id, class and tag, as browsers do, and share `ComputedStyle`
  between siblings with identical matched rules.
