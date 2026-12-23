// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{Ir, Kind, Machine, State};

/// Address of a state in a workflow: `Ship`, `Fanout/1/Ship` (branch 1 of a `Parallel`) or
/// `Each/Ship` (inside the item processor of a `Map`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodePath(String);

impl NodePath {
    pub fn new(path: impl Into<String>) -> Self {
        Self(path.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn sibling(&self, name: &str) -> Self {
        match self.0.rsplit_once('/') {
            Some((parent, _)) => Self(format!("{parent}/{name}")),
            None => Self(name.to_string()),
        }
    }

    pub fn in_branch(&self, index: usize, name: &str) -> Self {
        Self(format!("{}/{index}/{name}", self.0))
    }

    pub fn in_item(&self, name: &str) -> Self {
        Self(format!("{}/{name}", self.0))
    }
}

impl fmt::Display for NodePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `EXE-010`: one step of the lineage of a piece of data, from the outermost fan-out inwards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemRef {
    pub node_id: NodePath,
    pub index: u32,
}

/// The fan-out a state runs under, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Branch {
        fan_out: NodePath,
        index: u32,
    },
    /// The index is the `iteration_index` of the node-run.
    Item {
        fan_out: NodePath,
    },
}

#[derive(Clone, Debug)]
pub struct Located<'a> {
    pub state: &'a State,
    pub enclosing: Vec<Step>,
}

impl<'a> Located<'a> {
    pub(crate) fn find(ir: &'a Ir, path: &NodePath) -> Option<Self> {
        let mut segments = path.0.split('/');
        let mut walked = String::from(segments.next()?);
        let mut state = ir.states.get(&walked)?;
        let mut enclosing = Vec::new();
        while let Some(segment) = segments.next() {
            let fan_out = NodePath(walked.clone());
            let (machine, name): (&Machine, &str) = match &state.kind {
                Kind::Map(map) => {
                    enclosing.push(Step::Item { fan_out });
                    (&map.item_processor, segment)
                }
                Kind::Parallel(parallel) => {
                    let index: u32 = segment.parse().ok()?;
                    enclosing.push(Step::Branch { fan_out, index });
                    walked = format!("{walked}/{segment}");
                    (parallel.branches.get(index as usize)?, segments.next()?)
                }
                _ => return None,
            };
            state = machine.states.get(name)?;
            walked = format!("{walked}/{name}");
        }
        Some(Self { state, enclosing })
    }

    /// Which item of which fan-out this run works on. Results are aggregated in the same order,
    /// so the lineage also pairs each output with its input.
    pub fn lineage(&self, iteration_index: u32) -> Vec<ItemRef> {
        self.enclosing
            .iter()
            .map(|step| match step {
                Step::Branch { fan_out, index } => {
                    ItemRef { node_id: fan_out.clone(), index: *index }
                }
                Step::Item { fan_out } => {
                    ItemRef { node_id: fan_out.clone(), index: iteration_index }
                }
            })
            .collect()
    }
}
