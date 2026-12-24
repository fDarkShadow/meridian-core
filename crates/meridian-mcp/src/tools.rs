// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use meridian_ir::PayloadSchema;
use reqwest::Method;
use serde_json::{json, Map, Value};

use crate::api::Call;

pub(crate) struct Tool {
    pub name: &'static str,
    title: &'static str,
    description: &'static str,
    /// Decides who sees the tool. The API decides who may use it (`MCP-013`).
    pub permission: &'static str,
    /// The properties of the arguments, and those that are mandatory.
    arguments: fn() -> (Value, &'static [&'static str]),
    call: fn(&Arguments) -> Call,
    /// `MCP-003`: what a person is asked before the tool runs. `None` for a tool that only reads.
    question: Option<fn(&Arguments) -> String>,
}

/// Arguments that match the schema of their tool.
pub(crate) struct Arguments(Map<String, Value>);

impl Arguments {
    fn text(&self, name: &str) -> &str {
        self.0.get(name).and_then(Value::as_str).unwrap_or_default()
    }

    fn value(&self, name: &str) -> Value {
        self.0.get(name).cloned().unwrap_or_default()
    }

    fn query(&self, names: &[&'static str]) -> Vec<(&'static str, String)> {
        let text = |value: &Value| value.as_str().map_or_else(|| value.to_string(), String::from);
        names.iter().filter_map(|name| Some((*name, text(self.0.get(*name)?)))).collect()
    }
}

fn id(description: &str) -> Value {
    json!({"type": "string", "pattern": "^[0-9a-fA-F-]{36}$", "description": description})
}

fn limit() -> Value {
    json!({"type": "integer", "minimum": 1, "maximum": 200})
}

fn execution_only() -> (Value, &'static [&'static str]) {
    (json!({"execution_id": id("The execution")}), &["execution_id"])
}

