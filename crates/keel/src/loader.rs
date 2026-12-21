//! Discover and load workflow folders: `workflow.yaml` plus the `nodes/`
//! directory, one folder per node holding its `NODE.md` (agent, approval
//! or script) and any files it uses.
//!
//! The loader parses and assigns `path`/`body`; it does not check `uses:`
//! references (validate's job) and never mixes a local workflow folder with
//! a global one of the same name.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::model::{AgentDef, ApprovalDef, NodeDef, ScriptDef, WorkflowDef};

/// A loaded workflow: its parsed definition, its nodes keyed by folder name
/// with `path`/`body` assigned, and the folder they came from.
#[derive(Debug)]
pub struct LoadedWorkflow {
    pub name: String,
    pub def: WorkflowDef,
    pub nodes: BTreeMap<String, NodeDef>,
    pub base_dir: PathBuf,
}

/// An error naming the offending file and field: `<path>:<field>: <message>`,
/// or `<path>: <message>` when no field is at fault.
fn err(path: &Path, field: &str, msg: impl Display) -> anyhow::Error {
    match field {
        "" => anyhow::anyhow!("{}: {}", path.display(), msg),
        _ => anyhow::anyhow!("{}:{}: {}", path.display(), field, msg),
    }
}

/// Walk up from `start` through parents looking for the FIRST `.keel`
/// directory (spec D6: `<proyecto>` is the first directory with `.keel/`
/// going up). Whether it contains `workflows/` does not matter: local
/// workflows, if any, are read from `<that .keel>/workflows/`.
pub fn find_project_keel(start: &Path) -> Option<PathBuf> {
    let mut dir = Some(start);
    while let Some(current) = dir {
        let keel = current.join(".keel");
        if keel.is_dir() {
            return Some(keel);
        }
        dir = current.parent();
    }
    None
}

/// Load a workflow by name: the project's `.keel/workflows/<name>/` if it
/// exists, else `$home/workflows/<name>/`; the local folder replaces the
/// global one wholesale. Fails when neither exists.
pub fn load_workflow(
    name: &str,
    project_root: Option<&Path>,
    home: &Path,
) -> Result<LoadedWorkflow> {
    WorkflowSource::live(project_root, home).load(name)
}

/// The folders a workflow name is looked up in, first match wins.
#[derive(Debug, Clone)]
pub struct WorkflowSource {
    /// The folders to look a name up in, in order.
    dirs: Vec<PathBuf>,
}

impl WorkflowSource {
    /// `<project_root>/workflows` (when given) then `<home>/workflows`: D7.
    pub fn live(project_root: Option<&Path>, home: &Path) -> Self {
        let mut dirs = Vec::new();
        if let Some(root) = project_root {
            dirs.push(root.join("workflows"));
        }
        dirs.push(home.join("workflows"));
        Self { dirs }
    }

    /// `<run_root>/workflows`: the copies a run froze when it was created.
    pub fn frozen(run_root: &Path) -> Self {
        Self {
            dirs: vec![run_root.join("workflows")],
        }
    }

    /// No folder: every name is missing.
    pub fn none() -> Self {
        Self { dirs: Vec::new() }
    }

    /// The folder of workflow `name`: the first `<dir>` where every
    /// component of `name` (`team/review` has two) is a directory entry named
    /// exactly that. A path test alone matches `Top` for `top` on a
    /// case-insensitive volume; `.`, `..` and absolute names match nothing.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        self.dirs.iter().find_map(|dir| {
            Path::new(name)
                .components()
                .try_fold(dir.clone(), |at, part| {
                    let std::path::Component::Normal(part) = part else {
                        return None;
                    };
                    exact_dir(&at, part)
                })
                .filter(|found| found != dir)
        })
    }

    /// Load `name` from the first folder that holds it; `workflow '<name>'
    /// not found` when no folder does.
    pub fn load(&self, name: &str) -> Result<LoadedWorkflow> {
        match self.find(name) {
            Some(dir) => load_workflow_dir(&dir, Some(name)),
            None => bail!("workflow '{name}' not found"),
        }
    }
}

/// `<dir>/<name>` when `dir` lists an entry named exactly `name` that is a
/// directory: unlike `dir.join(name).is_dir()`, `Top` is not `top` on a
/// case-insensitive volume.
pub fn exact_dir(dir: &Path, name: impl AsRef<std::ffi::OsStr>) -> Option<PathBuf> {
    let name = name.as_ref();
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| e.file_name() == name)
        .map(|e| e.path())
        .filter(|path| path.is_dir())
}

/// Load a workflow from an arbitrary folder (resume uses history/<run>/workflow/).
/// `name_hint` names the workflow in the result when the folder name is not it.
pub fn load_workflow_dir(dir: &Path, name_hint: Option<&str>) -> Result<LoadedWorkflow> {
    let name = name_hint
        .map(str::to_string)
        .unwrap_or_else(|| file_name(dir));

    let yaml_path = dir.join("workflow.yaml");
    let yaml = std::fs::read_to_string(&yaml_path).map_err(|e| err(&yaml_path, "", e))?;
    let def: WorkflowDef = serde_yaml::from_str(&yaml).map_err(|e| err(&yaml_path, "", e))?;

    let nodes = load_nodes(&dir.join("nodes"))?;

    Ok(LoadedWorkflow {
        name,
        def,
        nodes,
        base_dir: dir.to_path_buf(),
    })
}

