// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use serde_json::Value;
use thiserror::Error;

pub const REDACTED: &str = "[REDACTED]";

/// A JSON Schema that data must match: a node's output, or the payload of a signal.
#[derive(Debug)]
pub struct PayloadSchema(jsonschema::Validator);

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum SchemaError {
    #[error("invalid JSON Schema: {0}")]
    Invalid(String),
    /// Names the locations only: the values can be sensitive.
    #[error("the value does not match the schema at: {}", .0.join(", "))]
    Mismatch(Vec<String>),
}

impl PayloadSchema {
    pub fn new(schema: &Value) -> Result<Self, SchemaError> {
        if !schema.is_object() {
            return Err(SchemaError::Invalid("it must be an object".to_string()));
        }
        jsonschema::validator_for(schema)
            .map(Self)
            .map_err(|e| SchemaError::Invalid(e.masked().to_string()))
    }

    pub fn validate(&self, value: &Value) -> Result<(), SchemaError> {
        let locations: Vec<String> = self
            .0
            .iter_errors(value)
            .take(10)
            .map(|e| match e.instance_path().to_string() {
                root if root.is_empty() => "/".to_string(),
                path => path,
            })
            .collect();
        if locations.is_empty() {
            Ok(())
        } else {
            Err(SchemaError::Mismatch(locations))
        }
    }
}

/// Replaces every field that the schema marks `sensitive: true` (`SEC-009`).
pub fn redact(schema: &Value, value: &Value) -> Value {
    if schema.get("sensitive") == Some(&Value::Bool(true)) {
        return Value::String(REDACTED.to_string());
    }
    let mut result = value.clone();
    match &mut result {
        Value::Object(object) => {
            let properties = schema.get("properties");
            let additional = schema.get("additionalProperties");
            for (key, field) in object.iter_mut() {
                let declared = properties.and_then(|p| p.get(key)).or(additional);
                if let Some(declared) = declared {
                    *field = redact(declared, field);
                }
            }
        }
        Value::Array(items) => {
            if let Some(declared) = schema.get("items") {
                for item in items {
                    *item = redact(declared, item);
                }
            }
        }
        _ => {}
    }
    // Alternatives are redacted by all of them: redacting too much is the safe side.
    for combinator in ["allOf", "anyOf", "oneOf"] {
        for branch in schema.get(combinator).and_then(Value::as_array).into_iter().flatten() {
            result = redact(branch, &result);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mismatches_name_locations_not_values() {
        let schema = PayloadSchema::new(&json!({
            "type": "object",
            "properties": {"age": {"type": "integer"}},
            "required": ["age"]
        }))
        .unwrap();
        assert!(schema.validate(&json!({"age": 3})).is_ok());
        let e = schema.validate(&json!({"age": "hunter2"})).unwrap_err().to_string();
        assert!(e.contains("/age") && !e.contains("hunter2"), "{e}");
    }

    #[test]
    fn invalid_schemas_are_rejected() {
        assert!(PayloadSchema::new(&json!({"type": "nonsense"})).is_err());
        assert!(PayloadSchema::new(&json!("string")).is_err());
    }

    #[test]
    fn sensitive_fields_are_redacted_at_any_depth() {
        let schema = json!({
            "properties": {
                "name": {"type": "string"},
                "ssn": {"type": "string", "sensitive": true},
                "cards": {"items": {"properties": {"number": {"sensitive": true}}}}
            },
            "anyOf": [{"properties": {"email": {"sensitive": true}}}]
        });
        let value = json!({
            "name": "Ada", "ssn": "123", "email": "a@b.c",
            "cards": [{"number": "4242", "brand": "visa"}]
        });
        assert_eq!(
            redact(&schema, &value),
            json!({
                "name": "Ada", "ssn": REDACTED, "email": REDACTED,
                "cards": [{"number": REDACTED, "brand": "visa"}]
            })
        );
    }
}
