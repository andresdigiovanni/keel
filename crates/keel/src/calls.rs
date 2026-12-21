//! The call graph of a workflow: which workflows its `workflow:` steps
//! reach, cycles through it, and what a called workflow gives back.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::loader::{LoadedWorkflow, WorkflowSource, load_workflow_dir};
use crate::model::{NodeDef, StepDef, WorkflowDef};

/// Why a called workflow could not be loaded.
#[derive(Debug, Clone, PartialEq)]
pub enum CallError {
    /// No folder of the source holds it, or the name is not a valid folder
    /// name and was never looked up.
    NotFound,
    /// Its folder exists and failed to load, with the loader's message (`{e:#}`).
    Load(String),
}

/// What a step calling a workflow gets back: the contract of its `result` step.
#[derive(Debug, Clone, PartialEq)]
pub struct Contract {
    /// The declared exits of the result step's node (reserved ones not included).
    pub exits: Vec<String>,
    /// `validate::node_output_sample` of that node.
    pub output_sample: serde_json::Value,
}

/// Every workflow reachable from a root through `workflow:` steps.
#[derive(Debug, Default)]
pub struct Called {
    /// Loaded, by name. The root itself appears only when something calls it.
    pub workflows: BTreeMap<String, LoadedWorkflow>,
    /// The names that did not load.
    pub failed: BTreeMap<String, CallError>,
}

/// Whether `name` can name a workflow folder: not empty, only ASCII letters,
/// digits, '-' and '_'.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The transitive closure of `root`'s calls, loaded from `source`.
pub fn called(root: &LoadedWorkflow, source: &WorkflowSource) -> Called {
    let mut result = Called::default();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut queue: Vec<String> = root
        .def
        .calls()
        .into_iter()
        .map(|(_, name)| name.to_string())
        .collect();
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        // A name outside the folder-name alphabet is joined into a path that
        // is read and written; it is never looked up.
        if !valid_name(&name) {
            result.failed.insert(name, CallError::NotFound);
            continue;
        }
        match source.find(&name) {
            None => {
                result.failed.insert(name, CallError::NotFound);
            }
            Some(dir) => match load_workflow_dir(&dir, Some(&name)) {
                Err(e) => {
                    result
                        .failed
                        .insert(name, CallError::Load(format!("{e:#}")));
                }
                Ok(wf) => {
                    for (_, next) in wf.def.calls() {
                        queue.push(next.to_string());
                    }
                    result.workflows.insert(name, wf);
                }
            },
        }
    }
    result
}

/// Whether `wf` is `root` itself: the same workflow folder (by device and
/// inode, so the same folder under another name counts), or — when either
/// folder cannot be read — the same name. The one place this rule lives:
/// cycle searches and call validation both ask it.
pub(crate) fn is_root(root: &LoadedWorkflow, name: &str, wf: &LoadedWorkflow) -> bool {
    match (dir_identity(&root.base_dir), dir_identity(&wf.base_dir)) {
        (Some(root_dir), Some(dir)) => root_dir == dir,
        _ => name == root.name,
    }
}

/// The device and inode of `dir`; `None` when it cannot be read.
fn dir_identity(dir: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(dir).ok()?;
    Some((meta.dev(), meta.ino()))
}

impl Called {
    /// A call cycle through `root`, as a closed path of names starting and
    /// ending at `root.name` (`["a", "b", "a"]`; a self-call is `["a", "a"]`).
    /// A called workflow is the root when its folder is the root's folder,
    /// whatever name either was loaded under.
    pub fn cycle_through(&self, root: &LoadedWorkflow) -> Option<Vec<String>> {
        let mut path = vec![root.name.clone()];
        let mut visited: BTreeSet<String> = BTreeSet::new();
        for (_, name) in root.def.calls() {
            if let Some(cycle) = self.dfs_cycle(name, root, &mut path, &mut visited) {
                return Some(cycle);
            }
        }
        None
    }

    /// DFS over the call edges of the loaded workflows; returns the first
    /// cycle through `root` as a closed path. Names that did not load have
    /// no edges. Whether a loaded workflow is the root is [`is_root`].
    fn dfs_cycle(
        &self,
        name: &str,
        root: &LoadedWorkflow,
        path: &mut Vec<String>,
        visited: &mut BTreeSet<String>,
    ) -> Option<Vec<String>> {
        if !visited.insert(name.to_string()) {
            return None;
        }
        let wf = self.workflows.get(name)?;
        if is_root(root, name, wf) {
            let mut cycle = path.clone();
            cycle.push(root.name.to_string());
            return Some(cycle);
        }
        path.push(name.to_string());
        for (_, next) in wf.def.calls() {
            if let Some(cycle) = self.dfs_cycle(next, root, path, visited) {
                return Some(cycle);
            }
        }
        path.pop();
        None
    }

