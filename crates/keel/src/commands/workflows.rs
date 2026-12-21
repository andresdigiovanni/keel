//! `keel workflows [--format json]`: every workflow a bare name reaches
//! from the current folder — the global ones (`$KEEL_HOME/workflows/`) and
//! the project's (`<project>/.keel/workflows/`) — each with its description;
//! `keel workflows <name>` shows one workflow's usage, inputs and example.

use super::Format;
use super::summary::print_json;
use crate::keel_home::keel_home;
use crate::loader::{
    LoadedWorkflow, exact_dir, find_project_keel, load_workflow, load_workflow_dir, workflow_names,
};
use crate::model::{InputField, InputSpec};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::fmt::Write;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

/// Where a listed workflow lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// `<project>/.keel/workflows/`: wins over a global one of its name.
    Local,
    /// `$KEEL_HOME/workflows/`.
    Global,
}

/// One listed workflow.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowEntry {
    pub name: String,
    pub origin: Origin,
    /// The `description:` of its workflow.yaml.
    pub description: Option<String>,
    /// Its folder.
    pub path: PathBuf,
    /// A global workflow a local one of the same name replaces.
    pub shadowed: bool,
    /// Why keel cannot load it, paths relative to its folder.
    pub error: Option<String>,
}

/// The workflows of the project (`project_root` is its `.keel`) and of
/// `home`: local ones first, then global, each group sorted by name. A
/// global workflow a local folder replaces is kept, marked `shadowed`; as
/// `load_workflow` does, any local folder of its name replaces it, so one
/// without a workflow.yaml is listed too, unreadable. Fails when a
/// workflows folder exists but cannot be read.
pub fn entries(project_root: Option<&Path>, home: &Path) -> Result<Vec<WorkflowEntry>> {
    let global_dir = home.join("workflows");
    let global = names_in(&global_dir)?;
    let mut out = Vec::new();
    let mut local_dir = None;
    if let Some(root) = project_root {
        let dir = root.join("workflows");
        let mut local = names_in(&dir)?;
        for name in &global {
            if !local.contains(name) && exact_dir(&dir, name).is_some() {
                local.push(name.clone());
            }
        }
        local.sort();
        out.extend(
            local
                .iter()
                .map(|name| entry(name, Origin::Local, &dir, false)),
        );
        local_dir = Some(dir);
    }
    out.extend(global.iter().map(|name| {
        let shadowed = local_dir
            .as_ref()
            .is_some_and(|dir| exact_dir(dir, name).is_some());
        entry(name, Origin::Global, &global_dir, shadowed)
    }));
    Ok(out)
}

fn names_in(dir: &Path) -> Result<Vec<String>> {
    workflow_names(dir).map_err(|e| anyhow::anyhow!("cannot read {}: {e}", dir.display()))
}

fn entry(name: &str, origin: Origin, dir: &Path, shadowed: bool) -> WorkflowEntry {
    let path = dir.join(name);
    let (description, error) = match load_workflow_dir(&path, Some(name)) {
        Ok(lw) => (lw.def.description, None),
        Err(e) => {
            // The loader's errors open with the file's path: shown from the
            // workflow's folder.
            let error = format!("{e:#}");
            let prefix = format!("{}/", path.display());
            let error = match error.strip_prefix(&prefix) {
                Some(rest) => rest.to_string(),
                None => error,
            };
            (None, Some(error))
        }
    };
    WorkflowEntry {
        name: name.to_string(),
        origin,
        description,
        path,
        shadowed,
        error,
    }
}

