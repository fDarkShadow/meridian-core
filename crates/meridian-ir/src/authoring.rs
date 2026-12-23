// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::fmt;

use saphyr_parser::{Event, Parser, ScalarStyle, Span};
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use thiserror::Error;

const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Json,
    Yaml,
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("line {line}, column {column}: {message}")]
pub struct ParseError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

pub fn parse(source: &str, format: Format) -> Result<Value, ParseError> {
    match format {
        Format::Json => parse_json(source),
        Format::Yaml => parse_yaml(source),
    }
}

fn parse_json(source: &str) -> Result<Value, ParseError> {
    let at = |e: serde_json::Error| ParseError {
        line: e.line(),
        column: e.column(),
        message: e.to_string(),
    };
    let mut deserializer = serde_json::Deserializer::from_str(source);
    let value = UniqueKeys.deserialize(&mut deserializer).map_err(at)?;
    deserializer.end().map_err(at)?;
    Ok(value)
}

/// serde_json keeps the last of two identical keys, which would silently drop a state.
struct UniqueKeys;

impl<'de> DeserializeSeed<'de> for UniqueKeys {
    type Value = Value;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for UniqueKeys {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(UniqueKeys)? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate key `{key}`")));
            }
            object.insert(key, map.next_value_seed(UniqueKeys)?);
        }
        Ok(Value::Object(object))
    }
}

fn parse_yaml(source: &str) -> Result<Value, ParseError> {
    let mut builder = YamlBuilder { parser: Parser::new_from_str(source) };
    loop {
        match builder.next()? {
            (Event::StreamStart | Event::DocumentStart(_), _) => {}
            (Event::StreamEnd | Event::DocumentEnd, span) => {
                return Err(error(&span, "the document is empty"));
            }
            (event, span) => {
                let value = builder.value(event, &span, 0)?;
                builder.expect_end()?;
                return Ok(value);
            }
        }
    }
}

struct YamlBuilder<'a> {
    parser: Parser<'a, saphyr_parser::StrInput<'a>>,
}

impl<'a> YamlBuilder<'a> {
    fn next(&mut self) -> Result<(Event<'a>, Span), ParseError> {
        match self.parser.next() {
            Some(Ok(event)) => Ok(event),
            Some(Err(e)) => Err(ParseError {
                line: e.marker().line(),
                column: e.marker().col() + 1,
                message: e.info().to_string(),
            }),
            None => Err(ParseError {
                line: 0,
                column: 0,
                message: "unexpected end of document".to_string(),
            }),
        }
    }

    fn expect_end(&mut self) -> Result<(), ParseError> {
        loop {
            match self.next()? {
                (Event::DocumentEnd, _) => {}
                (Event::StreamEnd, _) => return Ok(()),
                (_, span) => return Err(error(&span, "only one document is allowed")),
            }
        }
    }

    fn value(&mut self, event: Event<'a>, span: &Span, depth: usize) -> Result<Value, ParseError> {
        if depth > MAX_DEPTH {
            return Err(error(span, "the document is nested too deeply"));
        }
        match event {
            Event::Alias(_) => Err(error(span, "aliases are not allowed")),
            Event::Scalar(_, _, anchor, _)
            | Event::SequenceStart(anchor, _)
            | Event::MappingStart(anchor, _)
                if anchor != 0 =>
            {
                Err(error(span, "anchors are not allowed"))
            }
            Event::Scalar(_, _, _, Some(_))
            | Event::SequenceStart(_, Some(_))
            | Event::MappingStart(_, Some(_)) => Err(error(span, "tags are not allowed")),
            Event::Scalar(text, style, ..) => scalar(&text, style, span),
            Event::SequenceStart(..) => {
                let mut items = Vec::new();
                loop {
                    match self.next()? {
                        (Event::SequenceEnd, _) => return Ok(Value::Array(items)),
                        (event, span) => items.push(self.value(event, &span, depth + 1)?),
                    }
                }
            }
            Event::MappingStart(..) => self.mapping(depth),
            _ => Err(error(span, "unexpected document structure")),
        }
    }

    fn mapping(&mut self, depth: usize) -> Result<Value, ParseError> {
        let mut object = Map::new();
        loop {
            let (event, span) = self.next()?;
            if event == Event::MappingEnd {
                return Ok(Value::Object(object));
            }
            let Value::String(key) = self.value(event, &span, depth + 1)? else {
                return Err(error(&span, "a key must be a string: quote it"));
            };
            if key == "<<" {
                return Err(error(&span, "merge keys are not allowed"));
            }
            if object.contains_key(&key) {
                return Err(error(&span, &format!("duplicate key `{key}`")));
            }
            let (event, span) = self.next()?;
            object.insert(key, self.value(event, &span, depth + 1)?);
        }
    }
}

fn error(span: &Span, message: &str) -> ParseError {
    ParseError {
        line: span.start.line(),
        column: span.start.col() + 1,
        message: message.to_string(),
    }
}

