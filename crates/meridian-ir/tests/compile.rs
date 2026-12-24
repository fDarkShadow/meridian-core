// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;

use meridian_ir::{
    compile, CompileError, CompiledIr, Draft, Format, ItemRef, Kind, Macros, NodePath, NodeType,
};
use serde_json::{json, Value};

fn registry() -> HashMap<(String, String), NodeType> {
    let node =
        |hash: &str| NodeType { hash: hash.repeat(64), output_schema: json!({"type": "object"}) };
    HashMap::from([
        (("http".into(), "1".into()), node("a")),
        (("http".into(), "2".into()), node("b")),
    ])
}

fn build(definition: &Value) -> Result<CompiledIr, CompileError> {
    compile(&definition.to_string(), Format::Json, &Macros::default(), &registry())
}

fn problems(definition: &Value) -> String {
    match build(definition) {
        Err(e) => e.to_string(),
        Ok(_) => String::new(),
    }
}

fn single(state: Value) -> Value {
    json!({"StartAt": "S", "States": {"S": state}})
}

#[track_caller]
fn rejects(definition: &Value, expected: &str) {
    let found = problems(definition);
    assert!(found.contains(expected), "expected `{expected}`, got `{found}`");
}

#[test]
fn yaml_and_json_compile_to_the_same_hash() {
    let yaml = r#"
Comment: ignored by the hash
StartAt: Fetch
States:
  Fetch:
    Type: Task
    Resource: http@1
    Parameters: { url.$: input.url }
    Next: Done
  Done: { Type: Succeed }
"#;
    let json = r#"{"States": {"Done": {"Type": "Succeed"}, "Fetch": {"Next": "Done",
        "Parameters": {"url.$": "input.url"}, "Resource": "http@1", "TimeoutSeconds": 60,
        "Type": "Task"}}, "StartAt": "Fetch"}"#;
    let from = |s, f| compile(s, f, &Macros::default(), &registry()).unwrap();
    let (a, b) = (from(yaml, Format::Yaml), from(json, Format::Json));
    assert_eq!(a.hash, b.hash);
    assert_eq!(a.canonical, b.canonical);
    assert_eq!(CompiledIr::load(&a.canonical).unwrap(), a.ir);

    let changed = from(&json.replace("http@1", "http@2"), Format::Json);
    assert_ne!(a.hash, changed.hash);
}

#[test]
fn a_resource_is_pinned_to_its_hash() {
    let ir = build(&single(json!({"Type": "Task", "Resource": "http@1", "End": true}))).unwrap().ir;
    let Kind::Task(task) = &ir.states["S"].kind else { panic!("not a task") };
    assert_eq!(task.resource.hash, "a".repeat(64));

    let draft = Draft::parse(
        &single(json!({"Type": "Task", "Resource": "http@9", "End": true})).to_string(),
        Format::Json,
        &Macros::default(),
    )
    .unwrap();
    assert_eq!(draft.resources().into_iter().collect::<Vec<_>>(), [("http".into(), "9".into())]);
    assert!(draft.compile(&registry()).unwrap_err().to_string().contains("not registered"));
}

#[test]
fn control_primitives_are_a_closed_set() {
    for kind in ["Retry", "Loop", "Catch", "Timeout", "Signal", "Custom"] {
        rejects(&single(json!({"Type": kind, "End": true})), "unknown variant");
    }
    rejects(&single(json!({"Type": "Pass", "Loop": 3, "End": true})), "unknown field `Loop`");
    rejects(&single(json!({"Type": "Macro", "Macro": "Loop", "End": true})), "unknown macro");
}

#[test]
fn a_macro_cannot_smuggle_a_primitive() {
    struct Rogue;
    impl meridian_ir::Macro for Rogue {
        fn expand(
            &self,
            name: &str,
            _: &Value,
            _: &Value,
        ) -> Result<serde_json::Map<String, Value>, String> {
            Ok([(name.to_string(), json!({"Type": "Loop", "Forever": true}))].into_iter().collect())
        }
    }
    let mut macros = Macros::default();
    macros.register("Rogue", Rogue);
    let source = single(json!({"Type": "Macro", "Macro": "Rogue", "End": true})).to_string();
    let e = compile(&source, Format::Json, &macros, &registry()).unwrap_err().to_string();
    assert!(e.contains("unknown variant `Loop`"), "{e}");
}

#[test]
fn approval_macro_expands_to_primitives() {
    let definition = single(json!({
        "Type": "Macro", "Macro": "Approval", "With": {"TimeoutSeconds": 3600}, "End": true
    }));
    let ir = build(&definition).unwrap().ir;
    assert!(matches!(ir.states["S"].kind, Kind::Wait(_)));
    assert!(matches!(ir.states["S--decision"].kind, Kind::Choice(_)));
    assert!(matches!(ir.states["S--rejected"].kind, Kind::Fail(_)));
}