pub(crate) const TOOLS: &[Tool] = &[
    Tool {
        name: "list_workflows",
        title: "List workflows",
        description: "Lists the workflows with their current version.",
        permission: "workflow:read",
        arguments: || (json!({}), &[]),
        call: |_| Call::new(Method::GET, &["workflows"]),
        question: None,
    },
    Tool {
        name: "get_workflow",
        title: "Get a workflow",
        description:
            "Gives a workflow and its versions. Each version has the hash of its definition.",
        permission: "workflow:read",
        arguments: || (json!({"workflow_id": id("The workflow")}), &["workflow_id"]),
        call: |a| Call::new(Method::GET, &["workflows", a.text("workflow_id")]),
        question: None,
    },
    Tool {
        name: "get_definition",
        title: "Get a definition",
        description: "Gives the compiled definition of a version, by its hash.",
        permission: "workflow:read",
        arguments: || {
            let hash = json!({"type": "string", "pattern": "^[0-9a-f]{64}$"});
            (json!({ "hash": hash }), &["hash"])
        },
        call: |a| Call::new(Method::GET, &["definitions", a.text("hash")]),
        question: None,
    },
    Tool {
        name: "validate_workflow",
        title: "Validate a definition",
        description: "Compiles a definition written in Amazon States Language and says what is \
                      wrong with it. Nothing is stored.",
        permission: "workflow:read",
        arguments: || (json!({"definition": {"type": "object"}}), &["definition"]),
        call: |a| Call::new(Method::POST, &["workflows", "validate"]).body(a.value("definition")),
        question: None,
    },
    Tool {
        name: "list_node_types",
        title: "List node types",
        description: "Lists the node types that a Task can use as its Resource.",
        permission: "module:read",
        arguments: || (json!({}), &[]),
        call: |_| Call::new(Method::GET, &["node-types"]),
        question: None,
    },
    Tool {
        name: "list_executions",
        title: "List executions",
        description: "Lists the executions, the most recent first.",
        permission: "execution:read",
        arguments: || {
            let status = json!({"enum": ["running", "done", "failed", "cancelled", "killed"]});
            let before = id("The last execution of the previous page");
            let workflow = id("Only the executions of this workflow");
            let properties = json!({
                "workflow": workflow, "status": status, "before": before, "limit": limit()
            });
            (properties, &[])
        },
        call: |a| {
            Call::new(Method::GET, &["executions"])
                .query(a.query(&["workflow", "status", "before", "limit"]))
        },
        question: None,
    },
    Tool {
        name: "get_execution",
        title: "Get an execution",
        description: "Gives the status of an execution and, when it failed, its error.",
        permission: "execution:read",
        arguments: execution_only,
        call: |a| Call::new(Method::GET, &["executions", a.text("execution_id")]),
        question: None,
    },
    Tool {
        name: "list_node_runs",
        title: "List the node runs of an execution",
        description: "Lists every attempt at running every node, with its status, its times and \
                      its error. This is where to look for the cause of a failure.",
        permission: "execution:read",
        arguments: || {
            let offset = json!({"type": "integer", "minimum": 0});
            let execution = id("The execution");
            let properties = json!({"execution_id": execution, "offset": offset, "limit": limit()});
            (properties, &["execution_id"])
        },
        call: |a| {
            Call::new(Method::GET, &["executions", a.text("execution_id"), "runs"])
                .query(a.query(&["offset", "limit"]))
        },
        question: None,
    },
    Tool {
        name: "get_payloads",
        title: "Get inputs and outputs",
        description: "Gives the input and the output of an execution, or of one run of a node. \
                      They are masked or withheld unless the tenant lets agents read them.",
        permission: "execution:read",
        arguments: || {
            let count = json!({"type": "integer", "minimum": 0});
            let properties = json!({
                "execution_id": id("The execution"),
                "node": {"type": "string", "description": "The execution itself by default"},
                "iteration": count, "attempt": count
            });
            (properties, &["execution_id"])
        },
        call: |a| {
            Call::new(Method::GET, &["executions", a.text("execution_id"), "payloads"])
                .query(a.query(&["node", "iteration", "attempt"]))
        },
        question: None,
    },
    Tool {
        name: "list_waiting_signals",
        title: "List waiting approvals",
        description: "Lists the executions that wait for a person or an outside event.",
        permission: "execution:read",
        arguments: || (json!({"execution": id("Only this execution")}), &[]),
        call: |a| Call::new(Method::GET, &["signals"]).query(a.query(&["execution"])),
        question: None,
    },
    Tool {
        name: "list_triggers",
        title: "List triggers",
        description: "Lists the webhooks and the schedules that start workflows.",
        permission: "trigger:read",
        arguments: || (json!({}), &[]),
        call: |_| Call::new(Method::GET, &["triggers"]),
        question: None,
    },
    Tool {
        name: "deploy_workflow",
        title: "Deploy a workflow",
        description: "Creates a workflow, or a new version of it that becomes the current one. \
                      A person has to confirm.",
        permission: "workflow:write",
        arguments: || {
            let name = json!({"type": "string", "minLength": 1, "maxLength": 200});
            (json!({"name": name, "definition": {"type": "object"}}), &["name", "definition"])
        },
        call: |a| {
            Call::new(Method::PUT, &["workflows", a.text("name")]).body(a.value("definition"))
        },
        question: Some(|a| {
            let definition = format!("{:#}", a.value("definition"));
            format!("Deploy this as the current version of `{}`?\n\n{definition}", a.text("name"))
        }),
    },
    Tool {
        name: "start_execution",
        title: "Start an execution",
        description: "Starts a workflow with an input. A person has to confirm.",
        permission: "execution:start",
        arguments: || {
            let version = json!({"type": "integer", "minimum": 1});
            let workflow = id("The workflow");
            (json!({"workflow_id": workflow, "input": {}, "version": version}), &["workflow_id"])
        },
        call: |a| {
            let mut body = json!({"input": a.value("input")});
            if let Some(version) = a.0.get("version") {
                body["version"] = version.clone();
            }
            Call::new(Method::POST, &["workflows", a.text("workflow_id"), "executions"]).body(body)
        },
        question: Some(|a| {
            let input = format!("{:#}", a.value("input"));
            format!("Start workflow {} with this input?\n\n{input}", a.text("workflow_id"))
        }),
    },
    Tool {
        name: "replay_execution",
        title: "Replay an execution",
        description: "Starts a new execution from an old one: whole, from a state, or for the \
                      items that failed. Its side effects happen again. A person has to confirm.",
        permission: "execution:replay",
        arguments: || {
            let properties = json!({
                "execution_id": id("The execution to replay"),
                "scope": {"enum": ["full", "from", "failed_items"]},
                "node": {"type": "string", "description": "With the scope `from`: the state"}
            });
            (properties, &["execution_id", "scope"])
        },
        call: |a| {
            let mut body = json!({"scope": a.value("scope")});
            if let Some(node) = a.0.get("node") {
                body["node"] = node.clone();
            }
            Call::new(Method::POST, &["executions", a.text("execution_id"), "replay"]).body(body)
        },
        question: Some(|a| {
            let from = match a.text("node") {
                "" => String::new(),
                node => format!(" `{node}`"),
            };
            let (scope, id) = (a.text("scope"), a.text("execution_id"));
            format!("Replay execution {id} ({scope}{from})? Its side effects happen again.")
        }),
    },
    Tool {
        name: "cancel_execution",
        title: "Cancel an execution",
        description: "Stops an execution once its running nodes have ended. A person has to \
                      confirm.",
        permission: "execution:cancel",
        arguments: execution_only,
        call: |a| Call::new(Method::POST, &["executions", a.text("execution_id"), "cancel"]),
        question: Some(|a| format!("Cancel execution {}?", a.text("execution_id"))),
    },
    Tool {
        name: "kill_execution",
        title: "Kill an execution",
        description: "Stops an execution at once, in the middle of what it does. A person has to \
                      confirm.",
        permission: "execution:kill",
        arguments: || {
            let motif = json!({"type": "string", "minLength": 1, "maxLength": 500});
            let properties = json!({"execution_id": id("The execution"), "motif": motif});
            (properties, &["execution_id", "motif"])
        },
        call: |a| {
            Call::new(Method::POST, &["executions", a.text("execution_id"), "kill"])
                .body(json!({"motif": a.text("motif")}))
        },
        question: Some(|a| {
            let (id, motif) = (a.text("execution_id"), a.text("motif"));
            format!("Kill execution {id}? What its nodes are doing is cut short.\n\nMotif: {motif}")
        }),
    },
];

