//! The script engines Luma can be built with, and the one this build uses.
//!
//! An engine is anything that implements [`Engine`](crate::Engine): it
//! evaluates source text and lets scripts call one host function. Which
//! one a build uses is a Cargo feature of this crate:
//!
//! | feature       | engine                                   |
//! |---------------|------------------------------------------|
//! | `v8` (default)| [V8](https://v8.dev), in `v8.rs`          |
//! | `luma-engine` | Luma's own engine, in `luma.rs`          |
//! | neither       | none: [`ENGINE`](crate::ENGINE) is `None` |
//!
//! `luma-engine` wins when both are enabled, so `--features luma-engine`
//! switches engines on its own; add `--no-default-features` to leave V8
//! out of the build altogether.

#[cfg(feature = "luma-engine")]
mod luma;
#[cfg(not(any(feature = "v8", feature = "luma-engine")))]
mod none;
#[cfg(all(feature = "v8", not(feature = "luma-engine")))]
mod v8;
#[cfg(all(feature = "v8", not(feature = "luma-engine")))]
mod v8_modules;

/// The engine this build runs scripts with.
#[cfg(feature = "luma-engine")]
pub(crate) type Selected<H> = luma::LumaEngine<H>;
/// The engine this build runs scripts with.
#[cfg(all(feature = "v8", not(feature = "luma-engine")))]
pub(crate) type Selected<H> = v8::V8Engine<H>;
/// The engine this build runs scripts with.
#[cfg(not(any(feature = "v8", feature = "luma-engine")))]
pub(crate) type Selected<H> = none::NoEngine<H>;
