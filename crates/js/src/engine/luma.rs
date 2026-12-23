//! Luma's own JavaScript engine: the place it plugs in.
//!
//! The engine itself does not exist yet. This backend is the seam for it:
//! a build with the `luma-engine` feature selects [`LumaEngine`], and every
//! script fails with a clear "not implemented" error until the three
//! methods below are filled in.
//!
//! # What the engine has to provide
//!
//! The DOM is not bound to the engine object by object. All of it
//! (`document`, elements, events, timers, `console`) is ordinary JavaScript
//! in `src/prelude.js`, written against a single host function. So an
//! engine needs exactly two things, both part of [`Engine`]:
//!
//! 1. **`eval`**: run source text as a classic script in one long-lived
//!    global scope, returning the completion value, or the uncaught
//!    exception as a [`ScriptError`]. Only primitive results matter
//!    (see [`Value`]).
//! 2. **A global function `__luma_host(op, ...args)`** that forwards to
//!    [`Host::call`] and returns its result, throwing an `Error` with the
//!    message when the host returns `Err`. Arguments and results are
//!    [`Value`]s: `undefined`, `null`, booleans, numbers, strings, and (for
//!    results only) arrays of those.
//!
//! 3. **`eval_module`** (optional; the default reports modules as
//!    unsupported): run a module and what it imports. The engine asks the
//!    host where an import points (`module_resolve(specifier, referrer)`)
//!    and for its source (`module_source(url)`), and gives each module an
//!    `import.meta.url`. `import()` in any script goes the same way.
//!
//! The engine owns the host between calls and hands it back through
//! [`Engine::host`]; the runtime uses that to lend the document to the
//! host around each `eval`.
//!
//! # What the prelude needs from the language
//!
//! `prelude.js` is deliberately plain ES5: functions and closures,
//! prototypes and `Object.create`, `Object.defineProperty` accessors,
//! `Object.setPrototypeOf`, arrays, regular expressions, `JSON`,
//! `try`/`catch`, indirect `eval` (for scripts inserted by scripts) and
//! the `Function` constructor (for `onclick` attributes). No classes,
//! `let`, arrow functions, or `Map`.
//!
//! Newer features are used only when they exist, and what depends on
//! them is then missing: `Promise` (`fetch`, `queueMicrotask`,
//! `customElements.whenDefined`), `Proxy` (`dataset`, named storage
//! items), `Symbol.iterator` (`for...of` over lists), and typed arrays
//! (`TextEncoder`, `crypto`).
//!
//! # Checking it
//!
//! The tests in `src/lib.rs` use only [`Runtime`](crate::Runtime), so they
//! run against whichever engine is selected. Under `luma-engine` they are
//! marked ignored while the engine is missing; this runs them anyway and
//! is the conformance check for this backend:
//!
//! ```sh
//! cargo test -p luma-js --no-default-features --features luma-engine -- --ignored
//! ```

use crate::{Engine, Host, ScriptError, Value};

/// Luma's own script engine (not implemented yet).
pub(crate) struct LumaEngine<H> {
    host: H,
}

impl<H: Host> Engine<H> for LumaEngine<H> {
    const NAME: Option<&'static str> = Some("luma");

    fn new(host: H) -> Result<Self, ScriptError> {
        // TODO(js-engine): create the interpreter's global scope here and
        // define `__luma_host` on it.
        Ok(LumaEngine { host })
    }

    fn eval(&mut self, _source: &str, _name: &str) -> Result<Value, ScriptError> {
        // TODO(js-engine): parse and run `_source`.
        Err(ScriptError::engine(
            "Luma's own JavaScript engine is not implemented yet \
             (build with the `js-v8` feature to run scripts)",
        ))
    }

    fn host(&mut self) -> &mut H {
        &mut self.host
    }
}