/// Accepts only the plain scalars that every YAML version reads the same way.
fn scalar(text: &str, style: ScalarStyle, span: &Span) -> Result<Value, ParseError> {
    if style != ScalarStyle::Plain {
        return Ok(Value::String(text.to_string()));
    }
    match text {
        "true" => return Ok(Value::Bool(true)),
        "false" => return Ok(Value::Bool(false)),
        "null" => return Ok(Value::Null),
        "" => return Err(error(span, "empty value: write `null` or `\"\"`")),
        _ => {}
    }
    let lower = text.to_ascii_lowercase();
    if matches!(lower.as_str(), "y" | "n" | "yes" | "no" | "on" | "off" | "true" | "false") {
        return Err(error(
            span,
            &format!("`{text}` is ambiguous: write `true` or `false`, or quote it"),
        ));
    }
    if matches!(lower.as_str(), "~" | "null") {
        return Err(error(span, &format!("`{text}` is ambiguous: write `null`, or quote it")));
    }
    if let Ok(number) = serde_json::from_str::<Number>(text) {
        return Ok(Value::Number(number));
    }
    if looks_numeric(&lower) {
        return Err(error(
            span,
            &format!("`{text}` could be read as a number or a date: quote it"),
        ));
    }
    Ok(Value::String(text.to_string()))
}

fn looks_numeric(text: &str) -> bool {
    let unsigned = text.trim_start_matches(['+', '-']);
    if let Some(digits) = unsigned.strip_prefix("0x") {
        return digits.chars().all(|c| c.is_ascii_hexdigit() || c == '_');
    }
    let numeric = |c: char| c.is_ascii_digit() || "_.:+-eotz ".contains(c);
    matches!(unsigned, ".inf" | ".nan")
        || (unsigned.trim_start_matches('.').starts_with(|c: char| c.is_ascii_digit())
            && unsigned.chars().all(numeric))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn yaml(source: &str) -> Result<Value, String> {
        parse(source, Format::Yaml).map_err(|e| e.message)
    }

    #[test]
    fn yaml_and_json_parse_to_the_same_value() {
        let json_source = r#"{"a": [1, 2.5, "x", null, true], "b": {"c": "no"}}"#;
        let yaml_source = "a: [1, 2.5, x, null, true]\nb:\n  c: \"no\"\n";
        assert_eq!(parse(json_source, Format::Json).unwrap(), yaml(yaml_source).unwrap());
    }

    #[test]
    fn norway_problem_is_rejected() {
        for word in ["no", "NO", "off", "On", "yes", "y", "N", "True", "FALSE"] {
            let message = yaml(&format!("country: {word}")).unwrap_err();
            assert!(message.contains("ambiguous"), "{word}: {message}");
        }
        assert_eq!(yaml("country: 'no'").unwrap(), json!({"country": "no"}));
    }

    #[test]
    fn implicit_coercions_are_rejected() {
        for text in ["010", "0x1F", "0o17", "1_000", "12:30:45", "2026-12-23", ".5", "+1", ".inf"] {
            assert!(yaml(&format!("v: {text}")).is_err(), "{text} was accepted");
        }
        for text in ["~", "Null", ""] {
            assert!(yaml(&format!("v: {text}")).is_err(), "{text:?} was accepted");
        }
        for text in ["1.2.3-beta", "http@1.0.0", "3 retries", "10.0.0.1/8 net"] {
            assert_eq!(yaml(&format!("v: {text}")).unwrap(), json!({"v": text}));
        }
    }

    #[test]
    fn anchors_aliases_tags_and_merge_keys_are_rejected() {
        assert_eq!(yaml("a: &x 1\nb: 2").unwrap_err(), "anchors are not allowed");
        assert_eq!(yaml("a: &x {k: 1}\nb: *x").unwrap_err(), "anchors are not allowed");
        assert_eq!(yaml("a: !!str 1").unwrap_err(), "tags are not allowed");
        assert_eq!(yaml("<<: {a: 1}").unwrap_err(), "merge keys are not allowed");
    }

    #[test]
    fn duplicate_and_non_string_keys_are_rejected() {
        assert_eq!(yaml("a: 1\na: 2").unwrap_err(), "duplicate key `a`");
        assert_eq!(yaml("1: a").unwrap_err(), "a key must be a string: quote it");
        let e = parse(r#"{"a": {"b": 1, "b": 2}}"#, Format::Json).unwrap_err();
        assert!(e.message.contains("duplicate key `b`"), "{e}");
    }

    #[test]
    fn one_complete_document_is_required() {
        assert!(yaml("").is_err());
        assert!(yaml("a: 1\n---\nb: 2").is_err());
        assert!(parse("{} {}", Format::Json).is_err());
        assert!(yaml(&"[".repeat(5000)).is_err());
    }

    #[test]
    fn errors_carry_a_position() {
        let e = parse("a: 1\nb:\n  c: no\n", Format::Yaml).unwrap_err();
        assert_eq!((e.line, e.column), (3, 6));
    }
}
