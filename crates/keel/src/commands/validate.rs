//! `keel validate [<workflow>]`: static checks over every visible
//! workflow (or the one named), printing one issue per line and exiting
//! 1 when anything was found.

use crate::keel_home::{keel_home, pi_mcp, pi_models};
use crate::loader::{WorkflowSource, find_project_keel, list_workflows, load_workflow};
use crate::validate::{ValidationIssue, validate_called, validate_wf};
use anyhow::Result;
use std::path::Path;

/// Validate every workflow visible from the current directory (project
/// `.keel/workflows/` plus `$KEEL_HOME/workflows/`), or the one named.
/// Returns the process exit code: 0 valid, 1 with issues.
pub fn cmd_validate(name: Option<String>) -> Result<i32> {
    let home = keel_home()?;
    let project_root = find_project_keel(&std::env::current_dir()?);
    validate_all_print(name.as_deref(), project_root.as_deref(), &home)
}

/// Testable core: resolve the workflow set, validate each, print, exit code.
fn validate_all_print(name: Option<&str>, project_root: Option<&Path>, home: &Path) -> Result<i32> {
    // Offline: the model check is skipped, not fatal.
    let pi_models = pi_models();
    if pi_models.is_none() {
        eprintln!("warning: could not run pi --list-models; skipping model validation");
    }
    // The MCP server check reads only pi's config file, so it always runs.
    let mcp = pi_mcp();
    let issues = validate_all(project_root, home, pi_models.as_deref(), Some(&mcp), name)?;
    for issue in &issues {
        super::print_out(&format!("{issue}\n"))?;
    }
    match issues.len() {
        0 => {
            super::print_out("ok\n")?;
            Ok(0)
        }
        n => {
            eprintln!("{n} issue{}", if n == 1 { "" } else { "s" });
            Ok(1)
        }
    }
}

/// Validate every visible workflow (or only `name`), collecting issues
/// from all of them. `pi_models = None` skips the model check;
/// `pi_mcp = None` skips the MCP server check.
pub fn validate_all(
    project_root: Option<&Path>,
    home: &Path,
    pi_models: Option<&[String]>,
    pi_mcp: Option<&crate::keel_home::PiMcp>,
    name: Option<&str>,
) -> Result<Vec<ValidationIssue>> {
    let source = WorkflowSource::live(project_root, home);
    let mut issues = Vec::new();
    match name {
        Some(name) => {
            // Same load-issue mapping as the batch path: a broken
            // workflow reports `<file>:load: <message>` instead of
            // aborting with an unformatted error. The named workflow's
            // calls are validated with it (spec S5).
            match load_workflow(name, project_root, home) {
                Ok(lw) => {
                    issues.extend(validate_wf(&lw, pi_models, pi_mcp, &source));
                    issues.extend(validate_called(&lw, pi_models, pi_mcp, &source));
                }
                Err(e) => issues.push(load_issue(name, project_root, home, e)),
            }
        }
        None => {
            // One unreadable workflow must not hide the other workflows'
            // issues: its load error becomes a `load` issue and the
            // batch continues.
            for name in list_workflows(project_root, home) {
                match load_workflow(&name, project_root, home) {
                    Ok(lw) => issues.extend(validate_wf(&lw, pi_models, pi_mcp, &source)),
                    Err(e) => issues.push(load_issue(&name, project_root, home, e)),
                }
            }
        }
    }
    Ok(issues)
}

/// Map a load error of one workflow to a `load` issue, mirroring
/// `validate_dir`: the loader's message (already `path:field:`-formatted)
/// passes whole, with the workflow's visible folder as the file.
fn load_issue(
    name: &str,
    project_root: Option<&Path>,
    home: &Path,
    e: anyhow::Error,
) -> ValidationIssue {
    let dir = WorkflowSource::live(project_root, home)
        .find(name)
        .unwrap_or_else(|| home.join("workflows").join(name));
    ValidationIssue {
        file: dir.display().to_string(),
        field: "load".to_string(),
        message: format!("{e:#}"),
    }
}
