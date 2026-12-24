# Workflow format

A workflow is JSON or YAML with the semantics of Amazon States Language. It compiles to a
normalized IR, stored under its SHA-256 hash; an execution keeps the hash it started with.

```yaml
StartAt: Charge
TimeoutSeconds: 86400            # execution TTL, 24 h by default
States:
  Charge:
    Type: Task
    Resource: http@1.0.0         # node type and version, pinned to a hash at compile time
    Connection: stripe           # the host attaches this credential, the node never sees it
    Parameters:
      amount.$: input.order.total   # a key ending in .$ holds a CEL expression
    ResultPath: payment          # stores the result in a field of the input
    TimeoutSeconds: 30
    Retry: [{ ErrorEquals: [States.Timeout], MaxAttempts: 3 }]
    Catch: [{ ErrorEquals: [States.ALL], Next: Refund, ResultPath: failure }]
    Next: Notify
  Notify:
    Type: Map
    Items: input.recipients
    MaxConcurrency: 5
    ItemProcessor:
      StartAt: Send
      States:
        Send: { Type: Task, Resource: mail@2.1.0, End: true }
    End: true
  Refund: { Type: Fail, Error: Payment.Failed }
```

| Type | Purpose |
|---|---|
| `Task` | Runs a node (WASM module) |
| `Choice` | Follows the first rule whose `Condition` is true, else `Default` |
| `Wait` | `Seconds`, `Until`, `UntilPath` or `Signal` (human decision, with a timeout). `Signal.Notify` lists the addresses that receive a link to answer, with `Signal.Message` |
| `Parallel` | Runs `Branches`; waits for all of them unless `FailFast` is set |
| `Map` | Runs `ItemProcessor` once per item, at most `MaxConcurrency` at a time |
| `Pass`, `Succeed`, `Fail` | Transform data, end well, end badly |
| `Macro` | Expands to the types above. Built in: `Approval`, with `TimeoutSeconds`, `Notify` and `Message` |

Expressions read `input`, `execution` and, inside a `Map`, `item`. `ResultSelector` adds `result`
and `OutputPath` adds `output`.

## Differences from ASL

- Paths and conditions are CEL expressions, not JSONPath (ADR 0003).
- `Retry` applies to a `Task` only. `Catch` applies to `Task`, `Parallel`, `Map` and to a `Wait`
  on a signal.
- A `Map` has at most 1000 items and cannot contain another `Map` or `Parallel`. Split a larger
  collection into pages, one execution per page.
- A loop is allowed when it goes through a `Task` or a `Wait`, and not through a fan-out.
- YAML anchors, tags and ambiguous scalars (`no`, `010`, `12:30`) are rejected: quote them.