/// The text listing: `Global` then `Local`, each header naming its folder
/// (`~/…` under `user_home`), each row indented, its name padded to the
/// widest of the listing, then its description, `(no description)` or
/// `(unreadable: …)`, its lines joined into one; a shadowed row ends
/// `(shadowed by local)`. With a `width` (a terminal's), a description that
/// would pass it is cut, ending in `…`, and the mark kept; widths count
/// characters, so wide ones (CJK, emoji) can still pass it. An empty group
/// says `(empty)`; without a project the local header says so. A listing
/// with any workflow ends with how to see one in detail.
pub fn render_workflows(
    entries: &[WorkflowEntry],
    project_root: Option<&Path>,
    home: &Path,
    cwd: &Path,
    user_home: Option<&Path>,
    width: Option<usize>,
) -> String {
    let shown = |p: &Path| match user_home.and_then(|h| p.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => p.display().to_string(),
    };
    let local_header = match project_root {
        Some(root) => format!("Local ({}/)", shown(&root.join("workflows"))),
        None => format!("Local (no .keel/ from {} up)", shown(cwd)),
    };
    let groups = [
        (
            Origin::Global,
            format!("Global ({}/)", shown(&home.join("workflows"))),
        ),
        (Origin::Local, local_header),
    ];
    let name_width = entries
        .iter()
        .map(|e| e.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = String::from("Workflows:\n");
    for (origin, header) in groups {
        let _ = write!(out, "\n{header}\n");
        let mut empty = true;
        for e in entries.iter().filter(|e| e.origin == origin) {
            empty = false;
            let mut about = match (&e.error, &e.description) {
                (Some(error), _) => format!("(unreadable: {error})"),
                (None, Some(description)) => one_line(description),
                (None, None) => "(no description)".to_string(),
            };
            let mark = if e.shadowed {
                "  (shadowed by local)"
            } else {
                ""
            };
            let room = width.map(|w| w.saturating_sub(4 + name_width + 2 + mark.chars().count()));
            if let Some(room) = room.filter(|&r| r > 0 && about.chars().count() > r) {
                about = about.chars().take(room - 1).chain(['…']).collect();
            }
            let _ = writeln!(out, "    {:<name_width$}  {about}{mark}", e.name);
        }
        if empty {
            out.push_str("    (empty)\n");
        }
    }
    if !entries.is_empty() {
        out.push_str("\nInputs and usage of one workflow: keel workflows <name>\n");
    }
    out
}

/// The JSON listing, in `entries` order: `name`, `origin` (`local` or
/// `global`), `description` (null when none), `path`, `shadowed`, and
/// `error` only for a workflow keel cannot load.
pub fn workflows_json(entries: &[WorkflowEntry]) -> Value {
    Value::Array(
        entries
            .iter()
            .map(|e| {
                let mut row = json!({
                    "name": e.name,
                    "origin": match e.origin {
                        Origin::Local => "local",
                        Origin::Global => "global",
                    },
                    "description": e.description,
                    "path": e.path.display().to_string(),
                    "shadowed": e.shadowed,
                });
                if let Some(error) = &e.error {
                    row["error"] = json!(error);
                }
                row
            })
            .collect(),
    )
}

/// `text` with its lines, and any run of blanks, joined by single spaces.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// An input's JSON Schema `type`; none on a workflow `keel validate`
/// rejects, which the detail still shows.
fn input_type(field: &InputField) -> Option<&str> {
    field.schema.get("type")?.as_str()
}

/// The type the detail shows: the input's, else `any`.
pub(crate) fn shown_type(field: &InputField) -> &str {
    input_type(field).unwrap_or("any")
}

/// An input's `description`, on one line.
pub(crate) fn input_description(field: &InputField) -> Option<String> {
    Some(one_line(field.schema.get("description")?.as_str()?))
}

/// The inputs without a default, then those with one, each by name.
fn required_first(inputs: &InputSpec) -> impl Iterator<Item = (&String, &InputField)> {
    let required = inputs.iter().filter(|(_, f)| f.default.is_none());
    required.chain(inputs.iter().filter(|(_, f)| f.default.is_some()))
}

/// `Usage:` and `Inputs:`, as the detail of the workflow `name` shows them
/// and the errors of `keel run` end with.
pub(crate) fn usage_and_inputs(name: &str, inputs: &InputSpec) -> String {
    format!(
        "Usage:\n  {}\n\nInputs:\n{}",
        usage(name, inputs),
        render_inputs(inputs)
    )
}

/// `keel run <name> -i a=<type> [-i b=<type>]`: the inputs without a
/// default first, those with one in brackets.
fn usage(name: &str, inputs: &InputSpec) -> String {
    let mut out = format!("keel run {name}");
    for (input, field) in required_first(inputs) {
        let ty = shown_type(field);
        match field.default {
            None => write!(out, " -i {input}=<{ty}>"),
            Some(_) => write!(out, " [-i {input}=<{ty}>]"),
        }
        .expect("writing to a String");
    }
    out
}

/// One line per input, those without a default first, each group by name,
/// indented two spaces: its name, its type
/// (`any` when the schema has none), `required` or `default <json>`, and its
/// description, each column padded to its widest; `  (none)` without inputs.
fn render_inputs(inputs: &InputSpec) -> String {
    if inputs.is_empty() {
        return "  (none)\n".to_string();
    }
    let rows: Vec<[String; 4]> = required_first(inputs)
        .map(|(name, field)| {
            [
                name.clone(),
                shown_type(field).to_string(),
                match &field.default {
                    None => "required".to_string(),
                    Some(d) => format!("default {d}"),
                },
                input_description(field).unwrap_or_default(),
            ]
        })
        .collect();
    let widths: Vec<usize> = (0..3)
        .map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0))
        .collect();
    let mut out = String::new();
    for [name, ty, need, about] in &rows {
        let line = format!(
            "  {name:<w0$}  {ty:<w1$}  {need:<w2$}  {about}",
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2]
        );
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// One workflow in detail: `<name> (<folder>/)` (`~/…` under `user_home`),
/// its description, then `Usage:`, `Inputs:` and, when it has inputs without
/// a default, an `Example:` passing each as `-i <input>="…"`.
pub fn render_workflow_detail(lw: &LoadedWorkflow, user_home: Option<&Path>) -> String {
    let folder = match user_home.and_then(|h| lw.base_dir.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => lw.base_dir.display().to_string(),
    };
    let description = lw
        .def
        .description
        .as_deref()
        .map_or_else(|| "(no description)".to_string(), one_line);
    let inputs = &lw.def.inputs;
    let mut out = format!(
        "{} ({folder}/)\n  {description}\n\n{}",
        lw.name,
        usage_and_inputs(&lw.name, inputs)
    );
    let required: Vec<&String> = required_first(inputs)
        .filter(|(_, f)| f.default.is_none())
        .map(|(name, _)| name)
        .collect();
    if !required.is_empty() {
        let _ = write!(out, "\nExample:\n  keel run {}", lw.name);
        for input in required {
            let _ = write!(out, " -i {input}=\"…\"");
        }
        out.push('\n');
    }
    out
}

