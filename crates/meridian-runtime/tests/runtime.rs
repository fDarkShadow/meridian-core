#![allow(clippy::unwrap_used)]
// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use futures::FutureExt;
use meridian_runtime::{
    Capabilities, Capability, Ended, Host, HttpError, HttpRequest, HttpResponse, Interrupter,
    Invocation, Limits, LogLevel, Module, Runtime, Stop,
};
use serde_json::{json, Value};

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());
static NODE: LazyLock<Module> = LazyLock::new(|| {
    let http = Capabilities::from([Capability::Http]);
    RUNTIME.load(&meridian_testkit::node("testing"), &http).unwrap()
});

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<String>>>);

impl Recorder {
    fn push(&self, event: impl Into<String>) {
        self.0.lock().unwrap().push(event.into());
    }

    fn events(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

struct TestHost(Recorder);

impl Host for TestHost {
    fn log(&mut self, _level: LogLevel, message: String) {
        self.0.push(message);
    }

    fn has_credential(&self) -> bool {
        true
    }

    fn send(&mut self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, HttpError>> {
        async move {
            self.0.push(format!("{} credential={}", request.url, request.with_credential));
            if request.url == "slow" {
                std::future::pending::<()>().await;
            }
            Ok(HttpResponse { status: 200, headers: vec![], body: b"hi".to_vec() })
        }
        .boxed()
    }
}

impl Drop for TestHost {
    fn drop(&mut self) {
        self.0.push("closed");
    }
}

async fn run_with(input: Value, limits: Limits, stop: Option<(u64, Stop)>) -> (Ended, Recorder) {
    let recorder = Recorder::default();
    let (interrupter, interrupt) = Interrupter::new();
    if let Some((after, stop)) = stop {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(after)).await;
            interrupter.stop(stop);
        });
    }
    let invocation =
        Invocation { input: &input, limits: &limits, idempotency_key: "key-1".into(), interrupt };
    let ended = RUNTIME.run(&NODE, invocation, Box::new(TestHost(recorder.clone()))).await;
    // PROTO-008: on every path, the host side is closed when the outcome is known.
    assert_eq!(recorder.events().last().map(String::as_str), Some("closed"));
    (ended, recorder)
}

async fn run(input: Value) -> Ended {
    run_with(input, Limits::default(), None).await.0
}

fn short() -> Limits {
    Limits { timeout: Duration::from_millis(200), ..Limits::default() }
}

fn error(ended: Ended) -> String {
    match ended {
        Ended::Failure { error, .. } => error,
        other => panic!("not a failure: {other:?}"),
    }
}

#[tokio::test]
async fn a_node_returns_json_or_a_named_error() {
    assert_eq!(run(json!({"a": [1, "é"]})).await, Ended::Success(json!({"a": [1, "é"]})));
    let failure = Ended::Failure { error: "Card.Declined".into(), cause: "no funds".into() };
    assert_eq!(run(json!({"do": "fail"})).await, failure);
    assert_eq!(run(json!({"do": "key"})).await, Ended::Success(json!("key-1")));
    assert_eq!(error(run(json!({"do": "not-json"})).await), "States.TaskFailed");
    let limits = Limits { output_bytes: 4, ..Limits::default() };
    assert_eq!(error(run_with(json!("12345"), limits, None).await.0), "States.TaskFailed");
}

/// PROTO-006, INV-008: a single thread runs an infinite loop and still does other work.
#[tokio::test(flavor = "current_thread")]
async fn an_infinite_loop_is_interrupted_at_its_timeout() {
    LazyLock::force(&NODE);
    let started = Instant::now();
    let looping = run_with(json!({"do": "loop"}), short(), None);
    let other = async {
        let ended = run(json!("other")).await;
        (ended, started.elapsed())
    };
    let ((ended, _), (other, other_took)) = tokio::join!(looping, other);
    assert_eq!(error(ended), "States.Timeout");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(other, Ended::Success(json!("other")));
    assert!(other_took < Duration::from_millis(190), "it did not wait for the loop");
}