impl Tool {
    pub fn find(name: &str) -> Option<&'static Self> {
        TOOLS.iter().find(|tool| tool.name == name)
    }

    pub fn mutates(&self) -> bool {
        self.question.is_some()
    }

    fn schema(&self) -> Value {
        let (properties, required) = (self.arguments)();
        json!({
            "type": "object", "properties": properties, "required": required,
            "additionalProperties": false
        })
    }

    pub fn describe(&self) -> Value {
        json!({
            "name": self.name, "title": self.title, "description": self.description,
            "inputSchema": self.schema(),
            "annotations": {
                "readOnlyHint": !self.mutates(),
                "destructiveHint": self.mutates(),
                "openWorldHint": false
            }
        })
    }

    pub fn check(&self, arguments: &Value) -> Result<Arguments, String> {
        let schema = PayloadSchema::new(&self.schema()).map_err(|e| e.to_string())?;
        schema.validate(arguments).map_err(|e| e.to_string())?;
        Ok(Arguments(arguments.as_object().cloned().unwrap_or_default()))
    }

    pub fn call(&self, arguments: &Arguments) -> Call {
        (self.call)(arguments)
    }

    pub fn question(&self, arguments: &Arguments) -> Option<String> {
        self.question.map(|question| question(arguments))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `MCP-003`: what changes something asks first, and says so.
    #[test]
    fn a_tool_that_does_not_only_read_asks_a_question() {
        for tool in TOOLS {
            let reads = tool.permission.ends_with(":read");
            assert_eq!(tool.mutates(), !reads, "{}", tool.name);
            assert_eq!(tool.describe()["annotations"]["readOnlyHint"], reads);
            PayloadSchema::new(&tool.schema()).unwrap();
        }
    }

    #[test]
    fn arguments_are_checked() {
        let kill = Tool::find("kill_execution").unwrap();
        let id = "0195d5a0-0000-7000-8000-000000000000";
        assert!(kill.check(&json!({"execution_id": id, "motif": "cost"})).is_ok());
        assert!(kill.check(&json!({"execution_id": id})).is_err());
        assert!(kill.check(&json!({"execution_id": "../roles/x", "motif": "cost"})).is_err());
        assert!(kill.check(&json!({"execution_id": id, "motif": "a", "force": true})).is_err());
    }
}