/// One workflow in detail as JSON: `name`, `description` (null when none),
/// `path`, `usage`, and `inputs` by name, each with `name`, `type`,
/// `required`, `default` and `description` (null when absent).
pub fn workflow_detail_json(lw: &LoadedWorkflow) -> Value {
    let inputs: Vec<Value> = lw
        .def
        .inputs
        .iter()
        .map(|(name, field)| {
            json!({
                "name": name,
                "type": input_type(field),
                "required": field.default.is_none(),
                "default": field.default,
                "description": input_description(field),
            })
        })
        .collect();
    json!({
        "name": lw.name,
        "description": lw.def.description,
        "path": lw.base_dir.display().to_string(),
        "usage": usage(&lw.name, &lw.def.inputs),
        "inputs": inputs,
    })
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// `keel workflows [<name>]`: prints the listing, or the detail of the
/// workflow `keel run <name>` would pick (text or JSON), and returns 0.
pub fn cmd_workflows(name: Option<&str>, format: Format) -> Result<i32> {
    let home = keel_home()?;
    let cwd = std::env::current_dir().context("failed to read the current directory")?;
    // The `.keel` found walking up may be $KEEL_HOME itself (the default
    // ~/.keel, above any folder in the user's home): that is no project.
    let project_root = find_project_keel(&cwd).filter(|root| !same_dir(root, &home));
    if let Some(name) = name {
        let lw = load_workflow(name, project_root.as_deref(), &home)?;
        match format {
            Format::Json => print_json(&workflow_detail_json(&lw))?,
            Format::Text => print!(
                "{}",
                render_workflow_detail(&lw, std::env::home_dir().as_deref())
            ),
        }
        return Ok(0);
    }
    let list = entries(project_root.as_deref(), &home)?;
    let width = std::io::stdout()
        .is_terminal()
        .then(terminal_size::terminal_size)
        .flatten()
        .map(|(w, _)| usize::from(w.0));
    match format {
        Format::Json => print_json(&workflows_json(&list))?,
        Format::Text => print!(
            "{}",
            render_workflows(
                &list,
                project_root.as_deref(),
                &home,
                &cwd,
                std::env::home_dir().as_deref(),
                width
            )
        ),
    }
    Ok(0)
}
