//! ES modules and promise rejections for the V8 backend ([HTML §8.1.6][modules]).
//!
//! [modules]: https://html.spec.whatwg.org/multipage/webappapis.html#integration-with-the-javascript-module-system
//!
//! V8 parses, links and evaluates modules; fetching them is the host's
//! job. A module graph is loaded eagerly: every module a module imports
//! is resolved (`module_resolve`), fetched (`module_source` for the first,
//! `module_sources` for each level of imports at once) and compiled
//! before the graph is linked, so linking only looks modules up.
//!
//! # Unsafe
//!
//! Three of V8's callbacks (resolving an import during linking, filling
//! in `import.meta`, and hearing of a rejected promise) are handed a
//! context or message but no handle scope, and the `v8` crate only makes
//! one from those through an `unsafe` constructor. Those three callbacks
//! are the only unsafe code in Luma. The constructor's requirement is
//! that it is called from within a V8 callback, which is exactly where
//! they run.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::num::NonZeroI32;

use crate::{Host, Value};

/// The modules of one isolate, by URL and by identity.
#[derive(Default)]
pub(super) struct Modules {
    by_url: HashMap<String, v8::Global<v8::Module>>,
    /// Modules by V8's identity hash (which can collide), with their URL.
    urls: HashMap<NonZeroI32, Vec<(v8::Global<v8::Module>, String)>>,
}

impl Modules {
    fn url_of(&self, module: v8::Local<v8::Module>) -> Option<String> {
        self.urls
            .get(&module.get_identity_hash())?
            .iter()
            .find(|(known, _)| *known == module)
            .map(|(_, url)| url.clone())
    }
}

fn throw(scope: &mut v8::PinScope, message: &str) {
    if let Some(message) = v8::String::new(scope, message) {
        let exception = v8::Exception::error(scope, message);
        scope.throw_exception(exception);
    }
}

/// Ask the host for a string, throwing its error as an exception.
fn host_string<H: Host>(scope: &mut v8::PinScope, op: &str, args: &[&str]) -> Option<String> {
    let args: Vec<Value> = args
        .iter()
        .map(|a| Value::String((*a).to_owned()))
        .collect();
    let result = match scope.get_slot_mut::<H>() {
        Some(host) => host.call(op, &args),
        None => Err("no host".to_owned()),
    };
    match result {
        Ok(Value::String(s)) => Some(s),
        Ok(_) => {
            throw(scope, "the host returned no text");
            None
        }
        Err(message) => {
            throw(scope, &message);
            None
        }
    }
}

fn compile<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: &str,
    url: &str,
) -> Option<v8::Local<'s, v8::Module>> {
    let code = v8::String::new(scope, source)?;
    let name = v8::String::new(scope, url)?;
    let origin = v8::ScriptOrigin::new(
        scope,
        name.into(),
        0,
        0,
        false,
        0,
        None,
        false,
        false,
        true,
        None,
    );
    let mut source = v8::script_compiler::Source::new(code, Some(&origin));
    let module = v8::script_compiler::compile_module(scope, &mut source)?;
    let global = v8::Global::new(scope, module);
    let hash = module.get_identity_hash();
    let modules = scope.get_slot_mut::<Modules>()?;
    modules.by_url.insert(url.to_owned(), global.clone());
    modules
        .urls
        .entry(hash)
        .or_default()
        .push((global, url.to_owned()));
    Some(module)
}

