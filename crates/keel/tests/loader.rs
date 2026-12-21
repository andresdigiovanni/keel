use common::{TempDir, fixture_src};
use keel::loader::{
    WorkflowSource, find_project_keel, list_workflows, load_workflow, load_workflow_dir,
};
use keel::model::NodeKind;
use std::path::{Path, PathBuf};

mod common;

/// Copy the `minimal` fixture into `<dir>/workflows/minimal/` (a project root
/// is `<dir>/.keel` with that tree below it, a home is just `<dir>`).
fn copy_fixture_workflows(parent: impl AsRef<Path>) -> PathBuf {
    let dest = parent.as_ref().join("workflows/minimal");
    common::copy_dir(&fixture_src("minimal"), &dest);
    dest
}

/// A home with no workflows, for the base case.
fn empty_home() -> TempDir {
    TempDir::new()
}

/// `<parent>/workflows/<name>/workflow.yaml` with `description`, no steps.
fn described(parent: &Path, name: &str, description: &str) {
    let dir = parent.join("workflows").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("workflow.yaml"),
        format!("description: {description}\nsteps: []\n"),
    )
    .unwrap();
}

#[test]
fn live_source_prefers_the_project_workflow_and_falls_back_to_home() {
    let home = TempDir::new();
    let project = TempDir::new();
    let root = project.as_ref().join(".keel");
    described(home.as_ref(), "both", "global");
    described(&root, "both", "local");
    described(home.as_ref(), "only-home", "global");

    let source = WorkflowSource::live(Some(&root), home.as_ref());
    assert_eq!(
        source.load("both").unwrap().def.description.as_deref(),
        Some("local")
    );
    assert_eq!(
        source.load("only-home").unwrap().def.description.as_deref(),
        Some("global")
    );
    assert_eq!(source.find("both"), Some(root.join("workflows/both")));
    assert_eq!(source.load("only-home").unwrap().name, "only-home");
}

#[test]
fn a_nested_name_resolves_component_by_component() {
    let home = TempDir::new();
    described(home.as_ref(), "team/review", "global");
    let source = WorkflowSource::live(None, home.as_ref());
    let loaded = source.load("team/review").unwrap();
    assert_eq!(loaded.base_dir, home.as_ref().join("workflows/team/review"));
    assert_eq!(loaded.def.description.as_deref(), Some("global"));
    assert_eq!(source.find("Team/review"), None);
    assert_eq!(source.find("team/Review"), None);
}

#[test]
fn a_name_that_differs_from_its_folder_only_in_case_is_not_found() {
    let home = TempDir::new();
    described(home.as_ref(), "review", "global");
    let source = WorkflowSource::live(None, home.as_ref());
    let err = source.load("Review").unwrap_err().to_string();
    assert_eq!(err, "workflow 'Review' not found");
}

#[test]
fn a_local_folder_that_differs_only_in_case_does_not_hide_the_global_one() {
    let project = TempDir::new();
    let home = TempDir::new();
    described(project.as_ref(), "Review", "local");
    described(home.as_ref(), "review", "global");
    let source = WorkflowSource::live(Some(project.as_ref()), home.as_ref());
    assert_eq!(
        source.load("review").unwrap().def.description.as_deref(),
        Some("global")
    );
    assert_eq!(
        source.load("Review").unwrap().def.description.as_deref(),
        Some("local")
    );
}

#[test]
fn a_name_that_leaves_the_workflows_folder_is_not_found() {
    let home = TempDir::new();
    described(home.as_ref(), "review", "global");
    let source = WorkflowSource::live(None, home.as_ref());
    let outside = home.as_ref().join("workflows/review");
    assert_eq!(source.find("../workflows/review"), None);
    assert_eq!(source.find("./review"), None);
    assert_eq!(source.find(outside.to_str().unwrap()), None);
}

#[test]
fn frozen_source_reads_only_the_runs_workflows_folder() {
    let run_root = TempDir::new();
    described(run_root.as_ref(), "child", "frozen");
    let source = WorkflowSource::frozen(run_root.as_ref());
    assert_eq!(
        source.load("child").unwrap().def.description.as_deref(),
        Some("frozen")
    );
    let err = source.load("other").unwrap_err().to_string();
    assert_eq!(err, "workflow 'other' not found");
    assert_eq!(source.find("other"), None);
}