#[test]
fn graph_problems_carry_the_path_of_the_state() {
    rejects(
        &single(json!({"Type": "Pass", "Next": "Nope"})),
        "S: leads to an unknown state `Nope`",
    );
    rejects(&single(json!({"Type": "Pass"})), "exactly one of `Next` and `End: true`");
    rejects(
        &single(json!({"Type": "Pass", "Next": "S"})),
        "a loop must go through a Task or a Wait",
    );
    let mut unreachable = single(json!({"Type": "Succeed"}));
    unreachable["States"]["Lost"] = json!({"Type": "Succeed"});
    rejects(&unreachable, "Lost: this state is unreachable");
    let mut nested = single(json!({"Type": "Parallel", "End": true, "Branches": []}));
    nested["States"]["S"]["Branches"] = json!([single(json!({"Type": "Pass"}))]);
    rejects(&nested, "S/0/S: exactly one of");
}

#[test]
fn polling_loops_are_allowed_but_not_around_a_fan_out() {
    let polling = |body: Value| {
        json!({"StartAt": "Check", "States": {
            "Check": body,
            "Ready": {"Type": "Choice", "Default": "Pause",
                      "Choices": [{"Condition": "input.ready", "Next": "Done"}]},
            "Pause": {"Type": "Wait", "Seconds": 5, "Next": "Check"},
            "Done": {"Type": "Succeed"}
        }})
    };
    let task = json!({"Type": "Task", "Resource": "http@1", "Next": "Ready"});
    assert_eq!(problems(&polling(task)), "");
    let branch = single(json!({"Type": "Succeed"}));
    rejects(
        &polling(json!({"Type": "Parallel", "Branches": [branch], "Next": "Ready"})),
        "cannot be part of a loop",
    );
}

#[test]
fn map_is_bounded_and_cannot_nest_a_fan_out() {
    let map = |extra: Value| {
        let mut state = json!({"Type": "Map", "Items": "input.items", "End": true,
            "ItemProcessor": single(json!({"Type": "Pass", "Parameters": {"i.$": "item.index"}, "End": true}))});
        state.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        single(state)
    };
    assert_eq!(problems(&map(json!({}))), "");
    rejects(&map(json!({"MaxItems": 1001})), "`MaxItems` must be between 1 and 1000");
    rejects(&map(json!({"MaxConcurrency": 0})), "`MaxConcurrency` must be between");
    rejects(&map(json!({"ItemProcessor": map(json!({}))})), "cannot contain another Map");
}

#[test]
fn expressions_are_checked_in_context() {
    rejects(
        &single(json!({"Type": "Pass", "InputPath": "item.index", "End": true})),
        "unknown variable `item`",
    );
    rejects(
        &single(json!({"Type": "Pass", "Parameters": {"a.$": "input."}, "End": true})),
        "invalid expression",
    );
    rejects(
        &single(json!({"Type": "Choice", "Choices": [], "ResultPath": null})),
        "does not support",
    );
}

#[test]
fn modifiers_are_validated() {
    let task = |field: &str, value: Value| {
        single(json!({"Type": "Task", "Resource": "http@1", "End": true, field: value}))
    };
    rejects(&task("TimeoutSeconds", json!(0)), "`TimeoutSeconds` must be between");
    rejects(
        &task("Retry", json!([{"ErrorEquals": ["States.ALL"]}, {"ErrorEquals": ["X"]}])),
        "must be alone and last",
    );
    rejects(&task("Retry", json!([{"ErrorEquals": []}])), "`ErrorEquals` is empty");
    rejects(&single(json!({"Type": "Wait", "End": true})), "is required");
    rejects(&single(json!({"Type": "Fail", "Error": "States.Timeout"})), "reserved");
}

#[test]
fn lineage_pairs_a_run_with_its_item() {
    let inner = json!({"StartAt": "Ship", "States": {"Ship": {"Type": "Succeed"}}});
    let map = json!({"StartAt": "Each", "States": {"Each": {
        "Type": "Map", "Items": "input", "ItemProcessor": inner, "End": true}}});
    let ir = build(&single(json!({"Type": "Parallel", "Branches": [inner, map], "End": true})))
        .unwrap()
        .ir;
    let located = ir.locate(&NodePath::new("S/1/Each/Ship")).unwrap();
    assert_eq!(
        located.lineage(7),
        [
            ItemRef { node_id: NodePath::new("S"), index: 1 },
            ItemRef { node_id: NodePath::new("S/1/Each"), index: 7 }
        ]
    );
    for wrong in ["S/2/Ship", "S/1", "S/x/Ship", "S/1/Each/Nope", "Nope", ""] {
        assert!(ir.locate(&NodePath::new(wrong)).is_none(), "{wrong}");
    }
}

/// INFRA-012
#[test]
fn only_plain_addresses_are_notified() {
    let ask = |notify: Value| {
        single(json!({"Type": "Wait", "End": true,
                      "Signal": {"TimeoutSeconds": 60, "Notify": notify, "Message": "Go?"}}))
    };
    build(&ask(json!(["a@example.com", "b.c+d@mail.example.com"]))).unwrap();
    for address in ["a", "a@b", "a@example.com\r\nBcc: b@example.com", "a@x.com,b@x.com", "@x.com"]
    {
        rejects(&ask(json!([address])), "is not usable");
    }
    rejects(&ask(json!(["a@example.com", "a@example.com"])), "is not usable");
    let many: Vec<_> = (0..11).map(|i| format!("a{i}@example.com")).collect();
    rejects(&ask(json!(many)), "at most 10");
}