/// The module at `url`, compiled, with everything it imports (directly or
/// not) compiled too. `source` is the module's text if the caller has it
/// (an inline `<script type=module>`); otherwise it is fetched. A failure
/// is left as a pending exception.
pub(super) fn load<'s, H: Host>(
    scope: &mut v8::PinScope<'s, '_>,
    url: &str,
    source: Option<&str>,
) -> Option<v8::Local<'s, v8::Module>> {
    let known = scope
        .get_slot::<Modules>()
        .and_then(|m| m.by_url.get(url).cloned());
    if let (Some(known), None) = (known, source) {
        return Some(v8::Local::new(scope, known));
    }
    let fetched;
    let source = match source {
        Some(source) => source,
        None => {
            fetched = host_string::<H>(scope, "module_source", &[url])?;
            &fetched
        }
    };
    let root = compile(scope, source, url)?;
    // Level by level: the modules one level imports are fetched together.
    let mut level = vec![(v8::Global::new(scope, root), url.to_owned())];
    while !level.is_empty() {
        let mut wanted: Vec<String> = Vec::new();
        for (module, referrer) in &level {
            let module = v8::Local::new(scope, module);
            let requests = module.get_module_requests();
            for i in 0..requests.length() {
                let Some(request) = requests
                    .get(scope, i)
                    .and_then(|r| v8::Local::<v8::ModuleRequest>::try_from(r).ok())
                else {
                    continue;
                };
                let specifier = request.get_specifier().to_rust_string_lossy(scope);
                let target = host_string::<H>(scope, "module_resolve", &[&specifier, referrer])?;
                let loaded = scope
                    .get_slot::<Modules>()
                    .is_some_and(|m| m.by_url.contains_key(&target));
                if !loaded && !wanted.contains(&target) {
                    wanted.push(target);
                }
            }
        }
        level.clear();
        if wanted.is_empty() {
            break;
        }
        let args: Vec<Value> = wanted.iter().cloned().map(Value::String).collect();
        let fetched = match scope.get_slot_mut::<H>() {
            Some(host) => host.call("module_sources", &args),
            None => Err("no host".to_owned()),
        };
        let sources = match fetched {
            Ok(Value::List(sources)) if sources.len() == wanted.len() => sources,
            Ok(_) => {
                throw(scope, "the host returned no module sources");
                return None;
            }
            Err(message) => {
                throw(scope, &message);
                return None;
            }
        };
        for (target, text) in wanted.into_iter().zip(sources) {
            let Value::String(text) = text else {
                throw(scope, "the host returned no text");
                return None;
            };
            let imported = compile(scope, &text, &target)?;
            level.push((v8::Global::new(scope, imported), target));
        }
    }
    Some(root)
}

/// Link `module` (if it isn't yet) and run it. Returns the promise of its
/// evaluation.
pub(super) fn evaluate<'s, H: Host>(
    scope: &mut v8::PinScope<'s, '_>,
    module: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Promise>> {
    if module.get_status() == v8::ModuleStatus::Uninstantiated {
        module.instantiate_module(scope, resolve::<H>)?;
    }
    let value = module.evaluate(scope)?;
    v8::Local::<v8::Promise>::try_from(value).ok()
}

/// V8 asks which module `specifier` names when `referrer` imports it.
/// [`load`] has already compiled it.
fn resolve<'s, H: Host>(
    context: v8::Local<'s, v8::Context>,
    specifier: v8::Local<'s, v8::String>,
    _attributes: v8::Local<'s, v8::FixedArray>,
    referrer: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Module>> {
    // SAFETY: V8 calls this during `instantiate_module`, inside `context`.
    v8::callback_scope!(unsafe scope, context);
    let specifier = specifier.to_rust_string_lossy(scope);
    let referrer = scope
        .get_slot::<Modules>()
        .and_then(|m| m.url_of(referrer))
        .unwrap_or_default();
    let target = host_string::<H>(scope, "module_resolve", &[&specifier, &referrer])?;
    let module = scope
        .get_slot::<Modules>()
        .and_then(|m| m.by_url.get(&target).cloned());
    match module {
        Some(module) => Some(v8::Local::new(scope, module)),
        None => {
            throw(scope, &format!("module '{target}' was not loaded"));
            None
        }
    }
}

/// `import.meta` for `module`: its `url`.
pub(super) unsafe extern "C" fn import_meta(
    context: v8::Local<v8::Context>,
    module: v8::Local<v8::Module>,
    meta: v8::Local<v8::Object>,
) {
    // SAFETY: V8 calls this while running `module`, inside `context`.
    v8::callback_scope!(unsafe scope, context);
    let url = scope.get_slot::<Modules>().and_then(|m| m.url_of(module));
    if let Some(url) = url
        && let Some(key) = v8::String::new(scope, "url")
        && let Some(value) = v8::String::new(scope, &url)
    {
        meta.create_data_property(scope, key.into(), value.into());
    }
}