#[test]
fn none_source_finds_nothing() {
    assert!(WorkflowSource::none().find("any").is_none());
    assert!(WorkflowSource::none().load("any").is_err());
}
#[test]
fn loads_steps_and_all_three_node_kinds_from_node_folders() {
    let home = empty_home();
    let project = TempDir::new();
    let root = project.as_ref().join(".keel");
    copy_fixture_workflows(&root);

    let wf = load_workflow("minimal", Some(&root), home.as_ref()).expect("load minimal");

    assert_eq!(wf.name, "minimal");
    assert_eq!(wf.def.steps.len(), 2);
    assert!(wf.base_dir.ends_with("minimal"));

    let hello = wf.nodes.get("hello").expect("hello node");
    assert_eq!(hello.kind(), NodeKind::Agent);
    match hello {
        keel::model::NodeDef::Agent(a) => {
            assert!(a.body.contains("Say something"), "body: {}", a.body);
            assert_eq!(a.exits, vec!["done", "needs_decision"]);
            assert_eq!(hello.path(), wf.base_dir.join("nodes/hello/NODE.md"));
        }
        _ => unreachable!(),
    }

    let shout = wf.nodes.get("shout").expect("shout node");
    assert_eq!(shout.kind(), NodeKind::Approval);
    match shout {
        keel::model::NodeDef::Approval(a) => {
            assert!(a.body.contains("Approve"), "body: {}", a.body);
            assert_eq!(shout.path(), wf.base_dir.join("nodes/shout/NODE.md"));
        }
        _ => unreachable!(),
    }

    let check = wf.nodes.get("check").expect("check node");
    assert_eq!(check.kind(), NodeKind::Script);
    match check {
        keel::model::NodeDef::Script(s) => {
            assert_eq!(s.script.as_deref(), Some(Path::new("run.sh")));
            assert_eq!(check.path(), wf.base_dir.join("nodes/check/NODE.md"));
            let mut expected = std::collections::BTreeMap::new();
            expected.insert(0, "done".to_string());
            expected.insert(1, "failed".to_string());
            assert_eq!(s.exit_codes, expected);
        }
        _ => unreachable!(),
    }
}

#[test]
fn node_without_frontmatter_is_an_error_with_path_and_field() {
    let tmp = TempDir::new();
    let wf_dir = copy_fixture_workflows(&tmp);
    common::write_node(&wf_dir, "broken", "no frontmatter here\n");

    let err = load_workflow_dir(&wf_dir, None).expect_err("broken node must fail");
    let msg = format!("{err:#}");
    assert!(msg.contains("broken/NODE.md"), "message: {msg}");
    assert!(msg.contains("frontmatter"), "message: {msg}");
}

#[test]
fn local_workflow_with_same_name_completely_replaces_the_global_one() {
    let home = TempDir::new();
    let global = copy_fixture_workflows(&home);
    let global_yaml = global.join("workflow.yaml");
    let body = std::fs::read_to_string(&global_yaml).expect("read yaml");
    std::fs::write(
        &global_yaml,
        body.replace("description: minimal fixture", "description: GLOBAL"),
    )
    .expect("write global yaml");

    let project = TempDir::new();
    let root = project.as_ref().join(".keel");
    copy_fixture_workflows(&root);

    let wf = load_workflow("minimal", Some(&root), home.as_ref()).expect("local wins");
    assert_eq!(
        wf.def.description.as_deref(),
        Some("minimal fixture"),
        "local must replace global wholesale"
    );
}

#[test]
fn loads_global_workflow_and_lists_it_when_no_project_root() {
    let home = TempDir::new();
    let other = home.as_ref().join("workflows/other");
    common::copy_dir(&fixture_src("minimal"), &other);
    let yaml = other.join("workflow.yaml");
    let body = std::fs::read_to_string(&yaml).expect("read yaml");
    std::fs::write(
        &yaml,
        body.replace("description: minimal fixture", "description: OTHER"),
    )
    .expect("write other yaml");

    let wf = load_workflow("other", None, home.as_ref()).expect("load global other");
    assert_eq!(wf.def.description.as_deref(), Some("OTHER"));

    let names = list_workflows(None, home.as_ref());
    assert!(names.contains(&"other".to_string()), "names: {names:?}");
}

#[test]
fn list_workflows_merges_local_and_global_without_duplicates() {
    let home = TempDir::new();
    copy_fixture_workflows(&home); // global "minimal"
    let other = home.as_ref().join("workflows/other");
    common::copy_dir(&fixture_src("minimal"), &other); // global "other"

    let project = TempDir::new();
    let root = project.as_ref().join(".keel");
    copy_fixture_workflows(&root); // local "minimal"

    let names = list_workflows(Some(&root), home.as_ref());
    assert_eq!(names, vec!["minimal".to_string(), "other".to_string()]);
}

