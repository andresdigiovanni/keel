//! `keel init <name>`: a small workflow to start from, in the project's
//! `.keel/workflows/`. It validates and runs as it is written.

use crate::keel_home::{keel_home, pi_models};
use crate::loader::find_project_keel;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// The model written when pi offers it, or cannot say what it offers.
const MODEL: &str = "anthropic/claude-sonnet-5-5";

const WORKFLOW: &str = r#"description: Answer a question about this project
defaults:
  model: @MODEL@    # any model pi --list-models shows
limits:
  cost_usd: 1       # the run stops launching steps past this
inputs:
  question: { type: string, description: what to find out, default: "What does this project do?" }
steps:
  - id: files
    uses: list-files
  - id: answer
    uses: answer
    needs: [files]
    with:
      question: "{{ inputs.question }}"
      files: "{{ steps.files.output.stdout }}"
result: answer      # the step whose output the run returns
"#;

const LIST_FILES: &str = "---
type: script
script: run.sh
---
Lists the project's files, 200 at most.
";

const RUN_SH: &str = "#!/bin/sh
if git rev-parse --git-dir >/dev/null 2>&1; then
  git ls-files | head -n 200
else
  ls
fi
";

const ANSWER: &str = r#"---
type: agent
inputs:
  question: { type: string }
  files: { type: string }
tools: [read, grep, find, ls]    # read-only; add edit, write or bash to let it act
output_schema:
  type: object
  required: [answer]
  properties: { answer: { type: string } }
---
Answer this question about the project in the current directory, in one line
of at most 200 characters:

{{ inputs.question }}

Read the files you need. The project holds:

{{ inputs.files }}
"#;

pub fn cmd_init(name: &str) -> Result<i32> {
    let cwd = std::env::current_dir().context("failed to read the current directory")?;
    let dir = init_workflow(name, &cwd, &keel_home()?, pi_models().as_deref())?;
    super::print_out(&format!(
        "created {}\n  workflow.yaml              the steps and what each one gets\n  nodes/list-files/          a script step\n  nodes/answer/NODE.md       an agent step: its tools, output and prompt\n\nnext\n  keel validate {name}\n  keel graph {name}\n  keel run {name}\n",
        dir.display()
    ))?;
    Ok(0)
}

/// Write the workflow `name` in the project `cwd` is in — a new `.keel/` in
/// `cwd` when it is in none — and return its folder. `models` are the ones pi
/// offers, `None` when unknown. A workflow that exists is left as it is.
pub fn init_workflow(
    name: &str,
    cwd: &Path,
    home: &Path,
    models: Option<&[String]>,
) -> Result<PathBuf> {
    if !crate::calls::valid_name(name) {
        bail!("invalid workflow name '{name}': use letters, digits, '-' and '_'");
    }
    // Walking up from a project under the home folder ends at ~/.keel, which
    // holds the workflows of every project.
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let keel = find_project_keel(cwd)
        .filter(|found| real(found) != real(home))
        .unwrap_or_else(|| cwd.join(".keel"));
    let model = match models {
        Some(models) if !models.iter().any(|m| m == MODEL) => {
            models.first().map_or(MODEL, String::as_str)
        }
        _ => MODEL,
    };

    let workflows = keel.join("workflows");
    std::fs::create_dir_all(&workflows)
        .with_context(|| format!("failed to create {}", workflows.display()))?;
    let dir = workflows.join(name);
    if let Err(e) = std::fs::create_dir(&dir) {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            bail!("workflow '{name}' already exists at {}", dir.display());
        }
        return Err(e).with_context(|| format!("failed to create {}", dir.display()));
    }
    for (path, content) in [
        ("workflow.yaml", WORKFLOW.replace("@MODEL@", model)),
        ("nodes/list-files/NODE.md", LIST_FILES.to_string()),
        ("nodes/list-files/run.sh", RUN_SH.to_string()),
        ("nodes/answer/NODE.md", ANSWER.to_string()),
    ] {
        let path = dir.join(path);
        path.parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, content))
            .with_context(|| format!("failed to write {}", path.display()))?;
    }
    Ok(dir)
}
