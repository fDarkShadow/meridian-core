// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use serde_json::{Map, Value};

use crate::{ExpressionError, ResultPath, Scope, Shaping};

/// `InputPath` then `Parameters`.
pub fn effective_input(shaping: &Shaping, scope: &Scope) -> Result<Value, ExpressionError> {
    let input = match &shaping.input_path {
        Some(path) => path.evaluate(scope)?,
        None => scope.input(),
    };
    match &shaping.parameters {
        Some(template) => render(template, &scope.clone().with("input", input)),
        None => Ok(input),
    }
}

/// `ResultSelector`, `ResultPath` then `OutputPath`. `scope` holds the raw input of the state.
pub fn output(shaping: &Shaping, scope: &Scope, result: Value) -> Result<Value, ExpressionError> {
    let result = match &shaping.result_selector {
        Some(template) => render(template, &scope.clone().with("result", result))?,
        None => result,
    };
    let output = apply_result(&shaping.result_path, scope.input(), result);
    match &shaping.output_path {
        Some(path) => path.evaluate(&scope.clone().with("output", output)),
        None => Ok(output),
    }
}

pub fn apply_result(path: &ResultPath, input: Value, result: Value) -> Value {
    match path {
        ResultPath::Replace => result,
        ResultPath::Discard => input,
        ResultPath::Field(fields) => {
            let mut root = input;
            let mut slot = &mut root;
            for field in fields {
                if !slot.is_object() {
                    *slot = Value::Object(Map::new());
                }
                slot = &mut slot[field.as_str()];
            }
            *slot = result;
            root
        }
    }
}

/// Replaces `"key.$": "expression"` by `"key": value`, at any depth.
pub(crate) fn render(template: &Value, scope: &Scope) -> Result<Value, ExpressionError> {
    Ok(match template {
        Value::Object(fields) => {
            let mut object = Map::new();
            for (key, value) in fields {
                match (key.strip_suffix(".$"), value) {
                    (Some(name), Value::String(source)) => {
                        let value = crate::Expression::new(source.as_str()).evaluate(scope)?;
                        object.insert(name.to_string(), value);
                    }
                    (Some(_), _) => {
                        return Err(ExpressionError::Invalid(format!("`{key}` must be a string")));
                    }
                    (None, value) => {
                        object.insert(key.clone(), render(value, scope)?);
                    }
                }
            }
            Value::Object(object)
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(|i| render(i, scope)).collect::<Result<_, _>>()?)
        }
        leaf => leaf.clone(),
    })
}

/// Every expression of a template, for validation.
pub(crate) fn expressions(template: &Value) -> Result<Vec<crate::Expression>, String> {
    let mut found = Vec::new();
    match template {
        Value::Object(fields) => {
            for (key, value) in fields {
                match (key.strip_suffix(".$"), value) {
                    (Some(name), Value::String(source)) => {
                        if fields.contains_key(name) {
                            return Err(format!("both `{name}` and `{key}` are set"));
                        }
                        found.push(crate::Expression::new(source.as_str()));
                    }
                    (Some(_), _) => return Err(format!("`{key}` must be a string")),
                    (None, value) => found.extend(expressions(value)?),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                found.extend(expressions(item)?);
            }
        }
        _ => {}
    }
    Ok(found)
}

/// Renders the input of one `Map` item.
pub fn item_input(
    selector: Option<&Value>,
    scope: &Scope,
    index: u32,
    value: Value,
) -> Result<Value, ExpressionError> {
    match selector {
        Some(template) => {
            let item = serde_json::json!({ "index": index, "value": value });
            render(template, &scope.clone().with("item", item))
        }
        None => Ok(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shaping(value: Value) -> Shaping {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn operators_apply_in_asl_order() {
        let shaping = shaping(json!({
            "InputPath": "input.order",
            "Parameters": {"id.$": "input.id", "static": true, "nested": [{"twice.$": "input.n * 2"}]},
            "ResultSelector": {"status.$": "result.code"},
            "ResultPath": "shipping.last",
            "OutputPath": "output.shipping"
        }));
        let scope = Scope::new(&json!({"order": {"id": 7, "n": 4}, "shipping": {"first": 1}}));
        assert_eq!(
            effective_input(&shaping, &scope).unwrap(),
            json!({"id": 7, "static": true, "nested": [{"twice": 8}]})
        );
        assert_eq!(
            output(&shaping, &scope, json!({"code": "ok", "noise": 1})).unwrap(),
            json!({"first": 1, "last": {"status": "ok"}})
        );
    }

    #[test]
    fn result_path_replaces_discards_or_stores() {
        let result = |path: Value| {
            let shaping = shaping(json!({"ResultPath": path}));
            output(&shaping, &Scope::new(&json!({"a": 1})), json!("r")).unwrap()
        };
        assert_eq!(result(json!("")), json!("r"));
        assert_eq!(result(json!(null)), json!({"a": 1}));
        assert_eq!(result(json!("a.b")), json!({"a": {"b": "r"}}));
    }

    #[test]
    fn item_selector_reads_the_item_and_the_input() {
        let scope = Scope::new(&json!({"tenant": "t"}));
        let selector = json!({"n.$": "item.value + item.index", "tenant.$": "input.tenant"});
        assert_eq!(
            item_input(Some(&selector), &scope, 2, json!(40)).unwrap(),
            json!({"n": 42, "tenant": "t"})
        );
    }
}