    /// The contract of workflow `name`; `None` when it is not loaded, declares
    /// no `result`, its `result` names no top-level step with `uses` (of a node
    /// that exists) or `workflow`, or its result chain loops.
    pub fn contract(&self, name: &str) -> Option<Contract> {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        self.contract_of(name, &mut seen)
    }

    /// [`Called::contract`] with the result chain's visited set: a name seen
    /// twice is a loop.
    fn contract_of(&self, name: &str, seen: &mut BTreeSet<String>) -> Option<Contract> {
        if !seen.insert(name.to_string()) {
            return None;
        }
        let wf = self.workflows.get(name)?;
        let result = wf.def.result.as_deref()?;
        let step = wf.def.steps.iter().find(|s| s.id == result)?;
        if let Some(next) = step.workflow.as_deref() {
            return self.contract_of(next, seen);
        }
        if step.uses.is_empty() {
            return None;
        }
        let node = wf.nodes.get(&step.uses)?;
        Some(Contract {
            exits: node.exits().into_iter().map(str::to_string).collect(),
            output_sample: crate::validate::node_output_sample(node),
        })
    }

    /// Whether `name`, or a workflow it calls, has an agent node with `write`
    /// or `edit` that one of their steps uses.
    pub fn has_writer(&self, name: &str) -> bool {
        self.any_node(name, &|_, node| match node {
            NodeDef::Agent(a) => a
                .tools
                .as_ref()
                .map(|t| t.iter().any(|x| x == "write" || x == "edit"))
                .unwrap_or(false),
            _ => false,
        })
    }

    /// Whether `name`, or a workflow it calls, has an approval node or an
    /// agent that may ask (`ask: true` on the node, else `defaults.ask`)
    /// that one of their steps uses.
    pub fn may_wait(&self, name: &str) -> bool {
        self.any_node(name, &|wf, node| match node {
            NodeDef::Approval(_) => true,
            NodeDef::Agent(a) => a.ask.or(wf.def.defaults.ask).unwrap_or(false),
            NodeDef::Script(_) => false,
        })
    }

    /// Whether any node a step of `name` or of a workflow it calls uses
    /// (transitively, each name visited once) satisfies `holds`. A node
    /// no step references cannot run, so it does not count.
    fn any_node(&self, name: &str, holds: &dyn Fn(&LoadedWorkflow, &NodeDef) -> bool) -> bool {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        self.any_node_of(name, &mut seen, holds)
    }

    fn any_node_of(
        &self,
        name: &str,
        seen: &mut BTreeSet<String>,
        holds: &dyn Fn(&LoadedWorkflow, &NodeDef) -> bool,
    ) -> bool {
        if !seen.insert(name.to_string()) {
            return false;
        }
        let Some(wf) = self.workflows.get(name) else {
            return false;
        };
        if used_nodes(&wf.def, &wf.nodes).any(|node| holds(wf, node)) {
            return true;
        }
        wf.def
            .calls()
            .iter()
            .any(|(_, next)| self.any_node_of(next, seen, holds))
    }
}

/// The nodes `def`'s steps use, looked up in `nodes`: every step of
/// `def.steps` and of loop/foreach bodies with a non-empty `uses`. A
/// `uses` beside `workflow:` or a body names nothing: such a step runs
/// the workflow or the body.
fn used_nodes<'a>(
    def: &'a WorkflowDef,
    nodes: &'a BTreeMap<String, NodeDef>,
) -> impl Iterator<Item = &'a NodeDef> {
    fn walk<'a>(steps: &'a [StepDef], into: &mut Vec<&'a str>) {
        for s in steps {
            if s.workflow.is_none() && s.body().is_none() && !s.uses.is_empty() {
                into.push(s.uses.as_str());
            }
            if let Some(body) = s.body() {
                walk(body, into);
            }
        }
    }
    let mut ids = Vec::new();
    walk(&def.steps, &mut ids);
    ids.into_iter().filter_map(|id| nodes.get(id))
}
