//! Evaluating a Nybl snippet against a live world, between steps.

use serde::Serialize;
use serde_json::Value as Json;

use crate::script;
use crate::world::World;

/// What a snippet came to.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Evaluated {
    /// The value of the snippet's last expression, as plain JSON; `null`
    /// when it does not end in an expression. A component or other record
    /// is an object, a Vec2 is `{"x", "y"}`, an entity is its id.
    pub value: Json,
    /// What it printed.
    pub output: Vec<String>,
}

/// Why a snippet failed. The world is as it was.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EvalError {
    /// The line of the snippet, or of the module the failure is in.
    pub line: Option<u32>,
    pub message: String,
    /// What it printed before it failed.
    pub output: Vec<String>,
}

impl World {
    /// Evaluate a Nybl snippet against the world as it is. Call it between
    /// steps.
    ///
    /// The snippet has the host API a handler has, without `me`: it reads
    /// with `get`, `find` and the rest, and asks for changes with `spawn`,
    /// `spawn_child`, `remove`, `send`, `send_to`, `set` and `load_scene`.
    /// As in a handler, a request changes nothing while the snippet runs.
    /// When the snippet ends normally its requests are carried out at once,
    /// in the order it made them; `load_scene` too, since no step is in
    /// progress. A snippet that fails changes nothing.
    pub fn eval(&mut self, source: &str) -> Result<Evaluated, EvalError> {
        let (result, requests) = script::evaluate(
            &self.defs,
            &self.state,
            &self.caches,
            &self.scripts,
            self.role,
            &self.group,
            source,
        );
        match result {
            Ok(value) => Ok(Evaluated {
                value,
                output: self.carry_out(requests, ""),
            }),
            Err(failure) => Err(EvalError {
                line: failure.line.filter(|line| *line > 0),
                message: match failure.module.as_str() {
                    "" => failure.message,
                    module => format!("in module `{module}`: {}", failure.message),
                },
                output: requests.prints,
            }),
        }
    }
}
