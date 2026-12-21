//! `keel workflows`: every workflow a bare name reaches — global
//! (`$KEEL_HOME/workflows/`) then local (`<project>/.keel/workflows/`) —
//! with its description, as text and as JSON.

mod common;

use common::TempDir;
use keel::commands::workflows::{
    entries, render_workflow_detail, render_workflows, workflow_detail_json, workflows_json,
};
use keel::loader::load_workflow;
use serde_json::{Value, json};
use std::path::Path;

/// A workflow folder `dir/name` whose workflow.yaml has `description`.
fn workflow(dir: &Path, name: &str, description: Option<&str>) {
    let wf = dir.join(name);
    std::fs::create_dir_all(&wf).unwrap();
    let head = description.map_or(String::new(), |d| format!("description: {d}\n"));
    std::fs::write(
        wf.join("workflow.yaml"),
        format!("{head}steps:\n  - id: a\n    uses: a\n"),
    )
    .unwrap();
}

/// `$KEEL_HOME` and a project (`<project>/.keel`) side by side in one temp dir.
fn layout() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("home");
    let keel = tmp.as_ref().join("project").join(".keel");
    std::fs::create_dir_all(home.join("workflows")).unwrap();
    std::fs::create_dir_all(keel.join("workflows")).unwrap();
    (tmp, home, keel)
}

#[test]
fn lists_global_then_local_with_descriptions_padded_to_the_widest_name() {
    let (_tmp, home, keel) = layout();
    workflow(
        &home.join("workflows"),
        "research",
        Some("answer a question"),
    );
    workflow(
        &home.join("workflows"),
        "implement",
        Some("a request to a branch"),
    );
    workflow(&keel.join("workflows"), "fix", Some("fix one bug"));
    let cwd = keel.parent().unwrap();

    let text = render_workflows(
        &entries(Some(&keel), &home).unwrap(),
        Some(&keel),
        &home,
        cwd,
        None,
        None,
    );

    assert_eq!(
        text,
        format!(
            "Workflows:\n\n\
             Global ({home}/workflows/)\n    \
             implement  a request to a branch\n    \
             research   answer a question\n\n\
             Local ({keel}/workflows/)\n    \
             fix        fix one bug\n\n\
             Inputs and usage of one workflow: keel workflows <name>\n",
            home = home.display(),
            keel = keel.display(),
        )
    );
}

#[test]
fn a_global_workflow_a_local_one_replaces_is_marked_shadowed() {
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "implement", Some("the global one"));
    workflow(&keel.join("workflows"), "implement", Some("the local one"));
    let cwd = keel.parent().unwrap();
    let list = entries(Some(&keel), &home).unwrap();

    let text = render_workflows(&list, Some(&keel), &home, cwd, None, None);
    assert!(
        text.contains("    implement  the global one  (shadowed by local)\n"),
        "{text}"
    );
    assert!(text.contains("    implement  the local one\n"), "{text}");

    let shadowed: Vec<(Value, Value)> = workflows_json(&list)
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["origin"].clone(), e["shadowed"].clone()))
        .collect();
    assert_eq!(
        shadowed,
        vec![
            (json!("local"), json!(false)),
            (json!("global"), json!(true))
        ]
    );
}

#[test]
fn a_folder_without_workflow_yaml_is_not_listed() {
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "implement", None);
    std::fs::create_dir_all(home.join("workflows").join("lib").join("src")).unwrap();
    std::fs::create_dir_all(home.join("workflows").join("docs")).unwrap();

    let names: Vec<String> = entries(Some(&keel), &home)
        .unwrap()
        .into_iter()
        .map(|e| e.name)
        .collect();

    assert_eq!(names, vec!["implement"]);
}

#[test]
fn names_are_padded_by_characters_not_bytes() {
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "ab", Some("d"));
    workflow(&home.join("workflows"), "café", Some("d"));

    let text = render_workflows(
        &entries(Some(&keel), &home).unwrap(),
        Some(&keel),
        &home,
        keel.parent().unwrap(),
        None,
        None,
    );

    assert!(text.contains("\n    ab    d\n    café  d\n"), "{text}");
}

