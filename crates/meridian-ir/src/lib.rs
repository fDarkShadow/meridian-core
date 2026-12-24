// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

//! Workflow definitions: authoring formats, macro expansion, validation and the normalized,
//! content-addressed representation that the engine interprets (`spec/01-execution-model.md`).

mod authoring;
mod canonical;
mod compile;
mod expr;
mod macros;
mod model;
mod path;
mod schema;
mod shaping;

pub use authoring::{parse, Format, ParseError};
pub use canonical::{canonical_json, content_hash};
pub use compile::{compile, CompileError, CompiledIr, Draft, NodeRegistry, NodeType, Problem};
pub use expr::{Expression, ExpressionError, Scope};
pub use macros::{Macro, Macros};
pub use model::*;
pub use path::{ItemRef, Located, NodePath, Step};
pub use schema::{mask_fields, redact, sensitive_names, PayloadSchema, SchemaError, REDACTED};
pub use shaping::{apply_result, effective_input, item_input, output};
