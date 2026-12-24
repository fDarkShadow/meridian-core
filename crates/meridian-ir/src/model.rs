// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::BTreeMap;

use serde::ser::SerializeMap;
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map as Object, Value};
use time::OffsetDateTime;

use crate::path::{Located, NodePath};
use crate::Expression;

pub const IR_VERSION: u32 = 1;
/// `LIFE-011`: larger collections go through a paginated sub-pipeline.
pub const MAX_MAP_ITEMS: u32 = 1000;
pub const DEFAULT_TASK_TIMEOUT_SECONDS: u32 = 60;
pub const DEFAULT_EXECUTION_TTL_SECONDS: u32 = 24 * 3600;

pub const ERROR_ALL: &str = "States.ALL";
pub const ERROR_TIMEOUT: &str = "States.Timeout";
pub const ERROR_TASK_FAILED: &str = "States.TaskFailed";
pub const ERROR_BRANCH_FAILED: &str = "States.BranchFailed";
pub const ERROR_RUNTIME: &str = "States.Runtime";
pub const ERROR_NO_CHOICE: &str = "States.NoChoiceMatched";
pub const ERROR_TOO_MANY_ITEMS: &str = "States.ItemLimitExceeded";

/// A compiled workflow. The engine executes this and nothing else (`EXE-008`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Ir {
    pub ir_version: u32,
    /// Execution TTL (`LIFE-007`).
    pub timeout_seconds: u32,
    pub start_at: String,
    pub states: BTreeMap<String, State>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Machine {
    pub start_at: String,
    pub states: BTreeMap<String, State>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub kind: Kind,
    pub shaping: Shaping,
    pub transition: Transition,
}

/// `INV-006`, `EXE-003`: the closed set of control primitives. Never extended by a plugin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "Type")]
pub enum Kind {
    Task(Task),
    Choice(Choice),
    Wait(Wait),
    Parallel(Parallel),
    Map(Map),
    Pass(Pass),
    Succeed(Succeed),
    Fail(Fail),
}

/// `EXE-005`: data is shaped at the boundary of a state, never on an edge. A template key that
/// ends in `.$` holds an expression.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Shaping {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_path: Option<Expression>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_selector: Option<Value>,
    #[serde(default, skip_serializing_if = "ResultPath::is_replace")]
    pub result_path: ResultPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<Expression>,
}

const SHAPING_KEYS: [&str; 5] =
    ["InputPath", "Parameters", "ResultSelector", "ResultPath", "OutputPath"];

/// Where a result goes: it replaces the input, is dropped (`null`), or is stored in a field of
/// the input (`"order.total"`).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ResultPath {
    #[default]
    Replace,
    Discard,
    Field(Vec<String>),
}

impl ResultPath {
    fn is_replace(&self) -> bool {
        *self == Self::Replace
    }
}

impl Serialize for ResultPath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Replace => serializer.serialize_str(""),
            Self::Discard => serializer.serialize_none(),
            Self::Field(fields) => serializer.serialize_str(&fields.join(".")),
        }
    }
}

