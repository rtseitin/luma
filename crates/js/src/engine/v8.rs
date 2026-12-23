//! The [V8](https://v8.dev) backend, through the `v8` crate.
//!
//! One isolate and one context per engine. The host lives in an isolate
//! slot, where the `__luma_host` callback finds it.
//!
//! An isolate is entered on its thread from creation to drop, and V8
//! requires isolates to be dropped in the reverse order of creation (the
//! `v8` crate panics otherwise, and leaving an isolate early needs
//! `unsafe`). Rather than ask every caller to get that order right, at
//! most one engine may be alive per thread: [`Engine::new`] fails while
//! another is. A page's engine must be dropped before the next page's is
//! made.
//!
//! A script that runs for longer than [`BUDGET`] is terminated by a
//! watchdog thread, so a page with an endless loop costs its own script
//! and not the browser. One that uses up its memory is stopped too, and
//! the page runs no more script.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use super::v8_modules::{self, Modules, Rejections};
use crate::{Engine, Host, ScriptError, Value};

/// How long one evaluation may run before it is terminated.
const BUDGET: Duration = Duration::from_secs(5);

/// A V8 isolate with one context.
pub(crate) struct V8Engine<H> {
    isolate: v8::OwnedIsolate,
    context: v8::Global<v8::Context>,
    watchdog: Watchdog,
    /// The page's scripts used up their memory: nothing runs any more.
    out_of_memory: bool,
    host: PhantomData<H>,
    // Last, so the thread is free again only once the isolate is gone.
    _alive: Alive,
}

thread_local! {
    /// Whether this thread has a live engine.
    static ALIVE: Cell<bool> = const { Cell::new(false) };
    /// This thread's engine, for [`near_heap_limit`] to stop.
    static ISOLATE: RefCell<Option<v8::IsolateHandle>> = const { RefCell::new(None) };
    /// Whether [`near_heap_limit`] stopped it.
    static HEAP_FULL: Cell<bool> = const { Cell::new(false) };
}

/// The most memory a page's script objects may take, in bytes.
const HEAP_BYTES: usize = if cfg!(test) { 128 << 20 } else { 2 << 30 };

/// V8 calls this when the heap is almost full, and ends the process if it
/// fills up. Stop the script, with some room for it to notice.
extern "C" fn near_heap_limit(_: *mut c_void, current: usize, _: usize) -> usize {
    ISOLATE.with_borrow(|isolate| {
        if let Some(isolate) = isolate {
            isolate.terminate_execution();
        }
    });
    HEAP_FULL.set(true);
    current + current / 4
}

/// Marks this thread as having a live engine until dropped.
struct Alive;

impl Alive {
    fn claim() -> Option<Self> {
        ALIVE.with(|alive| (!alive.replace(true)).then_some(Alive))
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        // The thread-local may already be gone if the thread is exiting.
        let _ = ALIVE.try_with(|alive| alive.set(false));
    }
}

fn initialize() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // "Unprotected": isolates are created on whichever thread makes a
        // page (including test threads), and the default platform's
        // memory protection keys only work on threads descended from the
        // one that initialised V8.
        let platform = v8::new_unprotected_default_platform(0, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
}

impl<H: Host> Engine<H> for V8Engine<H> {
    const NAME: Option<&'static str> = Some("v8");

    fn new(host: H) -> Result<Self, ScriptError> {
        let Some(alive) = Alive::claim() else {
            return Err(ScriptError::engine(
                "another page's script engine is still alive on this thread",
            ));
        };
        initialize();
        let params = v8::CreateParams::default().heap_limits(0, HEAP_BYTES);
        let mut isolate = v8::Isolate::new(params);
        HEAP_FULL.set(false);
        ISOLATE.set(Some(isolate.thread_safe_handle()));
        isolate.add_near_heap_limit_callback(near_heap_limit, std::ptr::null_mut());
        isolate.set_slot(host);
        isolate.set_slot(Modules::default());
        isolate.set_slot(Rejections::default());
        isolate.set_promise_reject_callback(v8_modules::promise_rejected);
        isolate.set_host_import_module_dynamically_callback(v8_modules::dynamic_import::<H>);
        isolate.set_host_initialize_import_meta_object_callback(v8_modules::import_meta);
        let context = {
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            let function = v8::Function::new(scope, host_call::<H>);
            let key = v8::String::new(scope, "__luma_host");
            let (Some(function), Some(key)) = (function, key) else {
                return Err(ScriptError::engine("V8 could not define the host function"));
            };
            context
                .global(scope)
                .set(scope, key.into(), function.into());
            // What `import()` of a module that isn't loaded yet runs on.
            for (name, function) in [
                (
                    "__luma_define",
                    v8::Function::new(scope, v8_modules::define::<H>),
                ),
                ("__luma_run", v8::Function::new(scope, v8_modules::run::<H>)),
            ] {
                let (Some(function), Some(key)) = (function, v8::String::new(scope, name)) else {
                    return Err(ScriptError::engine(
                        "V8 could not define the module functions",
                    ));
                };
                context
                    .global(scope)
                    .set(scope, key.into(), function.into());
            }
            let glue = compile(scope, v8_modules::IMPORT_GLUE, "luma:import")
                .and_then(|script| script.run(scope));
            if glue.is_none() {
                return Err(ScriptError::engine("V8 could not set up module loading"));
            }
            v8::Global::new(scope, context)
        };
        let watchdog = Watchdog::new(isolate.thread_safe_handle());
        Ok(V8Engine {
            isolate,
            context,
            watchdog,
            out_of_memory: false,
            host: PhantomData,
            _alive: alive,
        })
    }

