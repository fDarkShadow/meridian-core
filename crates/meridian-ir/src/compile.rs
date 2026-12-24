// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use serde_json::{Map as Object, Value};
use thiserror::Error;

use crate::model::*;
use crate::shaping::expressions;
use crate::{
    canonical_json, content_hash, parse, Expression, Format, Macros, ParseError, PayloadSchema,
};

const MAX_STATES: usize = 500;
const MAX_NESTING: usize = 5;
const MAX_BRANCHES: usize = 50;
const MAX_TIMEOUT_SECONDS: u32 = 366 * 24 * 3600;
const MAX_TASK_TIMEOUT_SECONDS: u32 = 24 * 3600;
const MAX_NOTIFIED: usize = 10;
const MAX_MESSAGE: usize = 2000;
const MAX_RETRIES: u32 = 100;

/// What the registry knows about a node type. `output_schema` is mandatory (`EXE-006`).
#[derive(Clone, Debug)]
pub struct NodeType {
    pub hash: String,
    pub output_schema: Value,
}

pub trait NodeRegistry {
    fn resolve(&self, name: &str, version: &str) -> Option<NodeType>;
}

impl NodeRegistry for HashMap<(String, String), NodeType> {
    fn resolve(&self, name: &str, version: &str) -> Option<NodeType> {
        self.get(&(name.to_string(), version.to_string())).cloned()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub path: String,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CompileError {
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error("the workflow is invalid:\n{}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))]
    Invalid(Vec<Problem>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledIr {
    pub ir: Ir,
    /// The stored form, and the input of the hash.
    pub canonical: String,
    pub hash: String,
}

impl CompiledIr {
    /// Reads a stored IR back. The caller has already checked `canonical` against its hash.
    pub fn load(canonical: &str) -> Result<Ir, serde_json::Error> {
        serde_json::from_str(canonical)
    }
}

/// A parsed definition whose macros are expanded and whose resources are not resolved yet.
#[derive(Clone, Debug)]
pub struct Draft(Value);

impl Draft {
    pub fn parse(source: &str, format: Format, macros: &Macros) -> Result<Self, CompileError> {
        let mut value = parse(source, format)?;
        let mut problems = Vec::new();
        normalize_machine(&mut value, "", macros, &mut problems, 0);
        finish(Self(value), problems)
    }

    /// The `(name, version)` pairs to look up before calling [`Draft::compile`].
    pub fn resources(&self) -> BTreeSet<(String, String)> {
        let mut found = BTreeSet::new();
        visit_tasks(&self.0, &mut |task| {
            found.extend(task.get("Resource").and_then(Value::as_str).and_then(split_resource));
        });
        found
    }

    pub fn compile(mut self, registry: &dyn NodeRegistry) -> Result<CompiledIr, CompileError> {
        let mut problems = Vec::new();
        resolve_machine(&mut self.0, "", registry, &mut problems);
        if let Value::Object(root) = &mut self.0 {
            root.insert("IrVersion".into(), IR_VERSION.into());
            root.entry("TimeoutSeconds").or_insert_with(|| DEFAULT_EXECUTION_TTL_SECONDS.into());
        }
        if !problems.is_empty() {
            return Err(CompileError::Invalid(problems));
        }
        let ir: Ir = serde_json::from_value(self.0).map_err(|e| invalid("/", e.to_string()))?;
        let mut validator = Validator { problems, states: 0 };
        validator.bounded("/", "TimeoutSeconds", ir.timeout_seconds, MAX_TIMEOUT_SECONDS);
        validator.machine("", &ir.start_at, &ir.states, Context::default());
        let value = serde_json::to_value(&ir).map_err(|e| invalid("/", e.to_string()))?;
        let canonical = canonical_json(&value);
        let hash = content_hash(canonical.as_bytes());
        finish(CompiledIr { ir, canonical, hash }, validator.problems)
    }
}

pub fn compile(
    source: &str,
    format: Format,
    macros: &Macros,
    registry: &dyn NodeRegistry,
) -> Result<CompiledIr, CompileError> {
    Draft::parse(source, format, macros)?.compile(registry)
}

fn invalid(path: &str, message: String) -> CompileError {
    CompileError::Invalid(vec![Problem { path: path.to_string(), message }])
}

fn finish<T>(value: T, problems: Vec<Problem>) -> Result<T, CompileError> {
    if problems.is_empty() {
        Ok(value)
    } else {
        Err(CompileError::Invalid(problems))
    }
}

fn split_resource(resource: &str) -> Option<(String, String)> {
    let (name, version) = resource.split_once('@')?;
    (!name.is_empty() && !version.is_empty()).then(|| (name.to_string(), version.to_string()))
}

fn child_machines(state: &mut Object<String, Value>) -> Vec<(String, &mut Value)> {
    let mut children = Vec::new();
    for (key, value) in state.iter_mut() {
        match (key.as_str(), value) {
            ("Branches", Value::Array(branches)) => {
                children.extend(branches.iter_mut().enumerate().map(|(i, b)| (format!("/{i}"), b)));
            }
            ("ItemProcessor", processor) => children.push((String::new(), processor)),
            _ => {}
        }
    }
    children
}

fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_string()
    } else {
        format!("{path}/{name}")
    }
}

/// Drops comments and expands macros.
fn normalize_machine(
    machine: &mut Value,
    path: &str,
    macros: &Macros,
    problems: &mut Vec<Problem>,
    depth: usize,
) {
    if depth > MAX_NESTING {
        problems.push(Problem { path: path.into(), message: "nested too deeply".into() });
        return;
    }
    let Some(machine) = machine.as_object_mut() else { return };
    machine.remove("Comment");
    let Some(Value::Object(states)) = machine.get_mut("States") else { return };
    let mut normalized = Object::new();
    for (name, state) in std::mem::take(states) {
        let at = join(path, &name);
        let expanded = match &state {
            Value::Object(fields) if fields.get("Type") == Some(&Value::from("Macro")) => {
                match macros.expand(&name, fields) {
                    Ok(states) => states,
                    Err(message) => {
                        problems.push(Problem { path: at, message });
                        continue;
                    }
                }
            }
            _ => Object::from_iter([(name, state)]),
        };
        for (name, state) in expanded {
            if normalized.contains_key(&name) {
                let message = format!("the macro expands to `{name}`, which already exists");
                problems.push(Problem { path: at.clone(), message });
            }
            normalized.insert(name, state);
        }
    }
    for (name, state) in &mut normalized {
        if let Value::Object(fields) = state {
            fields.remove("Comment");
            for (suffix, child) in child_machines(fields) {
                let at = join(path, name) + &suffix;
                normalize_machine(child, &at, macros, problems, depth + 1);
            }
        }
    }
    *states = normalized;
}

fn visit_tasks(machine: &Value, visit: &mut dyn FnMut(&Value)) {
    let states = machine.get("States").and_then(Value::as_object);
    for state in states.into_iter().flat_map(Object::values) {
        visit(state);
        for branch in state.get("Branches").and_then(Value::as_array).into_iter().flatten() {
            visit_tasks(branch, visit);
        }
        if let Some(processor) = state.get("ItemProcessor") {
            visit_tasks(processor, visit);
        }
    }
}

/// Pins each resource to a hash, then checks the shape of each state so that a problem carries
/// the path of the state it belongs to.
fn resolve_machine(
    machine: &mut Value,
    path: &str,
    registry: &dyn NodeRegistry,
    problems: &mut Vec<Problem>,
) {
    let Some(Value::Object(states)) = machine.get_mut("States") else { return };
    for (name, state) in states {
        let at = join(path, name);
        let before = problems.len();
        if let Value::Object(fields) = state {
            for (suffix, child) in child_machines(fields) {
                resolve_machine(child, &format!("{at}{suffix}"), registry, problems);
            }
            if let Some(Value::String(resource)) = fields.get("Resource") {
                match resolve(resource, registry) {
                    Ok(resolved) => {
                        fields.insert("Resource".into(), resolved);
                    }
                    Err(message) => problems.push(Problem { path: at.clone(), message }),
                }
            } else if fields.contains_key("Resource") {
                let message = "`Resource` must be `name@version`".into();
                problems.push(Problem { path: at.clone(), message });
            }
        }
        if problems.len() == before {
            if let Err(e) = serde_json::from_value::<State>(state.clone()) {
                problems.push(Problem { path: at, message: e.to_string() });
            }
        }
    }
}

fn resolve(resource: &str, registry: &dyn NodeRegistry) -> Result<Value, String> {
    let (name, version) = split_resource(resource)
        .ok_or_else(|| format!("`{resource}` is not of the form `name@version`"))?;
    let node_type = registry
        .resolve(&name, &version)
        .ok_or_else(|| format!("node type `{resource}` is not registered"))?;
    PayloadSchema::new(&node_type.output_schema)
        .map_err(|e| format!("node type `{resource}` has no usable output schema: {e}"))?;
    serde_json::to_value(Resource { name, version, hash: node_type.hash })
        .map_err(|e| e.to_string())
}

#[derive(Clone, Copy, Default)]
struct Context {
    in_map: bool,
    depth: usize,
}

struct Validator {
    problems: Vec<Problem>,
    states: usize,
}

impl Validator {
    fn problem(&mut self, path: &str, message: impl Into<String>) {
        self.problems.push(Problem { path: path.to_string(), message: message.into() });
    }

    fn bounded(&mut self, path: &str, field: &str, value: u32, max: u32) {
        if value == 0 || value > max {
            self.problem(path, format!("`{field}` must be between 1 and {max}"));
        }
    }

    fn machine(
        &mut self,
        path: &str,
        start_at: &str,
        states: &BTreeMap<String, State>,
        context: Context,
    ) {
        let here = if path.is_empty() { "/" } else { path };
        self.states += states.len();
        if self.states > MAX_STATES {
            self.problem(here, format!("a workflow has at most {MAX_STATES} states"));
            return;
        }
        if !states.contains_key(start_at) {
            self.problem(here, format!("`StartAt` names an unknown state `{start_at}`"));
        }
        for (name, state) in states {
            let at = join(path, name);
            if !valid_name(name) {
                self.problem(&at, "a state name has 1 to 80 letters, digits, spaces, `_` or `-`");
            }
            for next in state.successors().filter(|n| !states.contains_key(*n)) {
                self.problem(&at, format!("leads to an unknown state `{next}`"));
            }
            self.state(&at, state, context);
        }
        self.graph(path, start_at, states);
    }

    fn state(&mut self, at: &str, state: &State, context: Context) {
        let mut variables = vec!["input", "execution"];
        if context.in_map {
            variables.push("item");
        }
        self.transition(at, state);
        self.shaping(at, state, &variables);
        match &state.kind {
            Kind::Task(task) => {
                self.bounded(at, "TimeoutSeconds", task.timeout_seconds, MAX_TASK_TIMEOUT_SECONDS);
                self.retriers(at, &task.retry);
            }
            Kind::Choice(choice) => {
                if choice.choices.is_empty() {
                    self.problem(at, "`Choices` is empty");
                }
                for rule in &choice.choices {
                    self.expression(at, &rule.condition, &variables);
                }
            }
            Kind::Wait(wait) => self.wait(at, wait, &variables),
            Kind::Parallel(parallel) => {
                if parallel.branches.is_empty() || parallel.branches.len() > MAX_BRANCHES {
                    self.problem(at, format!("a Parallel has 1 to {MAX_BRANCHES} branches"));
                }
                for (i, branch) in parallel.branches.iter().enumerate() {
                    self.nested(&format!("{at}/{i}"), at, branch, context, context.in_map);
                }
            }
            Kind::Map(map) => {
                self.expression(at, &map.items, &variables);
                if let Some(selector) = &map.item_selector {
                    let mut variables = variables.clone();
                    variables.push("item");
                    self.template(at, selector, &variables);
                }
                self.bounded(at, "MaxItems", map.max_items, MAX_MAP_ITEMS);
                self.bounded(at, "MaxConcurrency", map.max_concurrency, MAX_MAP_ITEMS);
                self.bounded(
                    at,
                    "ItemTimeoutSeconds",
                    map.item_timeout_seconds,
                    MAX_TASK_TIMEOUT_SECONDS,
                );
                self.nested(at, at, &map.item_processor, context, true);
            }
            Kind::Pass(_) | Kind::Succeed(_) => {}
            Kind::Fail(fail) => {
                if fail.error.is_empty() || fail.error.starts_with("States.") {
                    self.problem(at, "`Error` must be a name outside the reserved `States.` space");
                }
            }
        }
        self.catchers(at, state.catchers());
    }

    fn nested(&mut self, path: &str, at: &str, machine: &Machine, context: Context, in_map: bool) {
        // A node-run has one iteration_index, so a fan-out inside an item has no identity left.
        if context.in_map {
            self.problem(at, "a Map item cannot contain another Map or Parallel");
            return;
        }
        if context.depth >= MAX_NESTING {
            self.problem(at, "nested too deeply");
            return;
        }
        let context = Context { in_map, depth: context.depth + 1 };
        self.machine(path, &machine.start_at, &machine.states, context);
    }

    fn transition(&mut self, at: &str, state: &State) {
        let Transition { next, end } = &state.transition;
        let expects_one = !matches!(state.kind, Kind::Choice(_) | Kind::Succeed(_) | Kind::Fail(_));
        if expects_one && next.is_some() == *end {
            self.problem(at, "exactly one of `Next` and `End: true` is required");
        }
        if !expects_one && (next.is_some() || *end) {
            self.problem(at, "this state type takes neither `Next` nor `End`");
        }
    }

    fn shaping(&mut self, at: &str, state: &State, variables: &[&str]) {
        let shaping = &state.shaping;
        let (parameters, result, io) = match &state.kind {
            Kind::Task(_) => (true, true, true),
            Kind::Pass(_) => (true, true, true),
            Kind::Parallel(_) | Kind::Map(_) => (true, true, true),
            Kind::Wait(w) => (false, w.signal.is_some(), true),
            Kind::Choice(_) | Kind::Succeed(_) => (false, false, true),
            Kind::Fail(_) => (false, false, false),
        };
        let has_result =
            shaping.result_selector.is_some() || shaping.result_path != ResultPath::Replace;
        let has_io = shaping.input_path.is_some() || shaping.output_path.is_some();
        if (shaping.parameters.is_some() && !parameters)
            || (has_result && !result)
            || (has_io && !io)
        {
            self.problem(at, "this state type does not support all of its shaping fields");
        }
        let with = |name| [variables, &[name]].concat();
        if let Some(path) = &shaping.input_path {
            self.expression(at, path, variables);
        }
        if let Some(template) = &shaping.parameters {
            self.template(at, template, variables);
        }
        if let Some(template) = &shaping.result_selector {
            self.template(at, template, &with("result"));
        }
        if let Some(path) = &shaping.output_path {
            self.expression(at, path, &with("output"));
        }
    }

    fn expression(&mut self, at: &str, expression: &Expression, variables: &[&str]) {
        if let Err(e) = expression.check(variables) {
            self.problem(at, format!("`{}`: {e}", expression.source()));
        }
    }

    fn template(&mut self, at: &str, template: &Value, variables: &[&str]) {
        match expressions(template) {
            Ok(found) => found.iter().for_each(|e| self.expression(at, e, variables)),
            Err(message) => self.problem(at, message),
        }
    }

    fn wait(&mut self, at: &str, wait: &Wait, variables: &[&str]) {
        let modes = [
            wait.seconds.is_some(),
            wait.until.is_some(),
            wait.until_path.is_some(),
            wait.signal.is_some(),
        ];
        if modes.iter().filter(|set| **set).count() != 1 {
            self.problem(at, "one of `Seconds`, `Until`, `UntilPath` and `Signal` is required");
        }
        if let Some(path) = &wait.until_path {
            self.expression(at, path, variables);
        }
        if let Some(seconds) = wait.seconds {
            self.bounded(at, "Seconds", seconds, MAX_TIMEOUT_SECONDS);
        }
        match &wait.signal {
            Some(signal) => {
                self.bounded(at, "TimeoutSeconds", signal.timeout_seconds, MAX_TIMEOUT_SECONDS);
                if let Err(e) = PayloadSchema::new(&signal.payload_shape) {
                    self.problem(at, format!("`PayloadShape`: {e}"));
                }
                if signal.notify.len() > MAX_NOTIFIED {
                    self.problem(at, format!("`Notify` has at most {MAX_NOTIFIED} addresses"));
                }
                for (i, address) in signal.notify.iter().enumerate() {
                    if !is_email(address) || signal.notify[..i].contains(address) {
                        self.problem(at, format!("`Notify`: `{address}` is not usable"));
                    }
                }
                if signal.message.as_ref().is_some_and(|m| m.chars().count() > MAX_MESSAGE) {
                    self.problem(at, format!("`Message` has at most {MAX_MESSAGE} characters"));
                }
            }
            None if !wait.catch.is_empty() => {
                self.problem(at, "`Catch` applies to a Wait on a signal only");
            }
            None => {}
        }
    }

    fn retriers(&mut self, at: &str, retriers: &[Retrier]) {
        self.error_lists(at, "Retry", retriers.iter().map(|r| r.error_equals.as_slice()));
        for retrier in retriers {
            if retrier.max_attempts > MAX_RETRIES {
                self.problem(at, format!("`MaxAttempts` is at most {MAX_RETRIES}"));
            }
            self.bounded(at, "IntervalSeconds", retrier.interval_seconds, MAX_TASK_TIMEOUT_SECONDS);
            self.bounded(
                at,
                "MaxDelaySeconds",
                retrier.max_delay_seconds,
                MAX_TASK_TIMEOUT_SECONDS,
            );
            if !(1.0..=100.0).contains(&retrier.backoff_rate) {
                self.problem(at, "`BackoffRate` must be between 1 and 100");
            }
        }
    }

    fn catchers(&mut self, at: &str, catchers: &[Catcher]) {
        self.error_lists(at, "Catch", catchers.iter().map(|c| c.error_equals.as_slice()));
    }

    fn error_lists<'a>(
        &mut self,
        at: &str,
        field: &str,
        lists: impl ExactSizeIterator<Item = &'a [String]>,
    ) {
        let last = lists.len().saturating_sub(1);
        for (i, errors) in lists.enumerate() {
            if errors.is_empty() {
                self.problem(at, format!("`{field}`: `ErrorEquals` is empty"));
            }
            if errors.iter().any(|e| e == ERROR_ALL) && (errors.len() > 1 || i != last) {
                self.problem(at, format!("`{field}`: `{ERROR_ALL}` must be alone and last"));
            }
        }
    }

    /// Every state is reachable. A loop is allowed when it goes through a state that hands
    /// control back to the engine, and not through a fan-out: `map_state` holds one round.
    fn graph(&mut self, path: &str, start_at: &str, states: &BTreeMap<String, State>) {
        let reachable = closure(states, start_at, |_| true);
        for name in states.keys() {
            if name != start_at && !reachable.contains(name.as_str()) {
                self.problem(&join(path, name), "this state is unreachable");
            }
            if closure(states, name, |_| true).contains(name.as_str())
                && matches!(states[name].kind, Kind::Map(_) | Kind::Parallel(_))
            {
                self.problem(&join(path, name), "a Map or Parallel cannot be part of a loop");
            }
            let instant = |s: &State| !matches!(s.kind, Kind::Task(_) | Kind::Wait(_));
            if instant(&states[name]) && closure(states, name, instant).contains(name.as_str()) {
                self.problem(&join(path, name), "a loop must go through a Task or a Wait");
            }
        }
    }
}

/// The states reachable from `from` in one step or more, through states that pass `through`.
fn closure<'a>(
    states: &'a BTreeMap<String, State>,
    from: &str,
    through: impl Fn(&State) -> bool,
) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut queue: Vec<&str> = states.get(from).into_iter().flat_map(State::successors).collect();
    while let Some(name) = queue.pop() {
        if let Some((name, state)) = states.get_key_value(name) {
            if seen.insert(name.as_str()) && through(state) {
                queue.extend(state.successors());
            }
        }
    }
    seen
}

fn valid_name(name: &str) -> bool {
    let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-');
    (1..=80).contains(&name.len()) && name.chars().all(valid)
}
/// Close enough to refuse what is not an address, or what would add a header or a recipient.
fn is_email(address: &str) -> bool {
    let plain = |c: char| c.is_ascii_graphic() && !"()<>[]:;@\\,\"".contains(c);
    address.len() <= 254
        && address.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && local.chars().all(plain)
                && domain.chars().all(plain)
        })
}
