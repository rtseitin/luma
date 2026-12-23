//! The engine of a build without one: it can't be created.

use std::marker::PhantomData;

use crate::{Engine, Host, ScriptError, Value};

/// No script engine. [`Engine::new`] always fails.
pub(crate) struct NoEngine<H>(PhantomData<H>, std::convert::Infallible);

impl<H: Host> Engine<H> for NoEngine<H> {
    const NAME: Option<&'static str> = None;

    fn new(_host: H) -> Result<Self, ScriptError> {
        Err(ScriptError::engine(
            "this build of Luma has no JavaScript engine",
        ))
    }

    fn eval(&mut self, _source: &str, _name: &str) -> Result<Value, ScriptError> {
        match self.1 {}
    }

    fn host(&mut self) -> &mut H {
        match self.1 {}
    }
}