/// LIFE-015
#[tokio::test]
async fn a_hard_stop_interrupts_code_and_host_calls() {
    LazyLock::force(&NODE);
    for input in [json!({"do": "loop"}), json!({"do": "http", "url": "slow"})] {
        let started = Instant::now();
        let (ended, _) = run_with(input, Limits::default(), Some((50, Stop::Hard))).await;
        assert_eq!(ended, Ended::Interrupted);
        assert!(started.elapsed() < Duration::from_secs(2));
    }
    let (ended, _) = run_with(json!({"do": "http", "url": "slow"}), short(), None).await;
    assert_eq!(error(ended), "States.Timeout");
}

/// LIFE-014
#[tokio::test]
async fn a_cooperative_stop_is_left_to_the_node() {
    let stop = Some((50, Stop::Cooperative));
    let (ended, _) = run_with(json!({"do": "until-cancelled"}), Limits::default(), stop).await;
    assert_eq!(ended, Ended::Cancelled);
    let (ended, _) = run_with(json!({"do": "loop"}), short(), Some((1, Stop::Cooperative))).await;
    assert_eq!(error(ended), "States.Timeout", "a node that never checks is not forced");
}

/// PROTO-007
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crash_stays_in_its_instance() {
    let limits = Limits { memory_bytes: 16 << 20, ..Limits::default() };
    let (panicked, exhausted, healthy) = tokio::join!(
        run(json!({"do": "panic"})),
        run_with(json!({"do": "allocate"}), limits, None),
        run(json!("fine")),
    );
    assert_eq!(error(panicked), "States.TaskFailed");
    assert_eq!(error(exhausted.0), "Node.OutOfMemory");
    assert_eq!(healthy, Ended::Success(json!("fine")));
}

/// PROTO-010
#[tokio::test]
async fn a_call_goes_through_the_host() {
    let call = json!({"do": "http", "url": "https://a.test"});
    let (ended, recorder) = run_with(call, Limits::default(), None).await;
    assert_eq!(ended, Ended::Success(json!({"status": 200, "body": "hi"})));
    assert_eq!(recorder.events(), ["https://a.test credential=true", "closed"]);
}

#[tokio::test]
async fn logs_are_bounded() {
    let limits = Limits { log_lines: 3, log_line_bytes: 4, ..Limits::default() };
    let (_, recorder) = run_with(json!({"do": "log", "lines": 100}), limits, None).await;
    assert_eq!(recorder.events(), ["line", "line", "line", "closed"]);
}

/// PROTO-003, PROTO-005
#[tokio::test]
async fn a_node_gets_only_what_its_manifest_declares() {
    let refused = RUNTIME.load(&meridian_testkit::node("testing"), &Capabilities::new());
    assert!(refused.err().unwrap().to_string().contains("meridian:node/http"));

    let wasm = meridian_testkit::wasi_node("testing");
    let http = Capabilities::from([Capability::Http]);
    assert!(RUNTIME.load(&wasm, &http).err().unwrap().to_string().contains("wasi:"));

    // Even with WASI, there is no network, no file and no variable.
    let all = Capabilities::from([Capability::Http, Capability::Wasi]);
    let module = RUNTIME.load(&wasm, &all).unwrap();
    let run = async |input: Value| {
        let invocation = Invocation {
            input: &input,
            limits: &Limits::default(),
            idempotency_key: String::new(),
            interrupt: Interrupter::new().1,
        };
        RUNTIME.run(&module, invocation, Box::new(TestHost(Recorder::default()))).await
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let to = listener.local_addr().unwrap().to_string();
    let Ended::Success(socket) = run(json!({"do": "socket", "to": to})).await else { panic!() };
    assert!(socket["error"].is_string(), "{socket}");
    let empty = Ended::Success(json!({"variables": 0, "files": 0}));
    assert_eq!(run(json!({"do": "environment"})).await, empty);
}
