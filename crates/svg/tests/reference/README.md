# Reference images from resvg

These SVG files and their expected PNG renderings are copied unchanged from
the [resvg](https://github.com/linebender/resvg) test suite
(`crates/resvg/tests/tests/`, commit `054ccf39743179eee7d3a32e5b8bcf59941081da`). resvg is dual-licensed
under the Apache License 2.0 and the MIT licence; both licence files are
included here, as those licences require.

They are a sample of the cases that fall inside the subset of SVG that
`luma-svg` supports (see the crate docs), two or three from each test
directory. `tests/reference.rs` renders each SVG at the size of its PNG and
requires at least 99% of pixels to be within 24/255 of the reference in every
premultiplied channel. The tolerance allows for the two renderers
approximating curves (notably circles and dashes) slightly differently while
still catching anything visibly wrong.

When the whole relevant part of the resvg suite (639 files) was last run
against this crate, 588 of 634 rendered files met that bar. Every miss was
outside the supported subset (text, patterns, images, `context-fill`,
font-relative units, root-element `transform`/size edge cases, encodings,
mixed namespaces) or one of these deliberate differences:

- DOCTYPE-defined entities are never expanded (the XML parser's defence
  against entity-expansion attacks), so files that rely on them fail to
  parse.
- `rgba()` with mixed number and percentage channels is accepted, as CSS
  Color 4 and current browsers do; the references treat it as invalid.
- A root element written with an explicit namespace prefix (`<svg:svg>`)
  is not recognised.
