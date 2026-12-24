// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::BTreeMap;

use serde_json::{json, Map as Object, Value};

/// Extends the authoring format, never the primitives (`INV-006`): the output of a macro is
/// validated like handwritten states, so it cannot contain anything else.
pub trait Macro: Send + Sync {
    /// Returns the states that replace the macro state `name`. One of them must be `name`.
    /// `transition` holds the `Next` or `End` of the macro state.
    fn expand(
        &self,
        name: &str,
        with: &Value,
        transition: &Value,
    ) -> Result<Object<String, Value>, String>;
}

pub struct Macros(BTreeMap<String, Box<dyn Macro>>);

impl Default for Macros {
    fn default() -> Self {
        let mut macros = Self(BTreeMap::new());
        macros.register("Approval", Approval);
        macros
    }
}

impl Macros {
    pub fn register(&mut self, name: impl Into<String>, expansion: impl Macro + 'static) {
        self.0.insert(name.into(), Box::new(expansion));
    }

    /// Expands `{"Type": "Macro", "Macro": <name>, "With": {…}, "Next" | "End": …}`.
    pub(crate) fn expand(
        &self,
        name: &str,
        state: &Object<String, Value>,
    ) -> Result<Object<String, Value>, String> {
        let known = ["Type", "Macro", "With", "Next", "End", "Comment"];
        if let Some(unknown) = state.keys().find(|k| !known.contains(&k.as_str())) {
            return Err(format!("unknown field `{unknown}`"));
        }
        let id = state.get("Macro").and_then(Value::as_str).ok_or("`Macro` is missing")?;
        let expansion = self.0.get(id).ok_or_else(|| format!("unknown macro `{id}`"))?;
        let transition: Object<_, _> = ["Next", "End"]
            .into_iter()
            .filter_map(|k| Some((k.to_string(), state.get(k)?.clone())))
            .collect();
        let with = state.get("With").cloned().unwrap_or_else(|| json!({}));
        let states = expansion.expand(name, &with, &Value::Object(transition))?;
        if !states.contains_key(name) {
            return Err(format!("macro `{id}` does not define `{name}`"));
        }
        Ok(states)
    }
}

/// Waits for a human decision, then continues or fails with `Approval.Rejected`.
struct Approval;

impl Macro for Approval {
    fn expand(
        &self,
        name: &str,
        with: &Value,
        transition: &Value,
    ) -> Result<Object<String, Value>, String> {
        let timeout = with.get("TimeoutSeconds").ok_or("`With.TimeoutSeconds` is missing")?;
        let decision = format!("{name}--decision");
        let rejected = format!("{name}--rejected");
        let approved = format!("{name}--approved");
        let mut signal = json!({
            "TimeoutSeconds": timeout,
            "PayloadShape": {
                "type": "object",
                "properties": {
                    "approved": {"type": "boolean"},
                    "comment": {"type": "string", "maxLength": 2000}
                },
                "required": ["approved"],
                "additionalProperties": false
            }
        });
        for field in ["Notify", "Message"] {
            if let Some(value) = with.get(field) {
                signal[field] = value.clone();
            }
        }
        let mut states = Object::new();
        let next = match transition.get("Next").and_then(Value::as_str) {
            Some(next) => next.to_string(),
            None => {
                states.insert(approved.clone(), json!({"Type": "Succeed"}));
                approved
            }
        };
        states.insert(
            name.to_string(),
            json!({
                "Type": "Wait",
                "Signal": signal,
                "ResultPath": "approval",
                "Next": decision
            }),
        );
        states.insert(
            decision,
            json!({
                "Type": "Choice",
                "Choices": [{"Condition": "input.approval.approved", "Next": next}],
                "Default": rejected
            }),
        );
        states.insert(
            rejected,
            json!({"Type": "Fail", "Error": "Approval.Rejected", "Cause": "the request was rejected"}),
        );
        Ok(states)
    }
}