impl<'de> Deserialize<'de> for ResultPath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Option::<String>::deserialize(deserializer)? {
            None => Ok(Self::Discard),
            Some(path) if path.is_empty() => Ok(Self::Replace),
            Some(path) => {
                let fields: Vec<String> = path.split('.').map(str::to_string).collect();
                let valid = |f: &String| {
                    !f.is_empty()
                        && f.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                };
                if fields.iter().all(valid) {
                    Ok(Self::Field(fields))
                } else {
                    Err(de::Error::custom("ResultPath must be null or field names joined by dots"))
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Transition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub end: bool,
}

const TRANSITION_KEYS: [&str; 2] = ["Next", "End"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Task {
    pub resource: Resource,
    #[serde(default = "default_task_timeout")]
    pub timeout_seconds: u32,
    /// Name of the connection whose credential the host attaches to the calls of this node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// `LIFE-014`: a cooperative cancellation lets this node run to its end.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub non_interruptible: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retry: Vec<Retrier>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catch: Vec<Catcher>,
}

fn default_task_timeout() -> u32 {
    DEFAULT_TASK_TIMEOUT_SECONDS
}

/// `DAT-013`: logical identity and version, pinned to a content hash at compile time.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Resource {
    pub name: String,
    pub version: String,
    pub hash: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Retrier {
    pub error_equals: Vec<String>,
    #[serde(default = "Retrier::default_interval")]
    pub interval_seconds: u32,
    #[serde(default = "Retrier::default_max_attempts")]
    pub max_attempts: u32,
    #[serde(default = "Retrier::default_backoff")]
    pub backoff_rate: f64,
    #[serde(default = "Retrier::default_max_delay")]
    pub max_delay_seconds: u32,
}

impl Retrier {
    fn default_interval() -> u32 {
        1
    }

    fn default_max_attempts() -> u32 {
        3
    }

    fn default_backoff() -> f64 {
        2.0
    }

    fn default_max_delay() -> u32 {
        3600
    }

    pub fn delay_seconds(&self, retries_done: u32) -> f64 {
        let exponent = i32::try_from(retries_done).unwrap_or(i32::MAX);
        let delay = f64::from(self.interval_seconds) * self.backoff_rate.powi(exponent);
        delay.min(f64::from(self.max_delay_seconds))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Catcher {
    pub error_equals: Vec<String>,
    pub next: String,
    #[serde(default, skip_serializing_if = "ResultPath::is_replace")]
    pub result_path: ResultPath,
}

pub fn error_matches(patterns: &[String], error: &str) -> bool {
    patterns.iter().any(|p| p == ERROR_ALL || p == error)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Choice {
    pub choices: Vec<ChoiceRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct ChoiceRule {
    pub condition: Expression,
    pub next: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Wait {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u32>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub until: Option<OffsetDateTime>,
    /// An expression that yields an RFC 3339 timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_path: Option<Expression>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<SignalWait>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catch: Vec<Catcher>,
}

/// `LIFE-024`: one signal unblocks one waiter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct SignalWait {
    pub timeout_seconds: u32,
    /// JSON Schema of the accepted payload.
    #[serde(default = "any_payload")]
    pub payload_shape: Value,
    /// Email addresses that receive a link to answer (`INFRA-012`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notify: Vec<String>,
    /// What the person who answers reads. It is part of the definition and never holds data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

fn any_payload() -> Value {
    Value::Object(Object::new())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Parallel {
    pub branches: Vec<Machine>,
    /// `LIFE-013`: by default every branch ends before the failure is raised.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fail_fast: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catch: Vec<Catcher>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Map {
    /// An expression that yields the list to iterate over.
    pub items: Expression,
    /// Template for the input of each item. It can read `item.value` and `item.index`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_selector: Option<Value>,
    pub item_processor: Machine,
    #[serde(default = "Map::default_concurrency")]
    pub max_concurrency: u32,
    #[serde(default = "Map::default_max_items")]
    pub max_items: u32,
    #[serde(default = "Map::default_item_timeout")]
    pub item_timeout_seconds: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fail_fast: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catch: Vec<Catcher>,
}

impl Map {
    fn default_concurrency() -> u32 {
        10
    }

    fn default_max_items() -> u32 {
        MAX_MAP_ITEMS
    }

    fn default_item_timeout() -> u32 {
        3600
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Pass {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Succeed {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct Fail {
    pub error: String,
    #[serde(default)]
    pub cause: String,
}

impl Serialize for State {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        for part in [
            serde_json::to_value(&self.kind),
            serde_json::to_value(&self.shaping),
            serde_json::to_value(&self.transition),
        ] {
            if let Value::Object(fields) = part.map_err(serde::ser::Error::custom)? {
                for (key, value) in fields {
                    map.serialize_entry(&key, &value)?;
                }
            }
        }
        map.end()
    }
}

/// Written by hand because serde cannot combine `flatten` with `deny_unknown_fields`.
impl<'de> Deserialize<'de> for State {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut fields = Object::deserialize(deserializer)?;
        let mut take = |keys: &[&str]| -> Value {
            keys.iter().filter_map(|k| fields.remove_entry(*k)).collect::<Object<_, _>>().into()
        };
        let shaping = take(&SHAPING_KEYS);
        let transition = take(&TRANSITION_KEYS);
        Ok(Self {
            shaping: serde_json::from_value(shaping).map_err(de::Error::custom)?,
            transition: serde_json::from_value(transition).map_err(de::Error::custom)?,
            kind: serde_json::from_value(Value::Object(fields)).map_err(de::Error::custom)?,
        })
    }
}

impl State {
    pub fn catchers(&self) -> &[Catcher] {
        match &self.kind {
            Kind::Task(s) => &s.catch,
            Kind::Wait(s) => &s.catch,
            Kind::Parallel(s) => &s.catch,
            Kind::Map(s) => &s.catch,
            _ => &[],
        }
    }

    pub fn retriers(&self) -> &[Retrier] {
        match &self.kind {
            Kind::Task(s) => &s.retry,
            _ => &[],
        }
    }

    /// Every state this one can lead to.
    pub fn successors(&self) -> impl Iterator<Item = &str> {
        let choices = match &self.kind {
            Kind::Choice(c) => {
                c.choices.iter().map(|r| &r.next).chain(&c.default).collect::<Vec<_>>()
            }
            _ => Vec::new(),
        };
        self.transition
            .next
            .iter()
            .chain(choices)
            .chain(self.catchers().iter().map(|c| &c.next))
            .map(String::as_str)
    }
}

impl Ir {
    pub fn locate(&self, node_id: &NodePath) -> Option<Located<'_>> {
        Located::find(self, node_id)
    }
}