/// The targets of `module`'s imports, as URLs.
fn imports_of<H: Host>(
    scope: &mut v8::PinScope,
    module: v8::Local<v8::Module>,
    referrer: &str,
) -> Option<Vec<String>> {
    let requests = module.get_module_requests();
    let mut targets = Vec::new();
    for i in 0..requests.length() {
        let Some(request) = requests
            .get(scope, i)
            .and_then(|r| v8::Local::<v8::ModuleRequest>::try_from(r).ok())
        else {
            continue;
        };
        let specifier = request.get_specifier().to_rust_string_lossy(scope);
        let target = host_string::<H>(scope, "module_resolve", &[&specifier, referrer])?;
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    Some(targets)
}

/// `__luma_define(url, source)`: compile a module that script fetched
/// (see [`IMPORT_GLUE`]). Returns what it imports, as
/// `[url, compiled, url, compiled, ...]`.
pub(super) fn define<H: Host>(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    let url = args.get(0).to_rust_string_lossy(scope);
    let source = args.get(1).to_rust_string_lossy(scope);
    let known = scope
        .get_slot::<Modules>()
        .and_then(|m| m.by_url.get(&url).cloned());
    let module = match known {
        Some(known) => v8::Local::new(scope, known),
        None => match compile(scope, &source, &url) {
            Some(module) => module,
            // The exception is pending; the caller's `catch` gets it.
            None => return,
        },
    };
    let Some(targets) = imports_of::<H>(scope, module, &url) else {
        return;
    };
    let list = v8::Array::new(scope, 0);
    for (i, target) in targets.iter().enumerate() {
        let compiled = scope
            .get_slot::<Modules>()
            .is_some_and(|m| m.by_url.contains_key(target));
        let Some(name) = v8::String::new(scope, target) else {
            continue;
        };
        let compiled = v8::Boolean::new(scope, compiled);
        list.set_index(scope, 2 * i as u32, name.into());
        list.set_index(scope, 2 * i as u32 + 1, compiled.into());
    }
    rv.set(list.into());
}

/// `__luma_run(url)`: link and run a module whose graph is compiled, and
/// promise its namespace.
pub(super) fn run<H: Host>(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    let url = args.get(0).to_rust_string_lossy(scope);
    let module = scope
        .get_slot::<Modules>()
        .and_then(|m| m.by_url.get(&url).cloned());
    let Some(module) = module else {
        throw(scope, &format!("module '{url}' was not loaded"));
        return;
    };
    let module = v8::Local::new(scope, module);
    if let Some(namespace) = namespace_when_run::<H>(scope, module) {
        rv.set(namespace.into());
    }
}

/// Run `module` and promise its namespace once it has.
fn namespace_when_run<'s, H: Host>(
    scope: &mut v8::PinScope<'s, '_>,
    module: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Promise>> {
    let evaluated = evaluate::<H>(scope, module)?;
    let give = v8::Function::builder(return_data)
        .data(module.get_module_namespace())
        .build(scope)?;
    evaluated.then(scope, give)
}

/// Script that loads a module graph without blocking: each module is
/// fetched as a request like any other, compiled with `__luma_define`
/// when it arrives, and its imports fetched in turn; when the whole
/// graph is in, `__luma_run` links and runs it. A module being fetched
/// for one import is waited for by the others that need it.
pub(super) const IMPORT_GLUE: &str = r"(function (global, define, run) {
  delete global.__luma_define;
  delete global.__luma_run;
  var loading = {}, loadScript;
  global.__luma_loader = function (loader) { loadScript = loader; };
  function load(url, done) {
    if (loading[url]) {
      loading[url].push(done);
      return;
    }
    loading[url] = [done];
    function finish(error) {
      var waiting = loading[url];
      delete loading[url];
      for (var i = 0; i < waiting.length; i++) waiting[i](error);
    }
    loadScript(url, function (text) {
      var imports = [];
      if (text === null) {
        return finish(new TypeError('Failed to fetch dynamically imported module: ' + url));
      }
      try {
        imports = define(url, text);
      } catch (e) {
        return finish(e);
      }
      var wanted = [];
      for (var i = 0; i < imports.length; i += 2) {
        if (!imports[i + 1] || loading[imports[i]]) wanted.push(imports[i]);
      }
      var left = wanted.length, failed = null;
      if (!left) return finish(null);
      wanted.forEach(function (dependency) {
        load(dependency, function (error) {
          failed = failed || error;
          if (--left === 0) finish(failed);
        });
      });
    });
  }
  Object.defineProperty(global, '__luma_import', {
    value: function (url) {
      return new Promise(function (resolve, reject) {
        load(url, function (error) {
          if (error) return reject(error);
          try {
            resolve(run(url));
          } catch (e) {
            reject(e);
          }
        });
      });
    }
  });
})(this, __luma_define, __luma_run);";

