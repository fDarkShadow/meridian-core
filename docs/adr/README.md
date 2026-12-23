# Architecture decision records

One file per decision, numbered in order. A decision is changed by a new record that supersedes
the old one, never by rewriting it. The specification in `spec/` stays normative: a record
explains why a requirement reads the way it does.

| ADR | Decision |
|---|---|
| [0001](0001-pull-requests-by-deliverable.md) | Pull requests are grouped by roadmap deliverable |
| [0002](0002-license-terms.md) | BSL terms: one-year Change Date, embedding allowed |
| [0003](0003-cel-expressions.md) | CEL is the expression language |
| [0004](0004-argo-cd.md) | Argo CD drives GitOps |
| [0005](0005-scaleway-tem.md) | Scaleway TEM sends transactional email |
| [0006](0006-sops-age-keys.md) | SOPS and age protect the master key and platform secrets |