/// The JSON `error` of the global workflow `wf` whose node `x` is `node_md`.
fn node_error(node_md: &[u8]) -> String {
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "wf", None);
    let node = home.join("workflows/wf/nodes/x");
    std::fs::create_dir_all(&node).unwrap();
    std::fs::write(node.join("NODE.md"), node_md).unwrap();
    let json = workflows_json(&entries(Some(&keel), &home).unwrap());
    json[0]["error"].as_str().unwrap().to_string()
}

#[test]
fn a_broken_node_is_named_relative_to_its_workflow() {
    assert_eq!(
        node_error(b"---\ntype: bogus\n---\n"),
        "nodes/x/NODE.md:type: type must be agent, approval or script"
    );
}

#[test]
fn an_unreadable_node_is_named_once_with_no_empty_field() {
    let error = node_error(b"\xff\xfe---\n");
    assert!(
        error.starts_with("nodes/x/NODE.md: failed to read node: "),
        "{error}"
    );
}

/// A global workflow `research` with two required inputs (one described)
/// and one with a default.
fn research(home: &Path) {
    let wf = home.join("workflows").join("research");
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(
        wf.join("workflow.yaml"),
        "description: answer a question\n\
         inputs:\n  \
         question: { type: string, description: the question to answer }\n  \
         code_root: { type: string, default: \".\", description: folder with the repos }\n  \
         area: { type: string }\n\
         steps:\n  - id: a\n    uses: a\n",
    )
    .unwrap();
}

#[test]
fn the_listing_is_one_line_per_workflow_whatever_its_inputs() {
    let (_tmp, home, keel) = layout();
    research(&home);

    let text = render_workflows(
        &entries(Some(&keel), &home).unwrap(),
        Some(&keel),
        &home,
        keel.parent().unwrap(),
        None,
        None,
    );

    assert!(
        text.contains("\n    research  answer a question\n\nLocal ("),
        "{text}"
    );
}

#[test]
fn on_a_terminal_a_description_is_cut_to_its_width_and_the_shadow_mark_kept() {
    let (_tmp, home, keel) = layout();
    workflow(
        &home.join("workflows"),
        "implement",
        Some("a change request to a reviewed local branch"),
    );
    workflow(&keel.join("workflows"), "implement", Some("short"));
    let list = entries(Some(&keel), &home).unwrap();

    let text = render_workflows(
        &list,
        Some(&keel),
        &home,
        keel.parent().unwrap(),
        None,
        Some(50),
    );

    // 4 + "implement" + 2 leaves 35 columns; the mark takes 21, so the
    // description gets 14: 13 characters and "…".
    let row = "    implement  a change requ…  (shadowed by local)";
    assert!(text.contains(&format!("\n{row}\n")), "{text}");
    assert_eq!(row.chars().count(), 50);
    assert!(text.contains("\n    implement  short\n"), "{text}");
}

#[test]
fn a_description_that_fits_or_a_listing_off_a_terminal_is_not_cut() {
    let (_tmp, home, keel) = layout();
    let description = "a change request to a reviewed local branch";
    workflow(&home.join("workflows"), "implement", Some(description));
    let list = entries(Some(&keel), &home).unwrap();
    let cwd = keel.parent().unwrap();
    let full = format!("\n    implement  {description}\n");
    let exact = 4 + "implement".len() + 2 + description.len();

    for width in [None, Some(exact)] {
        let text = render_workflows(&list, Some(&keel), &home, cwd, None, width);
        assert!(text.contains(&full), "{width:?}: {text}");
    }
}

#[test]
fn a_terminal_narrower_than_the_name_and_mark_cuts_nothing() {
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "implement", Some("the global one"));
    workflow(&keel.join("workflows"), "implement", Some("the local one"));
    let list = entries(Some(&keel), &home).unwrap();

    let text = render_workflows(
        &list,
        Some(&keel),
        &home,
        keel.parent().unwrap(),
        None,
        Some(10),
    );

    assert!(
        text.contains("\n    implement  the global one  (shadowed by local)\n"),
        "{text}"
    );
}

#[test]
fn a_description_is_cut_by_characters_not_bytes() {
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "m", Some("añadir—más—texto—aquí"));
    let list = entries(Some(&keel), &home).unwrap();

    let text = render_workflows(
        &list,
        Some(&keel),
        &home,
        keel.parent().unwrap(),
        None,
        Some(20),
    );

    assert!(text.contains("\n    m  añadir—más—t…\n"), "{text}");
}

