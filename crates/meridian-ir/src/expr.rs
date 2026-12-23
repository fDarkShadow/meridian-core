// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use cel::objects::{Key, Map as CelMap};
use cel::{Context, Env, ExecutionError, Program, Value as Cel};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use thiserror::Error;

const MAX_LENGTH: usize = 4096;
const MAX_NESTING: usize = 32;
/// Comprehension steps. CEL always terminates, but nested comprehensions can be slow.
const MAX_STEPS: u32 = 200_000;

/// A CEL expression, compiled on use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Expression(String);

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ExpressionError {
    #[error("invalid expression: {0}")]
    Invalid(String),
    /// Never carries the values involved: they can be sensitive.
    #[error("expression `{expression}` failed: {reason}")]
    Failed { expression: String, reason: &'static str },
}

/// The variables an expression can read.
#[derive(Clone, Debug, Default)]
pub struct Scope(Vec<(&'static str, Value)>);

impl Scope {
    pub fn new(input: &Value) -> Self {
        Self(vec![("input", input.clone())])
    }

    pub fn with(mut self, name: &'static str, value: Value) -> Self {
        self.0.retain(|(existing, _)| *existing != name);
        self.0.push((name, value));
        self
    }

    pub(crate) fn input(&self) -> Value {
        let input = self.0.iter().find(|(name, _)| *name == "input");
        input.map(|(_, value)| value.clone()).unwrap_or_default()
    }
}

impl Expression {
    pub fn new(source: impl Into<String>) -> Self {
        Self(source.into())
    }

    pub fn source(&self) -> &str {
        &self.0
    }

    pub fn check(&self, variables: &[&str]) -> Result<(), ExpressionError> {
        let program = self.compile()?;
        let references = program.references();
        match references.variables().iter().find(|v| !variables.contains(v)) {
            Some(unknown) => Err(ExpressionError::Invalid(format!(
                "unknown variable `{unknown}`, expected one of: {}",
                variables.join(", ")
            ))),
            None => Ok(()),
        }
    }

    pub fn evaluate(&self, scope: &Scope) -> Result<Value, ExpressionError> {
        let program = self.compile()?;
        let failed = |reason| ExpressionError::Failed { expression: self.0.clone(), reason };
        let steps = AtomicU32::new(0);
        let exhausted = || steps.fetch_add(1, Ordering::Relaxed) >= MAX_STEPS;
        let mut context = Context::with_env(env());
        context.set_interrupt(&exhausted);
        for (name, value) in &scope.0 {
            context.add_variable_from_value(*name, to_cel(value));
        }
        let result = program.execute(&context).map_err(|e| failed(reason(&e)))?;
        to_json(&result).ok_or_else(|| failed("the result has no JSON equivalent"))
    }

    pub fn evaluate_bool(&self, scope: &Scope) -> Result<bool, ExpressionError> {
        self.evaluate(scope)?.as_bool().ok_or_else(|| ExpressionError::Failed {
            expression: self.0.clone(),
            reason: "the result is not a boolean",
        })
    }

    fn compile(&self) -> Result<Program, ExpressionError> {
        if self.0.len() > MAX_LENGTH {
            return Err(ExpressionError::Invalid(format!("longer than {MAX_LENGTH} bytes")));
        }
        if nesting(&self.0) > MAX_NESTING {
            return Err(ExpressionError::Invalid(format!("nested deeper than {MAX_NESTING}")));
        }
        env().compile(&self.0).map_err(|e| ExpressionError::Invalid(e.to_string()))
    }
}

fn env() -> Arc<Env> {
    static ENV: OnceLock<Arc<Env>> = OnceLock::new();
    Arc::clone(ENV.get_or_init(|| Arc::new(Env::stdlib())))
}

fn nesting(source: &str) -> usize {
    let mut depth = 0_usize;
    let mut deepest = 0;
    for c in source.chars() {
        match c {
            '(' | '[' | '{' | '?' | '!' | '-' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        deepest = deepest.max(depth);
    }
    deepest
}

fn reason(e: &ExecutionError) -> &'static str {
    match e {
        ExecutionError::NoSuchKey(_) => "a field does not exist",
        ExecutionError::UndeclaredReference(_) => "unknown variable or function",
        ExecutionError::NoSuchOverload(_) => "an operator does not accept these types",
        ExecutionError::DivisionByZero(_) | ExecutionError::RemainderByZero(_) => {
            "division by zero"
        }
        ExecutionError::Interrupted => "it takes too many steps",
        _ => "evaluation error",
    }
}

fn to_cel(value: &Value) -> Cel {
    match value {
        Value::Null => Cel::Null,
        Value::Bool(b) => Cel::Bool(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Cel::Int(i),
            None => Cel::Float(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => Cel::String(Arc::new(s.clone())),
        Value::Array(items) => Cel::List(Arc::new(items.iter().map(to_cel).collect())),
        Value::Object(object) => Cel::Map(CelMap {
            map: Arc::new(
                object
                    .iter()
                    .map(|(k, v)| (Key::String(Arc::new(k.clone())), to_cel(v)))
                    .collect::<HashMap<_, _>>(),
            ),
        }),
    }
}

fn to_json(value: &Cel) -> Option<Value> {
    Some(match value {
        Cel::Null => Value::Null,
        Cel::Bool(b) => Value::Bool(*b),
        Cel::Int(i) => (*i).into(),
        Cel::UInt(u) => (*u).into(),
        Cel::Float(f) => Value::Number(Number::from_f64(*f)?),
        Cel::String(s) => Value::String(s.to_string()),
        Cel::List(items) => Value::Array(items.iter().map(to_json).collect::<Option<_>>()?),
        Cel::Map(map) => {
            let mut object = Map::new();
            for (key, value) in map.map.iter() {
                let Key::String(key) = key else { return None };
                object.insert(key.to_string(), to_json(value)?);
            }
            Value::Object(object)
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn eval(source: &str, input: Value) -> Result<Value, String> {
        Expression::new(source).evaluate(&Scope::new(&input)).map_err(|e| e.to_string())
    }

    #[test]
    fn reads_fields_and_computes() {
        let input = json!({"order": {"items": [{"price": 5, "qty": 2}, {"price": 1, "qty": 3}]}});
        assert_eq!(
            eval("input.order.items.map(i, i.price * i.qty)", input.clone()).unwrap(),
            json!([10, 3])
        );
        assert_eq!(eval("input.order.items.exists(i, i.price > 4)", input).unwrap(), json!(true));
        assert_eq!(
            eval("{'a': input, 'b': 1.5}", json!("x")).unwrap(),
            json!({"a": "x", "b": 1.5})
        );
    }

    #[test]
    fn check_rejects_unknown_variables_and_syntax_errors() {
        assert!(Expression::new("input.a > 1").check(&["input"]).is_ok());
        assert!(Expression::new("inptu.a > 1").check(&["input"]).is_err());
        assert!(Expression::new("input.a >").check(&["input"]).is_err());
        assert!(Expression::new("input.items.all(i, i > 0)").check(&["input"]).is_ok());
    }

    #[test]
    fn errors_do_not_leak_values() {
        for source in ["input.password.x", "input.password + 1", "int(input.password)"] {
            let e = eval(source, json!({"password": "hunter2"})).unwrap_err();
            assert!(!e.contains("hunter2"), "{e}");
        }
    }

    #[test]
    fn expensive_and_oversized_expressions_are_stopped() {
        let input = json!((0..200).collect::<Vec<_>>());
        let nested = "input.all(a, input.all(b, input.all(c, input.all(d, a + b + c + d >= 0))))";
        assert!(eval(nested, input).unwrap_err().contains("too many steps"));
        assert!(Expression::new("a".repeat(5000)).check(&["a"]).is_err());
        assert!(Expression::new(format!("{}1{}", "(".repeat(500), ")".repeat(500)))
            .check(&[])
            .is_err());
        assert!(Expression::new(format!("{}1", "-".repeat(500))).check(&[]).is_err());
    }

    #[test]
    fn non_json_results_are_errors() {
        assert!(eval("0.0 / 0.0", json!(null)).is_err());
        assert!(eval("{1: 2}", json!(null)).is_err());
    }
}
