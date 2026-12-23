# 0003 — CEL is the expression language

- **Status:** Accepted, 2026-12-23
- **Decided by:** Florian Schaal

## Context

`EXE-007` requires a sandboxed, non-Turing-complete language and named two candidates, JSONata
and CEL. JSONata has recursive lambdas, so it is Turing-complete and an expression may never end.

## Decision

Expressions are written in CEL and evaluated by the `cel` crate. Field shaping keeps the ASL
operators (`InputPath`, `Parameters`, `ResultSelector`, `ResultPath`, `OutputPath`), with CEL in
place of JSONPath. As in ASL, a template key that ends in `.$` holds an expression.

## Consequences

- Every expression terminates. The compiler also bounds its length and nesting, because nested
  comprehensions can still be slow.
- Expressions from AWS Step Functions need rewriting.