/// `import(specifier)`: load, link and run the module, and promise its
/// namespace. A module that is already compiled runs at once; one that
/// has to be fetched is loaded by [`IMPORT_GLUE`], without blocking.
pub(super) fn dynamic_import<'s, H: Host>(
    scope: &mut v8::PinScope<'s, '_>,
    _options: v8::Local<'s, v8::Data>,
    referrer: v8::Local<'s, v8::Value>,
    specifier: v8::Local<'s, v8::String>,
    _attributes: v8::Local<'s, v8::FixedArray>,
) -> Option<v8::Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);
    let specifier = specifier.to_rust_string_lossy(scope);
    let referrer = referrer.to_rust_string_lossy(scope);
    v8::tc_scope!(let scope, scope);
    let namespace = (|| {
        let url = host_string::<H>(scope, "module_resolve", &[&specifier, &referrer])?;
        let known = scope
            .get_slot::<Modules>()
            .and_then(|m| m.by_url.get(&url).cloned());
        if let Some(known) = known {
            let module = v8::Local::new(scope, known);
            return namespace_when_run::<H>(scope, module);
        }
        let context = scope.get_current_context();
        let key = v8::String::new(scope, "__luma_import")?;
        let import = context.global(scope).get(scope, key.into())?;
        let import = v8::Local::<v8::Function>::try_from(import).ok()?;
        let url = v8::String::new(scope, &url)?;
        let receiver = v8::undefined(scope).into();
        let promise = import.call(scope, receiver, &[url.into()])?;
        v8::Local::<v8::Promise>::try_from(promise).ok()
    })();
    match namespace {
        Some(namespace) => {
            resolver.resolve(scope, namespace.into());
        }
        None => {
            let exception = scope
                .exception()
                .unwrap_or_else(|| v8::undefined(scope).into());
            scope.reset();
            resolver.reject(scope, exception);
        }
    }
    Some(promise)
}

/// Promises that were rejected with no handler, with what they were
/// rejected with. One that gets a handler later is taken off again; what
/// is left when a script finishes is reported.
#[derive(Default)]
pub(super) struct Rejections(Vec<(v8::Global<v8::Promise>, String)>);

impl Rejections {
    /// Forget `promise`'s rejection: its failure is reported another way.
    pub(super) fn forget(&mut self, promise: v8::Local<v8::Promise>) {
        self.0.retain(|(known, _)| *known != promise);
    }

    /// The reasons of the rejections nothing handled, forgetting them.
    pub(super) fn take(&mut self) -> Vec<String> {
        self.0.drain(..).map(|(_, reason)| reason).collect()
    }
}

/// V8 reports a promise rejected without a handler, or one that got its
/// handler afterwards.
pub(super) unsafe extern "C" fn promise_rejected(message: v8::PromiseRejectMessage) {
    // SAFETY: V8 calls this while running script, in the promise's context.
    v8::callback_scope!(unsafe scope, &message);
    let promise = message.get_promise();
    match message.get_event() {
        v8::PromiseRejectEvent::PromiseRejectWithNoHandler => {
            let reason = match message.get_value() {
                Some(value) => {
                    // An error's stack says more than its message.
                    let stack = v8::Local::<v8::Object>::try_from(value).ok().and_then(|o| {
                        let key = v8::String::new(scope, "stack")?;
                        o.get(scope, key.into()).filter(|s| s.is_string())
                    });
                    stack.unwrap_or(value).to_rust_string_lossy(scope)
                }
                None => "undefined".to_owned(),
            };
            let promise = v8::Global::new(scope, promise);
            if let Some(rejections) = scope.get_slot_mut::<Rejections>() {
                // A page that rejects without end doesn't grow this.
                if rejections.0.len() < 64 {
                    rejections.0.push((promise, reason));
                }
            }
        }
        v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => {
            if let Some(rejections) = scope.get_slot_mut::<Rejections>() {
                rejections.0.retain(|(known, _)| *known != promise);
            }
        }
        _ => {}
    }
}

fn return_data(
    _scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    rv.set(args.data());
}