/// Workflow names from the project root and the home, deduplicated (local
/// wins) and sorted.
pub fn list_workflows(project_root: Option<&Path>, home: &Path) -> Vec<String> {
    let mut names = BTreeSet::new();
    if let Some(root) = project_root {
        names.extend(workflow_names(&root.join("workflows")).unwrap_or_default());
    }
    names.extend(workflow_names(&home.join("workflows")).unwrap_or_default());
    names.into_iter().collect()
}

/// Names of the workflows in `dir` — each folder holding a `workflow.yaml`
/// — sorted; a missing `dir` holds none, any other read error is returned.
pub fn workflow_names(dir: &Path) -> std::io::Result<Vec<String>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().join("workflow.yaml").is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    Ok(names)
}

/// File every node folder holds; the folder name is the node name.
const NODE_FILE: &str = "NODE.md";

/// Load every node of `nodes/`: each folder holding a `NODE.md`, keyed by
/// the folder name. Every other entry — loose files, folders without a
/// `NODE.md`, non-UTF-8 names — is not a node and is ignored.
fn load_nodes(nodes_dir: &Path) -> Result<BTreeMap<String, NodeDef>> {
    let mut nodes = BTreeMap::new();

    let entries = match std::fs::read_dir(nodes_dir) {
        Ok(entries) => entries,
        // no nodes/ directory: no nodes
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(nodes),
        Err(e) => {
            return Err(err(
                nodes_dir,
                "nodes",
                format!("failed to read nodes/: {e}"),
            ));
        }
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        // Non-UTF-8 names cannot become node names, and mapping them to
        // "?" would collide different folders.
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !dir.is_dir() || !holds_node_file(&dir) {
            continue;
        }
        let node = parse_node(&dir.join(NODE_FILE))?;
        nodes.insert(name, node);
    }
    Ok(nodes)
}

/// Whether `dir` holds an entry named exactly `NODE.md`. Listing instead of
/// testing the path keeps a `node.md` out on case-insensitive file systems
/// too, so a workflow loads the same on every platform.
fn holds_node_file(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|entries| entries.flatten().any(|e| e.file_name() == NODE_FILE))
        .unwrap_or(false)
}

/// Parse a `NODE.md`: frontmatter YAML between `---` fences, then the body.
/// The `type:` key selects agent, approval or script and is stripped before
/// deserializing (the model denies it). A script's body is documentation
/// and is dropped.
fn parse_node(path: &Path) -> Result<NodeDef> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| err(path, "", format!("failed to read node: {e}")))?;

    let (frontmatter, body) = split_frontmatter(&raw).ok_or_else(|| {
        err(
            path,
            "frontmatter",
            "must start with `---` and close with `---`",
        )
    })?;

    let mut value: serde_yaml::Value =
        serde_yaml::from_str(&frontmatter).map_err(|e| err(path, "frontmatter", e.to_string()))?;
    let kind = value
        .as_mapping()
        .and_then(|m| m.get("type").cloned())
        .and_then(|v| v.as_str().map(str::to_string));
    if let Some(mapping) = value.as_mapping_mut() {
        mapping.remove("type");
    }

    match kind.as_deref() {
        Some("agent") => {
            let mut def: AgentDef = serde_yaml::from_value(value)
                .map_err(|e| err(path, "frontmatter", e.to_string()))?;
            def.path = path.to_path_buf();
            def.body = body;
            Ok(NodeDef::Agent(def))
        }
        Some("approval") => {
            let mut def: ApprovalDef = serde_yaml::from_value(value)
                .map_err(|e| err(path, "frontmatter", e.to_string()))?;
            def.path = path.to_path_buf();
            def.body = body;
            Ok(NodeDef::Approval(def))
        }
        Some("script") => {
            let mut def: ScriptDef = serde_yaml::from_value(value)
                .map_err(|e| err(path, "frontmatter", e.to_string()))?;
            def.path = path.to_path_buf();
            Ok(NodeDef::Script(def))
        }
        _ => Err(err(path, "type", "type must be agent, approval or script")),
    }
}

/// Split a `NODE.md` into frontmatter YAML and body. Returns `None`
/// when there is no opening `---` line or no closing one. The body is
/// trimmed of trailing whitespace; internal newlines are kept.
fn split_frontmatter(raw: &str) -> Option<(String, String)> {
    let mut lines = raw.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end_matches(['\n', '\r']) != "---" {
        return None;
    }
    let mut fm_end = first.len();
    for line in lines {
        if line.trim_end_matches(['\n', '\r']) == "---" {
            let frontmatter = raw[first.len()..fm_end].to_string();
            let body = raw[fm_end + line.len()..].trim_end().to_string();
            return Some((frontmatter, body));
        }
        fm_end += line.len();
    }
    None
}

/// Final path component without its extension, as a String.
fn file_name(path: &Path) -> String {
    path.file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string()
}