/// A workflow folder `dir/name` whose workflow.yaml is `yaml`.
fn raw_workflow(dir: &Path, name: &str, yaml: &str) {
    let wf = dir.join(name);
    std::fs::create_dir_all(&wf).unwrap();
    std::fs::write(wf.join("workflow.yaml"), yaml).unwrap();
}

const MULTI_LINE: &str = "description: |\n  First line.\n  Second line.\n\
                          inputs:\n  q:\n    type: string\n    description: |\n      \
                          one\n      two\n\
                          steps:\n  - id: a\n    uses: a\n";

#[test]
fn a_multi_line_description_is_one_line_in_the_listing_and_cut_as_one() {
    let (_tmp, home, keel) = layout();
    raw_workflow(&home.join("workflows"), "multi", MULTI_LINE);
    let list = entries(Some(&keel), &home).unwrap();
    let cwd = keel.parent().unwrap();

    let full = render_workflows(&list, Some(&keel), &home, cwd, None, None);
    let cut = render_workflows(&list, Some(&keel), &home, cwd, None, Some(30));

    assert!(
        full.contains("\n    multi  First line. Second line.\n"),
        "{full}"
    );
    assert!(cut.contains("\n    multi  First line. Second…\n"), "{cut}");
}

#[test]
fn the_detail_shows_multi_line_descriptions_on_one_line() {
    let (_tmp, home, keel) = layout();
    raw_workflow(&home.join("workflows"), "multi", MULTI_LINE);
    let lw = load_workflow("multi", Some(&keel), &home).unwrap();

    let text = render_workflow_detail(&lw, None);

    assert!(text.contains(")\n  First line. Second line.\n\n"), "{text}");
    assert!(
        text.contains("\n  q  string  required  one two\n"),
        "{text}"
    );
    assert_eq!(
        workflow_detail_json(&lw)["inputs"][0]["description"],
        "one two"
    );
}

#[test]
fn an_input_without_a_type_is_any_in_usage_and_inputs() {
    let (_tmp, home, keel) = layout();
    raw_workflow(
        &home.join("workflows"),
        "untyped",
        "inputs:\n  x: { default: 1 }\nsteps:\n  - id: a\n    uses: a\n",
    );
    let lw = load_workflow("untyped", Some(&keel), &home).unwrap();

    let text = render_workflow_detail(&lw, None);

    assert!(
        text.contains("\n  keel run untyped [-i x=<any>]\n"),
        "{text}"
    );
    assert!(text.contains("\n  x  any  default 1\n"), "{text}");
    assert_eq!(workflow_detail_json(&lw)["inputs"][0]["type"], Value::Null);
}

#[test]
fn the_detail_shows_usage_every_input_and_an_example_with_the_required_ones() {
    let (_tmp, home, keel) = layout();
    research(&home);
    let lw = load_workflow("research", Some(&keel), &home).unwrap();

    let text = render_workflow_detail(&lw, None);

    assert_eq!(
        text,
        format!(
            "research ({}/workflows/research/)\n  \
             answer a question\n\n\
             Usage:\n  \
             keel run research -i area=<string> -i question=<string> [-i code_root=<string>]\n\n\
             Inputs:\n  \
             area       string  required\n  \
             question   string  required     the question to answer\n  \
             code_root  string  default \".\"  folder with the repos\n\n\
             Example:\n  \
             keel run research -i area=\"…\" -i question=\"…\"\n",
            home.display()
        )
    );
}

#[test]
fn the_detail_of_a_workflow_without_inputs_has_no_example() {
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "bare", None);
    let lw = load_workflow("bare", Some(&keel), &home).unwrap();

    let text = render_workflow_detail(&lw, Some(&home));

    assert_eq!(
        text,
        "bare (~/workflows/bare/)\n  (no description)\n\n\
         Usage:\n  keel run bare\n\n\
         Inputs:\n  (none)\n"
    );
}