#[test]
fn find_project_keel_walks_up_to_a_keel_dir_with_workflows() {
    let tmp = TempDir::new();
    let base = tmp.as_ref().join("a/b/c");
    std::fs::create_dir_all(base.join(".keel/workflows")).expect("create workflows");
    let start = base.join("start");
    std::fs::create_dir_all(&start).expect("create start");

    assert_eq!(find_project_keel(&start), Some(base.join(".keel")));
}

#[test]
fn find_project_keel_stops_at_the_first_keel_dir_even_without_workflows() {
    // Spec D6: `<proyecto>` is the FIRST `.keel/` going up. A `.keel`
    // without `workflows/` still delimits the project; its workflows
    // (none, here) are simply read from `<that .keel>/workflows/`.
    let tmp = TempDir::new();
    let inner = tmp.as_ref().join("a/b/.keel");
    std::fs::create_dir_all(&inner).expect("create empty keel");
    let outer = tmp.as_ref().join("a/.keel");
    std::fs::create_dir_all(outer.join("workflows")).expect("create workflows");
    let start = tmp.as_ref().join("a/b/start");
    std::fs::create_dir_all(&start).expect("create start");

    assert_eq!(find_project_keel(&start), Some(inner));

    // No `.keel` anywhere above: None (tmp is under the OS temp dir,
    // which has none, so walking past it is safe).
    let orphan = TempDir::new();
    let start = orphan.as_ref().join("x");
    std::fs::create_dir_all(&start).expect("create start");
    assert_eq!(find_project_keel(&start), None);
}

#[test]
fn entries_of_nodes_that_are_not_folders_with_node_md_are_ignored() {
    let tmp = TempDir::new();
    let wf_dir = copy_fixture_workflows(&tmp);
    let nodes = wf_dir.join("nodes");
    // Old flat layout: loose node files are not nodes any more.
    std::fs::write(
        nodes.join("old.md"),
        "---\ntype: agent\nexits: [done]\noutput_schema: { type: object }\n---\nHi\n",
    )
    .expect("write loose md");
    std::fs::write(nodes.join("old-script.yaml"), "run: echo hi\n").expect("write loose yaml");
    // A folder without NODE.md (shared files) and a lowercase node.md.
    std::fs::create_dir_all(nodes.join("lib")).expect("create lib");
    std::fs::write(nodes.join("lib/helper.sh"), "echo hi\n").expect("write helper");
    std::fs::create_dir_all(nodes.join("lower")).expect("create lower");
    std::fs::write(
        nodes.join("lower/node.md"),
        "---\ntype: approval\n---\nOk?\n",
    )
    .expect("write lowercase node.md");

    let wf = load_workflow_dir(&wf_dir, None).expect("stray entries do not break loading");
    let names: Vec<&str> = wf.nodes.keys().map(String::as_str).collect();
    assert_eq!(names, vec!["check", "hello", "shout"]);
}

#[test]
fn node_type_must_be_agent_approval_or_script() {
    let tmp = TempDir::new();
    let wf_dir = copy_fixture_workflows(&tmp);
    common::write_node(&wf_dir, "typed", "---\ntype: tool\n---\nbody\n");

    let err = load_workflow_dir(&wf_dir, None).expect_err("unknown type must fail");
    let msg = format!("{err:#}");
    assert!(msg.contains("typed/NODE.md"), "message: {msg}");
    assert!(
        msg.contains("type must be agent, approval or script"),
        "message: {msg}"
    );
}

#[test]
fn script_node_with_inline_run_is_rejected() {
    let tmp = TempDir::new();
    let wf_dir = copy_fixture_workflows(&tmp);
    common::write_node(&wf_dir, "inline", "---\ntype: script\nrun: echo hi\n---\n");

    let err = load_workflow_dir(&wf_dir, None).expect_err("run: is not a script field");
    let msg = format!("{err:#}");
    assert!(msg.contains("inline/NODE.md"), "message: {msg}");
    assert!(msg.contains("unknown field `run`"), "message: {msg}");
}

