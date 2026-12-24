// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::BTreeSet;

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

/// The names of the fields that a schema marks as sensitive, at any depth. `None` when it marks
/// something that has no name, such as the items of a list.
pub fn sensitive_names(schema: &Value) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let sensitive = |schema: &Value| schema.get("sensitive") == Some(&Value::Bool(true));
    match schema {
        Value::Object(fields) => {
            if sensitive(schema) {
                return None;
            }
            for (keyword, value) in fields {
                match value {
                    Value::Object(properties) if keyword == "properties" => {
                        for (name, property) in properties {
                            if sensitive(property) {
                                names.insert(name.clone());
                            } else {
                                names.append(&mut sensitive_names(property)?);
                            }
                        }
                    }
                    _ => names.append(&mut sensitive_names(value)?),
                }
            }
        }
        Value::Array(schemas) => {
            for schema in schemas {
                names.append(&mut sensitive_names(schema)?);
            }
        }
        _ => {}
    }
    Some(names)
}

/// Masks the fields that have one of these names, wherever they are.
pub fn mask_fields(names: &BTreeSet<String>, value: &Value) -> Value {
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(name, field)| {
                let masked = match names.contains(name) {
                    true => Value::String(REDACTED.to_string()),
                    false => mask_fields(names, field),
                };
                (name.clone(), masked)
            })
            .collect(),
        Value::Array(items) => items.iter().map(|item| mask_fields(names, item)).collect(),
        other => other.clone(),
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
        let names = sensitive_names(&schema).unwrap();
        assert_eq!(names.iter().collect::<Vec<_>>(), ["email", "number", "ssn"]);
        let moved = json!({"customer": {"ssn": "123"}, "list": [{"email": 1, "city": "Lyon"}]});
        let masked = json!({
            "customer": {"ssn": REDACTED}, "list": [{"email": REDACTED, "city": "Lyon"}]
        });
        assert_eq!(mask_fields(&names, &moved), masked);
    }

    #[test]
    fn a_sensitive_value_without_a_name_cannot_be_followed() {
        assert_eq!(sensitive_names(&json!({"sensitive": true})), None);
        let items = json!({"properties": {"cards": {"items": {"sensitive": true}}}});
        assert_eq!(sensitive_names(&items), None);
        // A property can be called `sensitive`.
        let field = json!({"properties": {"sensitive": {"type": "boolean"}}});
        assert_eq!(sensitive_names(&field), Some(BTreeSet::new()));
    }
}