#[test]
fn the_detail_as_json_carries_usage_and_each_input() {
    let (_tmp, home, keel) = layout();
    research(&home);
    let lw = load_workflow("research", Some(&keel), &home).unwrap();

    assert_eq!(
        workflow_detail_json(&lw),
        json!({
            "name": "research",
            "description": "answer a question",
            "path": home.join("workflows/research").display().to_string(),
            "usage": "keel run research -i area=<string> -i question=<string> [-i code_root=<string>]",
            "inputs": [
                {"name": "area", "type": "string", "required": true,
                 "default": null, "description": null},
                {"name": "code_root", "type": "string", "required": false,
                 "default": ".", "description": "folder with the repos"},
                {"name": "question", "type": "string", "required": true,
                 "default": null, "description": "the question to answer"},
            ]
        })
    );
}

#[test]
fn the_command_shows_the_detail_of_the_workflow_run_would_pick() {
    let (_tmp, home, keel) = layout();
    research(&home);
    workflow(&keel.join("workflows"), "research", Some("the local one"));

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["workflows", "research", "--format", "json"])
        .env("KEEL_HOME", &home)
        .current_dir(keel.parent().unwrap())
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["description"], "the local one");
}

#[test]
fn the_detail_of_an_unknown_workflow_fails_like_run() {
    let (_tmp, home, keel) = layout();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["workflows", "nope"])
        .env("KEEL_HOME", &home)
        .current_dir(keel.parent().unwrap())
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("workflow 'nope' not found"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_workflow_without_description_says_so() {
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "bare", None);

    let text = render_workflows(
        &entries(Some(&keel), &home).unwrap(),
        Some(&keel),
        &home,
        keel.parent().unwrap(),
        None,
        None,
    );

    assert!(text.contains("    bare  (no description)\n"), "{text}");
}

#[test]
fn without_a_project_or_a_global_store_both_groups_say_empty() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join("no-home-yet");
    let cwd = tmp.as_ref().join("somewhere");

    let text = render_workflows(
        &entries(None, &home).unwrap(),
        None,
        &home,
        &cwd,
        None,
        None,
    );

    assert_eq!(
        text,
        format!(
            "Workflows:\n\n\
             Global ({}/workflows/)\n    (empty)\n\n\
             Local (no .keel/ from {} up)\n    (empty)\n",
            home.display(),
            cwd.display()
        )
    );
}

#[test]
fn an_unreadable_workflow_is_listed_with_its_error_and_the_others_still_are() {
    let (_tmp, home, keel) = layout();
    workflow(&keel.join("workflows"), "good", Some("fine"));
    let broken = keel.join("workflows").join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("workflow.yaml"), "steps: [\n").unwrap();
    let list = entries(Some(&keel), &home).unwrap();

    let text = render_workflows(
        &list,
        Some(&keel),
        &home,
        keel.parent().unwrap(),
        None,
        None,
    );
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("broken"))
        .unwrap_or_else(|| panic!("no broken row in:\n{text}"));
    assert!(
        line.contains("(unreadable: workflow.yaml: did not find"),
        "{line}"
    );
    assert!(!line.contains(&broken.display().to_string()), "{line}");
    assert!(text.contains("    good    fine\n"), "{text}");

    let json = workflows_json(&list);
    let row = json
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "broken")
        .unwrap();
    assert!(
        row["error"]
            .as_str()
            .unwrap()
            .starts_with("workflow.yaml: did not find"),
        "{row}"
    );
    assert_eq!(row["description"], Value::Null);
}

#[test]
fn json_lists_local_rows_first_each_group_by_name_with_every_field() {
    let (_tmp, home, keel) = layout();
    // A required input, which the text listing shows: the JSON rows keep
    // their fields.
    let research = home.join("workflows").join("research");
    std::fs::create_dir_all(&research).unwrap();
    std::fs::write(
        research.join("workflow.yaml"),
        "description: r\ninputs:\n  question: { type: string }\nsteps:\n  - id: a\n    uses: a\n",
    )
    .unwrap();
    workflow(&home.join("workflows"), "implement", None);
    workflow(&keel.join("workflows"), "zeta", Some("z"));
    workflow(&keel.join("workflows"), "alpha", Some("a"));

    let json = workflows_json(&entries(Some(&keel), &home).unwrap());

    assert_eq!(
        json,
        json!([
            {"name": "alpha", "origin": "local", "description": "a",
             "path": keel.join("workflows/alpha").display().to_string(), "shadowed": false},
            {"name": "zeta", "origin": "local", "description": "z",
             "path": keel.join("workflows/zeta").display().to_string(), "shadowed": false},
            {"name": "implement", "origin": "global", "description": null,
             "path": home.join("workflows/implement").display().to_string(), "shadowed": false},
            {"name": "research", "origin": "global", "description": "r",
             "path": home.join("workflows/research").display().to_string(), "shadowed": false},
        ])
    );
}