    fn eval(&mut self, source: &str, name: &str) -> Result<Value, ScriptError> {
        self.run(name, |scope| {
            let completion = compile(scope, source, name)?.run(scope)?;
            Some(from_v8(scope, completion))
        })
    }

    fn eval_module(&mut self, source: Option<&str>, url: &str) -> Result<(), ScriptError> {
        let failure = self.run(url, |scope| {
            let module = v8_modules::load::<H>(scope, url, source)?;
            let evaluated = v8_modules::evaluate::<H>(scope, module)?;
            // A module that throws rejects its promise rather than
            // raising an exception.
            Some(match evaluated.state() {
                v8::PromiseState::Rejected => {
                    if let Some(rejections) = scope.get_slot_mut::<Rejections>() {
                        rejections.forget(evaluated);
                    }
                    let reason = evaluated.result(scope);
                    Value::String(reason.to_rust_string_lossy(scope))
                }
                _ => Value::Undefined,
            })
        })?;
        match failure {
            Value::String(reason) => Err(ScriptError {
                message: format!("Uncaught {reason}"),
                script: url.to_owned(),
                line: None,
            }),
            _ => Ok(()),
        }
    }

    fn host(&mut self) -> &mut H {
        self.isolate
            .get_slot_mut::<H>()
            .expect("the host is set when the engine is created")
    }
}

impl<H: Host> V8Engine<H> {
    /// Run `f` in the context, under the watchdog. `None` from `f` means
    /// an exception is pending, which becomes the error.
    fn run(
        &mut self,
        name: &str,
        f: impl FnOnce(&mut v8::PinScope) -> Option<Value>,
    ) -> Result<Value, ScriptError> {
        if self.out_of_memory {
            return Ok(Value::Undefined);
        }
        let run = self.watchdog.start();
        let result = {
            v8::scope!(let scope, &mut self.isolate);
            let context = v8::Local::new(scope, &self.context);
            let scope = &mut v8::ContextScope::new(scope, context);
            v8::tc_scope!(let scope, scope);
            match f(scope) {
                Some(value) => Ok(value),
                None if scope.has_terminated() => Err(ScriptError {
                    message: if HEAP_FULL.get() {
                        "script stopped: the page's scripts ran out of memory".to_owned()
                    } else {
                        format!(
                            "script stopped: it ran for more than {} seconds",
                            BUDGET.as_secs()
                        )
                    },
                    script: name.to_owned(),
                    line: None,
                }),
                None => {
                    let message = scope.message();
                    // Where it was thrown: the first frame of the stack.
                    let thrown_at = scope
                        .stack_trace()
                        .map(|s| s.to_rust_string_lossy(scope))
                        .and_then(|s| {
                            s.lines()
                                .find(|l| l.trim_start().starts_with("at "))
                                .map(|l| format!(" ({})", l.trim()))
                        })
                        .unwrap_or_default();
                    Err(ScriptError {
                        message: message.map_or_else(
                            || "uncaught exception".to_owned(),
                            |m| m.get(scope).to_rust_string_lossy(scope),
                        ) + &thrown_at,
                        script: message
                            .and_then(|m| m.get_script_resource_name(scope))
                            .filter(|n| n.is_string())
                            .map_or_else(|| name.to_owned(), |n| n.to_rust_string_lossy(scope)),
                        line: message.and_then(|m| m.get_line_number(scope)),
                    })
                }
            }
        };
        self.watchdog.finish(run);
        self.out_of_memory = HEAP_FULL.get();
        self.isolate.cancel_terminate_execution();
        // Promises rejected during the run that nothing handled by its
        // end (microtasks included) go to the console.
        let unhandled = self
            .isolate
            .get_slot_mut::<Rejections>()
            .map(Rejections::take)
            .unwrap_or_default();
        for reason in unhandled {
            let message = format!("Uncaught (in promise) {reason}");
            if let Some(host) = self.isolate.get_slot_mut::<H>() {
                // The console can't fail in a way worth reporting.
                let _ = host.call(
                    "log",
                    &[Value::String("error".to_owned()), Value::String(message)],
                );
            }
        }
        result
    }
}