#[test]
fn script_node_body_is_documentation_and_does_not_change_the_node() {
    let tmp = TempDir::new();
    let wf_dir = copy_fixture_workflows(&tmp);
    common::write_script_node(&wf_dir, "documented", "echo hi", "");
    let bare = load_workflow_dir(&wf_dir, None).expect("load without body");
    assert!(
        bare.nodes.contains_key("documented"),
        "nodes: {:?}",
        bare.nodes.keys()
    );
    let node_md = wf_dir.join("nodes/documented/NODE.md");
    let mut with_body = std::fs::read_to_string(&node_md).expect("read NODE.md");
    with_body.push_str("# Documented\n\nRuns `echo hi`; {{ not a template }}\n");
    std::fs::write(&node_md, with_body).expect("write body");

    let documented = load_workflow_dir(&wf_dir, None).expect("a body does not break a script node");
    assert_eq!(
        documented.nodes.get("documented"),
        bare.nodes.get("documented")
    );
}

#[test]
fn unreadable_nodes_dir_is_an_error_but_a_missing_one_is_empty() {
    let tmp = TempDir::new();
    let wf_dir = copy_fixture_workflows(&tmp);

    // A real read_dir failure must surface, not become "zero nodes". A
    // chmod-000 directory depends on not running as root, so instead the
    // test replaces `nodes/` with a regular file: read_dir on a file fails
    // with NotADirectory — a deterministic I/O error on every platform.
    std::fs::remove_dir_all(wf_dir.join("nodes")).expect("remove nodes dir");
    std::fs::write(wf_dir.join("nodes"), "not a directory\n").expect("write nodes file");
    let err = load_workflow_dir(&wf_dir, None).expect_err("unreadable nodes/ must fail");
    let msg = format!("{err:#}");
    assert!(msg.contains("nodes"), "message must name nodes/: {msg}");

    // The missing-`nodes/` case stays a successful load with no nodes.
    std::fs::remove_file(wf_dir.join("nodes")).expect("remove nodes file");
    let wf = load_workflow_dir(&wf_dir, None).expect("no nodes/ directory means no nodes");
    assert!(wf.nodes.is_empty());
}

#[test]
fn ghost_uses_reference_does_not_break_loading() {
    // The loader never validates `uses`; a missing node is validate's
    // finding to report, so loading must still succeed with the nodes
    // that do exist.
    let tmp = TempDir::new();
    let wf_dir = copy_fixture_workflows(&tmp);
    let yaml = wf_dir.join("workflow.yaml");
    let body = std::fs::read_to_string(&yaml).expect("read yaml");
    std::fs::write(&yaml, body.replace("uses: hello", "uses: ghost")).expect("write yaml");

    let wf = load_workflow_dir(&wf_dir, None).expect("loader does not validate uses");
    assert_eq!(wf.def.steps[0].uses, "ghost");
    assert!(!wf.nodes.contains_key("ghost"), "ghost is not a node");
    assert_eq!(wf.nodes.len(), 3);
}

#[test]
#[cfg(target_os = "linux")]
fn non_utf8_node_folders_are_ignored_like_auxiliary_entries() {
    // A node folder whose name is not valid UTF-8 is skipped silently,
    // like any other entry that is not a node; it must not collide with
    // other folders under a "?" name. Linux-only: creating a non-UTF-8
    // file name deterministically needs raw bytes, which
    // std::os::unix::ffi provides.
    let tmp = TempDir::new();
    let wf_dir = copy_fixture_workflows(&tmp);
    use std::os::unix::ffi::OsStringExt;
    let bad = wf_dir
        .join("nodes")
        .join(std::ffi::OsString::from_vec(vec![b'x', 0xff]));
    std::fs::create_dir_all(&bad).expect("create non-utf8 folder");
    std::fs::write(bad.join("NODE.md"), "---\ntype: approval\n---\nOk?\n").expect("write NODE.md");

    let wf = load_workflow_dir(&wf_dir, None).expect("non-utf8 stem is ignored");
    assert_eq!(wf.nodes.len(), 3);
    assert!(!wf.nodes.contains_key("?"));
}

#[test]
fn a_node_md_with_crlf_line_endings_loads_like_lf() {
    let tmp = TempDir::new();
    let wf_dir = copy_fixture_workflows(&tmp);
    common::write_node(
        &wf_dir,
        "windows",
        "---\r\ntype: approval\r\nexits: [done, rework]\r\n---\r\nReview it.\r\n",
    );

    let wf = load_workflow_dir(&wf_dir, None).expect("CRLF node loads");
    match wf.nodes.get("windows") {
        Some(keel::model::NodeDef::Approval(a)) => {
            assert_eq!(a.exits, vec!["done", "rework"]);
            assert_eq!(a.body, "Review it.");
        }
        other => panic!("expected an approval node, got {other:?}"),
    }
}