#[test]
fn group_headers_show_paths_under_the_user_home_with_a_tilde() {
    let (tmp, home, keel) = layout();
    let user_home = tmp.as_ref();

    let text = render_workflows(
        &entries(Some(&keel), &home).unwrap(),
        Some(&keel),
        &home,
        keel.parent().unwrap(),
        Some(user_home),
        None,
    );

    assert!(text.contains("Global (~/home/workflows/)\n"), "{text}");
    assert!(
        text.contains("Local (~/project/.keel/workflows/)\n"),
        "{text}"
    );
}

/// `keel workflows` run from `cwd` with `home` as `$KEEL_HOME`, as JSON.
fn listed(home: &Path, cwd: &Path) -> Value {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .args(["workflows", "--format", "json"])
        .env("KEEL_HOME", home)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn a_local_folder_without_workflow_yaml_shadows_the_global_one_as_run_does() {
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "implement", Some("global"));
    std::fs::create_dir_all(keel.join("workflows").join("implement").join("nodes")).unwrap();

    let json = listed(&home, keel.parent().unwrap());

    let rows = json.as_array().unwrap();
    assert_eq!(rows.len(), 2, "{json:#}");
    assert_eq!(rows[0]["origin"], "local");
    assert!(
        rows[0]["error"]
            .as_str()
            .unwrap()
            .starts_with("workflow.yaml: No such file"),
        "{json:#}"
    );
    assert_eq!(rows[1]["origin"], "global");
    assert_eq!(rows[1]["shadowed"], true);
}

#[test]
fn a_local_folder_that_differs_only_in_case_neither_lists_nor_shadows_the_global_one() {
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "implement", Some("global"));
    workflow(&keel.join("workflows"), "Implement", Some("local"));

    let rows: Vec<(String, String, bool)> = entries(Some(&keel), &home)
        .unwrap()
        .iter()
        .map(|e| {
            let row = workflows_json(std::slice::from_ref(e))[0].clone();
            (
                row["name"].as_str().unwrap().to_string(),
                row["origin"].as_str().unwrap().to_string(),
                row["shadowed"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            ("Implement".to_string(), "local".to_string(), false),
            ("implement".to_string(), "global".to_string(), false),
        ]
    );
}

#[test]
fn a_workflows_folder_that_cannot_be_read_fails_the_command() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, home, keel) = layout();
    workflow(&home.join("workflows"), "implement", Some("global"));
    let local = keel.join("workflows");
    // keel names it from the current directory, which the OS reports
    // resolved (macOS: /var → /private/var).
    let shown = local.canonicalize().unwrap();
    std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o300)).unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_keel"))
        .arg("workflows")
        .env("KEEL_HOME", &home)
        .current_dir(keel.parent().unwrap())
        .output()
        .unwrap();
    std::fs::set_permissions(&local, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!("cannot read {}: ", shown.display())),
        "{stderr}"
    );
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn the_keel_home_found_walking_up_is_not_a_project() {
    let tmp = TempDir::new();
    let home = tmp.as_ref().join(".keel");
    workflow(&home.join("workflows"), "implement", Some("global"));
    let code = tmp.as_ref().join("code").join("repo");
    std::fs::create_dir_all(&code).unwrap();

    let json = listed(&home, &code);

    assert_eq!(
        json.as_array()
            .unwrap()
            .iter()
            .map(|e| (e["origin"].clone(), e["shadowed"].clone()))
            .collect::<Vec<_>>(),
        vec![(json!("global"), json!(false))]
    );
}

#[test]
fn the_command_finds_the_project_from_a_subfolder_and_prints_json() {
    let (_tmp, home, keel) = layout();
    workflow(&keel.join("workflows"), "fix", Some("fix one bug"));
    let sub = keel.parent().unwrap().join("src").join("deep");
    std::fs::create_dir_all(&sub).unwrap();

    let json = listed(&home, &sub);

    assert_eq!(json[0]["name"], "fix");
    assert_eq!(json[0]["origin"], "local");
}