fn compile<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: &str,
    name: &str,
) -> Option<v8::Local<'s, v8::Script>> {
    let code = v8::String::new(scope, source)?;
    let name = v8::String::new(scope, name)?;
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
        false,
        None,
    );
    v8::Script::compile(scope, code, Some(&origin))
}

/// `__luma_host(op, ...args)`: forward to [`Host::call`].
fn host_call<H: Host>(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue,
) {
    let op = args.get(0).to_rust_string_lossy(scope);
    let values: Vec<Value> = (1..args.length())
        .map(|i| from_v8(scope, args.get(i)))
        .collect();
    let result = match scope.get_slot_mut::<H>() {
        Some(host) => host.call(&op, &values),
        None => Err("no host".to_owned()),
    };
    match result {
        Ok(value) => {
            let value = to_v8(scope, &value);
            rv.set(value);
        }
        Err(message) => {
            if let Some(message) = v8::String::new(scope, &message) {
                let exception = v8::Exception::error(scope, message);
                scope.throw_exception(exception);
            }
        }
    }
}

fn from_v8(scope: &mut v8::PinScope, value: v8::Local<v8::Value>) -> Value {
    if value.is_undefined() {
        Value::Undefined
    } else if value.is_null() {
        Value::Null
    } else if value.is_boolean() {
        Value::Bool(value.is_true())
    } else if value.is_number() {
        Value::Number(value.number_value(scope).unwrap_or(f64::NAN))
    } else if value.is_string() {
        Value::String(value.to_rust_string_lossy(scope))
    } else if let Ok(array) = v8::Local::<v8::Array>::try_from(value) {
        Value::List(
            (0..array.length())
                .map(|i| match array.get_index(scope, i) {
                    Some(item) => from_v8(scope, item),
                    None => Value::Undefined,
                })
                .collect(),
        )
    } else {
        // Objects and functions don't cross the boundary.
        Value::Undefined
    }
}

fn to_v8<'s>(scope: &mut v8::PinScope<'s, '_>, value: &Value) -> v8::Local<'s, v8::Value> {
    match value {
        Value::Undefined => v8::undefined(scope).into(),
        Value::Null => v8::null(scope).into(),
        Value::Bool(b) => v8::Boolean::new(scope, *b).into(),
        Value::Number(n) => v8::Number::new(scope, *n).into(),
        Value::String(s) => match v8::String::new(scope, s) {
            Some(s) => s.into(),
            // Longer than V8's string limit.
            None => v8::undefined(scope).into(),
        },
        Value::List(items) => {
            // Built whole: setting items one by one would run setters a
            // page put on `Array.prototype`.
            let items: Vec<_> = items.iter().map(|item| to_v8(scope, item)).collect();
            v8::Array::new_with_elements(scope, &items).into()
        }
    }
}

/// Terminates evaluations that outlive [`BUDGET`].
///
/// `running` holds the number of the evaluation in progress. The thread
/// terminates only while holding the lock and only if that number is still
/// the one it timed, so a termination can never land on a later run.
struct Watchdog {
    running: Arc<Mutex<Option<u64>>>,
    started: mpsc::Sender<u64>,
    next: u64,
}

impl Watchdog {
    fn new(isolate: v8::IsolateHandle) -> Self {
        let running = Arc::new(Mutex::new(None));
        let (started, runs) = mpsc::channel::<u64>();
        let shared = Arc::clone(&running);
        let spawned = std::thread::Builder::new()
            .name("luma-js-watchdog".to_owned())
            .spawn(move || {
                // Ends when the engine (the sender) is dropped.
                while let Ok(run) = runs.recv() {
                    let mut pending = Some(run);
                    while let Some(run) = pending.take() {
                        match runs.recv_timeout(BUDGET) {
                            // That run finished and another began.
                            Ok(next) => pending = Some(next),
                            Err(RecvTimeoutError::Timeout) => {
                                let current = shared.lock().unwrap_or_else(|e| e.into_inner());
                                if *current == Some(run) {
                                    isolate.terminate_execution();
                                }
                            }
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                }
            });
        // Without the thread there is no budget, but scripts still run.
        drop(spawned);
        Watchdog {
            running,
            started,
            next: 0,
        }
    }

    fn start(&mut self) -> u64 {
        self.next += 1;
        *self.running.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.next);
        // The thread being gone only means no budget.
        let _ = self.started.send(self.next);
        self.next
    }

    fn finish(&mut self, run: u64) {
        let mut current = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if *current == Some(run) {
            *current = None;
        }
    }
}
