//! Static validation of a loaded workflow: the shape of the step graph
//! (`needs` cycles and unknown ids per scope, duplicate ids, `uses` vs
//! `loop` vs `workflow`), `workflow:` calls (missing or broken callees,
//! call cycles, a callee without `result`, the root's own `result`),
//! node contracts, template references against a canonical sample
//! context, exit literals in `when`/`until`, and effective models
//! against `pi --list-models`.
//!
//! Every issue names its file and field: `<file>:<field>: <message>`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::calls::{self, CallError, Called};
use crate::loader::{LoadedWorkflow, WorkflowSource};
use crate::model::{
    self, AgentDef, ForeachDef, InputSpec, NodeDef, NodeKind, OutputFormat, SessionPolicy, StepDef,
};
use crate::template::{
    Ctx, ForeachCtx, LoopCtx, RunCtx, eval_expr, eval_value, is_template,
    referenced_previous_steps, referenced_steps, render_body, render_strict, render_value,
    step_ref, strings_in, strip_sep,
};
use serde_json::{Map, Value, json};

/// Exits the runtime reserves; `when`/`until` may compare against them
/// even though no node declares them.
const RESERVED_EXITS: [&str; 3] = ["failed", "exhausted", "skipped"];

/// Valid `thinking:` levels, in `defaults` and on a step.
const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Input types a workflow or node may declare.
const INPUT_TYPES: [&str; 6] = ["object", "string", "integer", "number", "boolean", "array"];

/// The tools a node may list: pi's built-in ones (keel loads no other
/// extension).
const TOOLS: [&str; 10] = [
    "read",
    "grep",
    "find",
    "ls",
    "edit",
    "write",
    "bash",
    "powershell",
    "codemode",
    "tool_search",
];

/// One finding of static validation, in keel's user-error format.
#[derive(Debug)]
pub struct ValidationIssue {
    pub file: String,
    pub field: String,
    pub message: String,
}

impl fmt::Display for ValidationIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.file, self.field, self.message)
    }
}

/// Validate a workflow folder: load it, and if loading fails convert the
/// error into a single `load` issue instead of running the other checks.
///
/// The loader's error message already carries `path:field:` formatting
/// (e.g. for a duplicated `.md`+`.yaml` node), so it is passed through
/// whole as the message with `file` = the workflow folder and
/// `field` = "load", rather than duplicated or re-parsed.
pub fn validate_dir(
    wf_dir: &Path,
    pi_models: Option<&[String]>,
    pi_mcp: Option<&crate::keel_home::PiMcp>,
    source: &WorkflowSource,
) -> Vec<ValidationIssue> {
    match crate::loader::load_workflow_dir(wf_dir, None) {
        Ok(lw) => validate_wf(&lw, pi_models, pi_mcp, source),
        Err(e) => vec![ValidationIssue {
            file: wf_dir.display().to_string(),
            field: "load".to_string(),
            message: format!("{e:#}"),
        }],
    }
}

/// Validate an already loaded workflow. An empty result means valid.
/// `pi_models = None` (offline) skips the model check entirely;
/// `pi_mcp = None` skips the server check the same way. `workflow:` steps
/// resolve the workflows they name in `source`.
pub fn validate_wf(
    lw: &LoadedWorkflow,
    pi_models: Option<&[String]>,
    pi_mcp: Option<&crate::keel_home::PiMcp>,
    source: &WorkflowSource,
) -> Vec<ValidationIssue> {
    let mut v = Validator::new(lw, source);
    v.run(pi_models, pi_mcp);
    v.issues
}

/// The issues of every workflow `lw` reaches through `workflow:` steps
/// (`validate_wf` of each, with the same `source`); `lw`'s own are not
/// included.
pub fn validate_called(
    lw: &LoadedWorkflow,
    pi_models: Option<&[String]>,
    pi_mcp: Option<&crate::keel_home::PiMcp>,
    source: &WorkflowSource,
) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    for (name, wf) in calls::called(lw, source).workflows {
        // A cycle puts the root itself among the called workflows; it was
        // just validated, and validating it again would repeat its issues.
        if calls::is_root(lw, &name, &wf) {
            continue;
        }
        issues.extend(validate_wf(&wf, pi_models, pi_mcp, source));
    }
    issues
}

/// A fixed sample value for one schema, so template references against
/// not-yet-run steps validate: object with `properties` → object with
/// each property sampled; object without → `{}`; array → one element
/// (`items` sampled, else `""`); scalars → `""`/`0`/`0`/`false`;
/// anything else (no `type`, unknown type) → `""`.
pub fn sample_from(schema: &Value) -> Value {
    match schema.get("type").and_then(Value::as_str) {
        Some("object") => {
            let mut obj = Map::new();
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                for (name, sub) in props {
                    obj.insert(name.clone(), sample_from(sub));
                }
            }
            Value::Object(obj)
        }
        Some("array") => json!([schema
            .get("items")
            .map(sample_from)
            .unwrap_or_else(|| json!(""))]),
        Some("integer") | Some("number") => json!(0),
        Some("boolean") => json!(false),
        _ => json!(""),
    }
}

struct Validator<'a> {
    lw: &'a LoadedWorkflow,
    wf_file: String,
    /// The workflows `lw` calls, loaded from the validation's source.
    called: Called,
    /// Every step id (top-level and loop/foreach bodies) → its first definition.
    steps_by_id: BTreeMap<String, &'a StepDef>,
    /// Canonical template context pieces, built once per workflow.
    canon_inputs: Value,
    canon_steps: Value,
    issues: Vec<ValidationIssue>,
}

/// What a list of steps sits in, for the shape checks.
#[derive(Clone, Copy, PartialEq)]
enum Nest {
    Top,
    Loop,
    Foreach,
}

/// What a list of steps sits in, for the template checks: a loop body
/// sees `loop`, a foreach body sees `foreach` with a sample item.
#[derive(Clone)]
enum Enclosing<'a> {
    Top,
    Loop(&'a [StepDef]),
    Foreach(Value),
}

impl<'a> Validator<'a> {
    fn new(lw: &'a LoadedWorkflow, source: &WorkflowSource) -> Self {
        Validator {
            lw,
            wf_file: lw.base_dir.join("workflow.yaml").display().to_string(),
            called: calls::called(lw, source),
            steps_by_id: BTreeMap::new(),
            canon_inputs: Value::Null,
            canon_steps: Value::Null,
            issues: Vec::new(),
        }
    }

    fn run(&mut self, pi_models: Option<&[String]>, pi_mcp: Option<&crate::keel_home::PiMcp>) {
        self.check_wf_inputs();
        self.collect_steps(&self.lw.def.steps);
        self.canon_inputs = self.wf_input_samples();
        self.build_step_samples();
        let lw = self.lw;
        self.check_thinking(
            "defaults.thinking".to_string(),
            lw.def.defaults.thinking.as_deref(),
        );
        self.check_scope(&lw.def.steps);
        self.check_step_shape(&lw.def.steps, Nest::Top);
        self.check_calls();
        self.check_result();
        self.check_nodes(pi_mcp);
        self.check_templates(&lw.def.steps, Enclosing::Top);
        self.check_foreach_refs();
        self.check_unknown_refs();
        self.check_ref_order();
        self.check_limits();
        self.check_workdir();
        self.check_exit_literals();
        self.check_models(pi_models);
    }

    fn issue(&mut self, file: String, field: String, message: String) {
        self.issues.push(ValidationIssue {
            file,
            field,
            message,
        });
    }
    /// The node a step's `uses` names; `None` for a `workflow:` step,
    /// whose spurious `uses` names nothing.
    fn node_of(&self, step: &StepDef) -> Option<&'a NodeDef> {
        if step.workflow.is_some() {
            None
        } else {
            self.lw.nodes.get(&step.uses)
        }
    }

    /// `thinking` at `field` of `workflow.yaml` must be one of
    /// [`THINKING_LEVELS`].
    fn check_thinking(&mut self, field: String, thinking: Option<&str>) {
        if let Some(t) = thinking.filter(|t| !THINKING_LEVELS.contains(t)) {
            self.wf_issue(
                field,
                format!(
                    "invalid thinking level '{t}' (expected {})",
                    THINKING_LEVELS.join(", ")
                ),
            );
        }
    }

    /// An issue located in `workflow.yaml` itself.
    fn wf_issue(&mut self, field: String, message: String) {
        let file = self.wf_file.clone();
        self.issue(file, field, message);
    }

    // -- C.19: workflow inputs ------------------------------------------------

    fn check_wf_inputs(&mut self) {
        for (name, f) in &self.lw.def.inputs {
            match f.schema.get("type").and_then(Value::as_str) {
                Some(t) if INPUT_TYPES.contains(&t) => {}
                Some(t) => self.wf_issue(
                    format!("inputs.{name}"),
                    format!(
                        "invalid input type '{t}' (expected {})",
                        INPUT_TYPES.join(", ")
                    ),
                ),
                None => self.wf_issue(
                    format!("inputs.{name}"),
                    "input schema must declare a type".to_string(),
                ),
            }
            // An invalid type is already reported above.
            if f.schema["type"]
                .as_str()
                .is_some_and(|t| INPUT_TYPES.contains(&t))
                && let Some(message) = input_field_issue(f)
            {
                self.wf_issue(format!("inputs.{name}"), message);
            }
        }
    }

    // -- A. graph: ids, needs, cycles -----------------------------------------

    fn collect_steps(&mut self, steps: &'a [StepDef]) {
        for s in steps {
            // Ids name directories under steps/ and the `id.N` keys of loop
            // and foreach iterations: no path separators, no dots.
            if s.id.is_empty()
                || !s
                    .id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                self.wf_issue(
                    "steps".to_string(),
                    format!(
                        "step id '{}' must use only letters, digits, '-' and '_'",
                        s.id
                    ),
                );
            }
            if self.steps_by_id.contains_key(&s.id) {
                self.wf_issue("steps".to_string(), format!("duplicate step id '{}'", s.id));
            } else {
                self.steps_by_id.insert(s.id.clone(), s);
            }
            if let Some(body) = s.body() {
                self.collect_steps(body);
            }
        }
    }

    /// One scope = the top-level steps, or the body of one loop or foreach.
    /// Needs of a step only see the steps of its own scope; bodies recurse.
    fn check_scope(&mut self, steps: &'a [StepDef]) {
        let ids: BTreeSet<&str> = steps.iter().map(|s| s.id.as_str()).collect();
        for s in steps {
            for need in &s.needs {
                if !ids.contains(need.as_str()) {
                    self.wf_issue(format!("steps.{}.needs", s.id), describe_unknown_need(need));
                }
            }
        }
        if let Some(cycle) = find_cycle(steps) {
            self.wf_issue(format!("steps.{}.needs", cycle[0]), describe_cycle(&cycle));
        }
        for s in steps {
            if let Some(body) = s.body() {
                self.check_scope(body);
            }
        }
    }

    // -- A.5-7 + B.13-15: per-step shape ---------------------------------------

    /// The shape of each step: exactly one of `uses`, `loop`, `foreach` or
    /// `workflow`; no foreach inside a loop or foreach, no loop or approval
    /// inside a foreach; `session: continue` only on agents directly in a
    /// loop; overrides that do nothing on a workflow step.
    fn check_step_shape(&mut self, steps: &'a [StepDef], nest: Nest) {
        for s in steps {
            // A workflow step's `uses` names nothing: the shape issue says
            // the step has both, and no node message follows it.
            let node = self.node_of(s);
            let uses_field = format!("steps.{}.uses", s.id);
            // A workflow step with another kind declared reports it at
            // `steps.<id>.workflow`; nothing of the `uses` arms applies.
            let kinds = [
                !s.uses.is_empty(),
                s.loop_.is_some(),
                s.foreach.is_some(),
                s.workflow.is_some(),
            ];
            if s.workflow.is_some() && kinds.iter().filter(|k| **k).count() > 1 {
                self.wf_issue(
                    format!("steps.{}.workflow", s.id),
                    format!(
                        "step '{}' must have exactly one of uses, loop, foreach or workflow",
                        s.id
                    ),
                );
            } else if !s.workflow.is_some() {
                match (s.uses.is_empty(), s.loop_.is_some(), s.foreach.is_some()) {
                    (false, true, false) => self.wf_issue(
                        uses_field.clone(),
                        "loop step must not declare uses; its subgraph lives in loop.steps"
                            .to_string(),
                    ),
                    (false, false, true) => self.wf_issue(
                        uses_field.clone(),
                        "foreach step must not declare uses; its subgraph lives in foreach.steps"
                            .to_string(),
                    ),
                    (true, true, false) | (true, false, true) => {}
                    (false, false, false) => {
                        if node.is_none() {
                            self.wf_issue(
                                uses_field.clone(),
                                format!("uses references unknown node '{}'", s.uses),
                            );
                        }
                    }
                    _ => self.wf_issue(
                        uses_field.clone(),
                        format!(
                            "step '{}' must have exactly one of uses, loop, foreach or workflow",
                            s.id
                        ),
                    ),
                }
            }

            if s.foreach.is_some() && nest != Nest::Top {
                self.wf_issue(
                    format!("steps.{}.foreach", s.id),
                    "foreach cannot be nested inside a loop or another foreach".to_string(),
                );
            }
            if s.loop_.is_some() && nest == Nest::Loop {
                self.wf_issue(
                    format!("steps.{}.loop", s.id),
                    "loop cannot be nested inside another loop".to_string(),
                );
            }
            if nest == Nest::Foreach {
                if s.loop_.is_some() {
                    self.wf_issue(
                        format!("steps.{}.loop", s.id),
                        "loop cannot be nested inside a foreach".to_string(),
                    );
                }
                if node.map(|n| n.kind()) == Some(NodeKind::Approval) {
                    self.wf_issue(
                        uses_field.clone(),
                        "approval steps cannot run inside a foreach".to_string(),
                    );
                }
                if let Some(NodeDef::Agent(a)) = node
                    && a.ask.or(self.lw.def.defaults.ask).unwrap_or(false)
                {
                    self.wf_issue(
                        uses_field,
                        "agents that may ask (ask: true) cannot run inside a foreach".to_string(),
                    );
                }
                if let Some(name) = s.workflow.as_deref()
                    && self.called.may_wait(name)
                {
                    self.wf_issue(
                        format!("steps.{}.workflow", s.id),
                        format!(
                            "workflow '{name}' may wait on a person (approval or ask: true); it cannot run inside a foreach"
                        ),
                    );
                }
            }

            if s.session == Some(SessionPolicy::Continue) {
                if node.map(|n| n.kind()) != Some(NodeKind::Agent) {
                    self.wf_issue(
                        format!("steps.{}.session", s.id),
                        "session: continue is only valid on agent steps".to_string(),
                    );
                }
                if nest != Nest::Loop {
                    self.wf_issue(
                        format!("steps.{}.session", s.id),
                        "session: continue is only valid inside a loop".to_string(),
                    );
                }
            }
            if s.workdir.is_some() && (s.loop_.is_some() || s.foreach.is_some()) {
                self.wf_issue(
                    format!("steps.{}.workdir", s.id),
                    "workdir is only valid on steps with uses or workflow".to_string(),
                );
            }
            if s.workflow.is_some() {
                if let Some(m) = &s.overrides.model {
                    self.wf_issue(
                        format!("steps.{}.model", s.id),
                        format!("model override '{m}' has no effect on a workflow step"),
                    );
                }
                if s.overrides.thinking.is_some() {
                    self.wf_issue(
                        format!("steps.{}.thinking", s.id),
                        "thinking override has no effect on a workflow step".to_string(),
                    );
                }
                if s.overrides.limits.is_some() {
                    self.wf_issue(
                        format!("steps.{}.limits", s.id),
                        "limits have no effect on a workflow step".to_string(),
                    );
                }
            }
            self.check_thinking(
                format!("steps.{}.thinking", s.id),
                s.overrides.thinking.as_deref(),
            );
            if let Some(n) = node.filter(|n| n.kind() != NodeKind::Agent) {
                if let Some(m) = &s.overrides.model {
                    self.wf_issue(
                        format!("steps.{}.model", s.id),
                        format!(
                            "model override '{m}' has no effect on a {} step",
                            kind_name(n)
                        ),
                    );
                }
                if s.overrides.thinking.is_some() {
                    self.wf_issue(
                        format!("steps.{}.thinking", s.id),
                        "thinking override has no effect on a script or approval step".to_string(),
                    );
                }
            }

            if let Some(l) = &s.loop_ {
                if l.max_iterations == 0 {
                    self.wf_issue(
                        format!("steps.{}.loop.max_iterations", s.id),
                        "max_iterations must be at least 1".to_string(),
                    );
                }
                self.check_step_shape(&l.steps, Nest::Loop);
            }
            if let Some(f) = &s.foreach {
                if f.concurrency == Some(0) {
                    self.wf_issue(
                        format!("steps.{}.foreach.concurrency", s.id),
                        "must be at least 1".to_string(),
                    );
                }
                self.check_step_shape(&f.steps, Nest::Foreach);
            }
        }
    }
    /// Every `workflow:` step: the name must be a plain folder name, the
    /// workflow must exist and load, a cycle through this workflow is
    /// reported once at the step that starts it, and the workflow must
    /// declare `result`. First rule that applies wins, one issue per step.
    fn check_calls(&mut self) {
        // A cycle through this workflow is reported at the step whose call
        // enters it: the second name of the closed path. `(next, message)`,
        // computed once — the cycle, when it exists, always has both.
        let cycle_start: Option<(String, String)> = self
            .called
            .cycle_through(self.lw)
            .as_ref()
            .and_then(|path| {
                path.get(1).map(|next| {
                    (
                        next.clone(),
                        format!(
                            "workflow call cycle: {}",
                            path.iter()
                                .map(|n| format!("'{n}'"))
                                .collect::<Vec<_>>()
                                .join(" -> ")
                        ),
                    )
                })
            });
        let mut cycle_reported = false;
        for (step, name) in self.lw.def.calls() {
            let field = format!("steps.{step}.workflow");
            if !calls::valid_name(name) {
                self.wf_issue(
                    field,
                    format!("workflow name '{name}' must use only letters, digits, '-' and '_'"),
                );
                continue;
            }
            if let Some(err) = self.called.failed.get(name) {
                self.wf_issue(
                    field,
                    match err {
                        CallError::NotFound => format!("workflow '{name}' not found"),
                        CallError::Load(m) => format!("workflow '{name}' failed to load: {m}"),
                    },
                );
                continue;
            }
            if let Some((next, message)) = &cycle_start
                && !cycle_reported
                && next == name
            {
                self.wf_issue(field, message.clone());
                cycle_reported = true;
                continue;
            }
            if self
                .called
                .workflows
                .get(name)
                .is_some_and(|wf| wf.def.result.is_none())
            {
                self.wf_issue(
                    field,
                    format!("workflow '{name}' declares no result step; it cannot be called"),
                );
            }
        }
    }

    /// The root's `result:` names a top-level step that runs a node
    /// (`uses`) or calls another workflow (`workflow`).
    fn check_result(&mut self) {
        let Some(id) = self.lw.def.result.as_deref() else {
            return;
        };
        let Some(step) = self.steps_by_id.get(id) else {
            self.wf_issue(
                "result".to_string(),
                format!("result references unknown step '{id}'"),
            );
            return;
        };
        let top_level = self.lw.def.steps.iter().any(|s| s.id == id);
        if !top_level {
            self.wf_issue(
                "result".to_string(),
                format!("result must name a top-level step; '{id}' is inside a loop or foreach"),
            );
        } else if step.loop_.is_some() || step.foreach.is_some() {
            self.wf_issue(
                "result".to_string(),
                format!(
                    "result must name a step with uses or workflow; '{id}' is a loop or foreach"
                ),
            );
        }
    }

    // -- B.8-12: node contracts -------------------------------------------------

    fn check_nodes(&mut self, pi_mcp: Option<&crate::keel_home::PiMcp>) {
        for node in self.lw.nodes.values() {
            let file = node.path().display().to_string();
            for (name, field) in node.inputs() {
                if let Some(message) = input_field_issue(field) {
                    self.issue(file.clone(), format!("inputs.{name}"), message);
                }
            }
            let schema = match node {
                NodeDef::Agent(a) => Some(&a.output_schema),
                NodeDef::Script(s) => s.output_schema.as_ref(),
                NodeDef::Approval(_) => None,
            };
            if let Some(message) = schema.and_then(schema_issue) {
                self.issue(file.clone(), "output_schema".to_string(), message);
            }
            match node {
                NodeDef::Script(s) => {
                    match &s.script {
                        None => self.issue(
                            file.clone(),
                            "script".to_string(),
                            "script is required".to_string(),
                        ),
                        Some(script)
                            if script.is_absolute()
                                || script.components().any(|c| c == Component::ParentDir) =>
                        {
                            self.issue(
                                file.clone(),
                                "script".to_string(),
                                format!(
                                    "script must be a file inside the node folder, not {}",
                                    script.display()
                                ),
                            )
                        }
                        Some(_) => {
                            if let Some(path) = s.script_path().filter(|p| !p.is_file()) {
                                self.issue(
                                    file.clone(),
                                    "script".to_string(),
                                    format!("script file not found: {}", path.display()),
                                );
                            }
                        }
                    }
                    // BTreeMap order: the first name of a clash is reported
                    // against the later one.
                    let mut by_env: BTreeMap<String, &String> = BTreeMap::new();
                    for name in s.inputs.keys() {
                        let env = crate::exec_script::input_env_name(name);
                        if let Some(first) = by_env.get(&env) {
                            self.issue(
                                file.clone(),
                                "inputs".to_string(),
                                format!(
                                    "inputs '{first}' and '{name}' both reach the script as {env}"
                                ),
                            );
                        } else {
                            by_env.insert(env, name);
                        }
                    }
                    if s.output_format == OutputFormat::Json && s.output_schema.is_none() {
                        self.issue(
                            file,
                            "output_schema".to_string(),
                            "output_format: json requires output_schema".to_string(),
                        );
                    }
                }
                NodeDef::Agent(a) => {
                    self.check_agent_mcp(a, pi_mcp);
                    if a.tools
                        .as_ref()
                        .is_some_and(|tools| tools.iter().any(|t| t == "keel_submit"))
                    {
                        self.issue(
                            file.clone(),
                            "tools".to_string(),
                            "keel_submit is always included; remove it from tools".to_string(),
                        );
                    }
                    for tool in a.tools.iter().flatten().filter(|t| *t != "keel_submit") {
                        if !TOOLS.contains(&tool.as_str()) {
                            let hint = if tool == "keel_ask" {
                                "set ask: true instead".to_string()
                            } else if tool.starts_with("mcp__") {
                                "list MCP tools under mcp: instead".to_string()
                            } else {
                                format!("expected {}", TOOLS.join(", "))
                            };
                            self.issue(
                                file.clone(),
                                "tools".to_string(),
                                format!("unknown tool '{tool}' ({hint})"),
                            );
                        }
                    }
                    self.check_skills(a);
                    self.check_exits(&file, &a.exits);
                }
                NodeDef::Approval(a) => {
                    self.check_exits(&file, &a.exits);
                    for exit in &a.exits {
                        if RESERVED_EXITS.contains(&exit.as_str()) {
                            self.issue(
                                file.clone(),
                                "exits".to_string(),
                                format!("'{exit}' is reserved by the runtime"),
                            );
                        }
                    }
                }
            }
        }
    }

    /// The exits an agent or a person picks from: at least one, each once.
    fn check_exits(&mut self, file: &str, exits: &[String]) {
        if exits.is_empty() {
            self.issue(
                file.to_string(),
                "exits".to_string(),
                "exits must not be empty".to_string(),
            );
        }
        let mut seen = BTreeSet::new();
        for exit in exits {
            if !seen.insert(exit) {
                self.issue(
                    file.to_string(),
                    "exits".to_string(),
                    format!("duplicate exit '{exit}'"),
                );
            }
        }
    }

    /// An agent's `skills:`: each exists, and a relative one stays inside
    /// the workflow folder — a run works on a copy of it, from which any
    /// path outside leads nowhere.
    fn check_skills(&mut self, a: &AgentDef) {
        let home = std::env::var_os("HOME");
        for skill in &a.skills {
            let relative = !skill.starts_with("~/") && !Path::new(skill).is_absolute();
            let message = if relative && leaves_workflow(Path::new(skill)) {
                format!(
                    "skill '{skill}' is outside the workflow folder; copy it in, or use ~/ or an absolute path"
                )
            } else {
                let path =
                    crate::exec_pi::resolve_skill(&a.path, skill, home.as_deref().map(Path::new));
                if path.exists() {
                    continue;
                }
                format!("skill not found: {}", path.display())
            };
            self.issue(a.path.display().to_string(), "skills".to_string(), message);
        }
    }

    /// Every `limits:`: costs that are amounts, and counts of at least 1.
    fn check_limits(&mut self) {
        const COST: &str = "must be 0 or more";
        const COUNT: &str = "must be at least 1";
        let bad_cost = |cost: f64| !(cost >= 0.0 && cost.is_finite());
        let of = |limits: &model::Limits| {
            [
                ("timeout_min", limits.timeout_min == 0, COUNT),
                ("max_attempts", limits.max_attempts == 0, COUNT),
                ("cost_usd", limits.cost_usd.is_some_and(bad_cost), COST),
            ]
            .into_iter()
            .filter(|(_, bad, _)| *bad)
            .map(|(field, _, message)| (field, message))
            .collect::<Vec<_>>()
        };
        let lw = self.lw;
        let run = &lw.def.limits;
        if bad_cost(run.cost_usd) {
            self.wf_issue("limits.cost_usd".to_string(), COST.to_string());
        }
        if run.concurrency == 0 {
            self.wf_issue("limits.concurrency".to_string(), COUNT.to_string());
        }
        for (field, message) in lw.def.defaults.limits.iter().flat_map(of) {
            self.wf_issue(format!("defaults.limits.{field}"), message.to_string());
        }
        let steps: Vec<&'a StepDef> = self.steps_by_id.values().copied().collect();
        for s in steps {
            for (field, message) in s.overrides.limits.iter().flat_map(of) {
                self.wf_issue(
                    format!("steps.{}.limits.{field}", s.id),
                    message.to_string(),
                );
            }
        }
        for node in lw.nodes.values() {
            let limits = match node {
                NodeDef::Agent(a) => a.limits.as_ref(),
                NodeDef::Script(s) => s.limits.as_ref(),
                NodeDef::Approval(_) => None,
            };
            for (field, message) in limits.into_iter().flat_map(of) {
                self.issue(
                    node.path().display().to_string(),
                    format!("limits.{field}"),
                    message.to_string(),
                );
            }
        }
    }

    /// A step may read, in `with:`, `workdir:` and `foreach.items`, only
    /// steps that have ended when it starts: those its `needs` lead to, its
    /// own or those of the loop or foreach around it. (A `when` waits for
    /// what it reads, so what it names counts as well.)
    fn check_ref_order(&mut self) {
        let mut parent: BTreeMap<&str, &str> = BTreeMap::new();
        for s in self.steps_by_id.values() {
            for b in s.body().unwrap_or_default() {
                parent.insert(&b.id, &s.id);
            }
        }
        let mut found = Vec::new();
        for s in self.steps_by_id.values() {
            let ended = self.ended_before(s, &parent);
            let mut seen = BTreeSet::new();
            for (field, text) in expression_fields(s) {
                if field.ends_with(".when") || field.ends_with(".loop.until") {
                    continue;
                }
                for r in referenced_steps(text) {
                    if !self.steps_by_id.contains_key(&r)
                        || ended.contains(r.as_str())
                        || !seen.insert(r.clone())
                    {
                        continue;
                    }
                    let (own, of_ref) = (parent.get(s.id.as_str()), parent.get(r.as_str()));
                    // Reading into a foreach from outside is reported by
                    // `check_foreach_refs`.
                    if of_ref
                        .is_some_and(|p| own != Some(p) && self.steps_by_id[*p].foreach.is_some())
                    {
                        continue;
                    }
                    let why = format!("step '{r}' may not have ended when '{}' starts", s.id);
                    let (needer, need) = match (own, of_ref) {
                        (a, b) if a == b => (s.id.as_str(), r.as_str()),
                        (Some(own), of_ref) => (*own, of_ref.copied().unwrap_or(&r)),
                        (None, of_ref) => (s.id.as_str(), of_ref.copied().unwrap_or(&r)),
                    };
                    let message = if needer == need {
                        format!("{why}: a step cannot read itself or the loop or foreach it is in")
                    } else {
                        format!("{why}: add '{need}' to the needs of '{needer}'")
                    };
                    found.push((field.clone(), message));
                }
            }
        }
        for (field, message) in found {
            self.wf_issue(field, message);
        }
    }

    /// The steps that have ended when `step` starts, bodies included.
    fn ended_before(&self, step: &'a StepDef, parent: &BTreeMap<&str, &str>) -> BTreeSet<&'a str> {
        let mut ended = BTreeSet::new();
        let mut visited = BTreeSet::new();
        let mut queue = vec![step];
        while let Some(at) = queue.pop() {
            if !visited.insert(at.id.as_str()) {
                continue;
            }
            // What the loop or foreach around it waited for has ended too.
            if let Some(around) = parent.get(at.id.as_str()) {
                queue.push(self.steps_by_id[*around]);
            }
            let read = at.when.as_deref().map(referenced_steps).unwrap_or_default();
            for id in at.needs.iter().chain(&read) {
                if let Some(&before) = self.steps_by_id.get(id) {
                    ended.insert(before.id.as_str());
                    ended.extend(
                        before
                            .body()
                            .unwrap_or_default()
                            .iter()
                            .map(|b| b.id.as_str()),
                    );
                    queue.push(before);
                }
            }
        }
        ended
    }

    /// An agent's `mcp:` servers: every listed server must name at least one
    /// tool pattern, and — when pi's MCP config is known — be a key of its
    /// `mcpServers`.
    fn check_agent_mcp(&mut self, a: &AgentDef, pi_mcp: Option<&crate::keel_home::PiMcp>) {
        for (name, patterns) in &a.mcp {
            if patterns.is_empty() {
                self.issue(
                    a.path.display().to_string(),
                    "mcp".to_string(),
                    format!("server '{name}' lists no tools"),
                );
            }
        }
        let Some(pi_mcp) = pi_mcp.filter(|_| !a.mcp.is_empty()) else {
            return;
        };
        let file = a.path.display().to_string();
        let path = pi_mcp.path.display().to_string();
        match &pi_mcp.servers {
            Err(e) => self.issue(file, "mcp".to_string(), format!("{path}: {e}")),
            Ok(servers) => {
                for name in a.mcp.keys() {
                    if !servers.contains(name) {
                        self.issue(
                            file.clone(),
                            "mcp".to_string(),
                            format!("server '{name}' is not in pi's MCP config ({path})"),
                        );
                    }
                }
            }
        }
    }

    // -- C.16-21: templates against the canonical context ----------------------

    /// Render the string `with` values of a step against `ctx` and return
    /// them keyed by input name (non-strings pass through as literals).
    /// A value that fails strict rendering maps to `None`; the caller has
    /// already reported it as an issue.
    fn rendered_with(&self, s: &StepDef, ctx: &Ctx) -> BTreeMap<String, Option<Value>> {
        s.with
            .iter()
            .map(|(k, v)| (k.clone(), render_value(v, ctx).ok()))
            .collect()
    }

    /// The inputs a node body sees, as at run time: for each input the
    /// node declares, the step's `with` value (rendered when it is a
    /// template), else the input's `default`, else `sample_from(schema)`.
    /// Workflow inputs are not visible: a body reads only its node's own.
    fn node_input_samples(
        &self,
        inputs: &InputSpec,
        with: &BTreeMap<String, Option<Value>>,
    ) -> Value {
        let mut obj = Map::new();
        for (name, f) in inputs {
            let sample = match with.get(name) {
                Some(Some(v)) => v.clone(),
                Some(None) => sample_from(&f.schema),
                None => f.default.clone().unwrap_or_else(|| sample_from(&f.schema)),
            };
            obj.insert(name.clone(), sample);
        }
        Value::Object(obj)
    }

    fn check_templates(&mut self, steps: &'a [StepDef], enclosing: Enclosing<'a>) {
        for s in steps {
            // Workflow-level context: `when` sees the workflow's inputs.
            let ctx = self.ctx_for(&enclosing);

            // The node's context overlays the node's own inputs (fed by
            // this step's `with`) on top, since the runtime renders
            // `with` values and the node body against node inputs. A
            // workflow step has no node context and no body; its `with`
            // is checked against the called workflow's inputs instead.
            let node = self.node_of(s);
            let node_ctx = node.map(|node| {
                let mut c = self.ctx_for(&enclosing);
                c.inputs = self.node_input_samples(node.inputs(), &self.rendered_with(s, &ctx));
                // A node body only sees `inputs`, `run` and — inside a loop,
                // where `session: continue` re-renders the same body each
                // iteration — `loop` (spec: template context table); `steps`
                // is workflow-level and must not leak into body validation
                // as a false negative.
                c.steps = serde_json::Value::Null;
                c
            });

            for (k, v) in &s.with {
                if let Err(e) = render_value(v, &ctx) {
                    self.wf_issue(format!("steps.{}.with.{k}", s.id), e.to_string());
                }
            }
            if let Some(tpl) = &s.workdir
                && let Err(e) = render_strict(tpl, &ctx)
            {
                self.wf_issue(format!("steps.{}.workdir", s.id), e.to_string());
            }
            if let Some(when) = &s.when
                && let Err(e) = eval_expr(when, &ctx)
            {
                self.wf_issue(format!("steps.{}.when", s.id), e.to_string());
            }

            if let Some(node) = node {
                for (field, message) in with_issues(s, node.inputs(), &format!("node {}", s.uses)) {
                    self.wf_issue(field, message);
                }

                let body = match node {
                    NodeDef::Agent(a) => Some(&a.body),
                    NodeDef::Approval(a) => Some(&a.body),
                    NodeDef::Script(_) => None,
                };
                if let (Some(body), Some(ctx)) = (body, &node_ctx)
                    && let Err(e) = render_body(body, ctx, &self.lw.base_dir)
                {
                    self.issue(
                        node.path().display().to_string(),
                        "body".to_string(),
                        e.to_string(),
                    );
                }
            } else if let Some(name) = s.workflow.as_deref()
                && let Some(callee) = self.called.workflows.get(name)
            {
                // No check when the workflow did not load: `check_calls`
                // has already reported it.
                for (field, message) in
                    with_issues(s, &callee.def.inputs, &format!("workflow {name}"))
                {
                    self.wf_issue(field, message);
                }
            }

            if let Some(l) = &s.loop_ {
                let until_ctx = self.ctx_for(&Enclosing::Loop(&l.steps));
                if let Err(e) = eval_expr(&l.until, &until_ctx) {
                    self.wf_issue(format!("steps.{}.loop.until", s.id), e.to_string());
                }
                self.check_templates(&l.steps, Enclosing::Loop(&l.steps));
            }
            if let Some(f) = &s.foreach {
                let field = format!("steps.{}.foreach.items", s.id);
                match eval_value(&f.items, &ctx) {
                    Err(e) => self.wf_issue(field, e.to_string()),
                    Ok(Value::Array(_)) => {}
                    Ok(_) => {
                        self.wf_issue(field, "foreach.items must evaluate to a list".to_string())
                    }
                }
                let item = self.item_sample(f, &enclosing);
                self.check_templates(&f.steps, Enclosing::Foreach(item));
            }
        }
    }

    /// Templates and expressions outside a foreach must not name a step of
    /// its body: there is no single run of it to read. The foreach's own
    /// output (`steps.<f>.output[…].steps.<id>`) is the way in. `workdir`
    /// is left to [`Self::check_workdir`], which rejects any body step.
    fn check_foreach_refs(&mut self) {
        fn owners(steps: &[StepDef], foreach: Option<&str>, into: &mut BTreeMap<String, String>) {
            for s in steps {
                if let Some(f) = foreach {
                    into.insert(s.id.clone(), f.to_string());
                }
                if let Some(body) = s.body() {
                    let inner = if s.foreach.is_some() {
                        Some(s.id.as_str())
                    } else {
                        foreach
                    };
                    owners(body, inner, into);
                }
            }
        }
        fn walk(
            steps: &[StepDef],
            inside: Option<&str>,
            owner: &BTreeMap<String, String>,
            found: &mut Vec<(String, String)>,
        ) {
            for s in steps {
                for (field, text) in expression_fields(s) {
                    for r in referenced_steps(text) {
                        if let Some(f) = owner.get(&r).filter(|f| inside != Some(f.as_str())) {
                            found.push((
                                field.clone(),
                                format!("step '{r}' runs inside foreach '{f}': read it through steps.{f}.output"),
                            ));
                        }
                    }
                }
                if let Some(body) = s.body() {
                    let inner = if s.foreach.is_some() {
                        Some(s.id.as_str())
                    } else {
                        inside
                    };
                    walk(body, inner, owner, found);
                }
            }
        }
        let steps = &self.lw.def.steps;
        let mut owner = BTreeMap::new();
        owners(steps, None, &mut owner);
        let mut found = Vec::new();
        walk(steps, None, &owner, &mut found);
        for (field, message) in found {
            self.wf_issue(field, message);
        }
    }

    /// Every `steps.<id>` (and `loop.previous.<id>`) a template or
    /// expression names must be a step of the workflow, wherever it sits:
    /// evaluating against the canonical context misses a reference behind
    /// an `and`/`or` that short-circuits there.
    fn check_unknown_refs(&mut self) {
        fn walk(
            steps: &[StepDef],
            known: &BTreeMap<String, &StepDef>,
            found: &mut Vec<(String, String)>,
        ) {
            for s in steps {
                for (field, text) in expression_fields(s) {
                    let mut refs = referenced_steps(text);
                    refs.extend(referenced_previous_steps(text));
                    for r in refs.into_iter().filter(|r| !known.contains_key(r)) {
                        let message = format!("step '{r}' is not a step of this workflow");
                        if !found.contains(&(field.clone(), message.clone())) {
                            found.push((field.clone(), message));
                        }
                    }
                }
                if let Some(body) = s.body() {
                    walk(body, known, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.lw.def.steps, &self.steps_by_id, &mut found);
        for (field, message) in found {
            self.wf_issue(field, message);
        }
    }

    /// `workdir:` renders against the canonical context, names top-level
    /// steps only, and every step outside its launch-directory set depends
    /// on each step it names: otherwise that step could start before the
    /// directory exists and run somewhere else.
    fn check_workdir(&mut self) {
        let lw = self.lw;
        let def = &lw.def;
        let Some(tpl) = &def.workdir else { return };
        if let Err(e) = render_strict(tpl, &self.ctx_for(&Enclosing::Top)) {
            self.wf_issue("workdir".to_string(), e.to_string());
        }
        let top: BTreeSet<&str> = def.steps.iter().map(|s| s.id.as_str()).collect();
        let producers = def.workdir_producers();
        for p in &producers {
            if !top.contains(p.as_str()) && self.steps_by_id.contains_key(p) {
                self.wf_issue(
                    "workdir".to_string(),
                    format!(
                        "workdir must reference top-level steps; '{p}' is inside a loop or foreach"
                    ),
                );
            }
        }
        let launch = def.launch_dir_steps();
        let mut early: BTreeSet<(&str, &str)> = BTreeSet::new();
        for s in def
            .steps
            .iter()
            .filter(|s| !launch.contains(&s.id) && s.workdir.is_none())
        {
            let ancestors = def.ancestors(&s.id);
            for p in producers
                .iter()
                .filter(|p| top.contains(p.as_str()) && !ancestors.contains(*p))
            {
                early.insert((s.id.as_str(), p.as_str()));
            }
        }
        // Report where each chain starts — a step none of whose needs has
        // the same problem: fixing it fixes every step after it.
        for s in &def.steps {
            for p in &producers {
                if early.contains(&(s.id.as_str(), p.as_str()))
                    && !s
                        .needs
                        .iter()
                        .any(|n| early.contains(&(n.as_str(), p.as_str())))
                {
                    self.wf_issue(
                        format!("steps.{}.needs", s.id),
                        format!(
                            "step '{}' can start before '{p}', which sets workdir: add '{p}' to its needs, directly or through another step",
                            s.id
                        ),
                    );
                }
            }
        }
    }

    /// The canonical validation context: workflow inputs sampled, every
    /// step with exit "done" and a sample output, a fixed run; inside a
    /// loop its canonical `loop`, inside a foreach a sample `foreach`.
    fn ctx_for(&self, enclosing: &Enclosing<'a>) -> Ctx {
        Ctx {
            inputs: self.canon_inputs.clone(),
            run: RunCtx {
                id: "run".to_string(),
                artifacts: PathBuf::from("/artifacts"),
                workdir: PathBuf::from("/workdir"),
            },
            steps: self.canon_steps.clone(),
            loop_: match enclosing {
                Enclosing::Loop(body) => Some(self.loop_ctx(body)),
                _ => None,
            },
            foreach_: match enclosing {
                Enclosing::Foreach(item) => Some(ForeachCtx {
                    item: item.clone(),
                    index: 0,
                }),
                _ => None,
            },
        }
    }

    /// A sample `foreach.item`: the first element `items` evaluates to in
    /// the canonical context of `outer`, or `""` when that is not a
    /// non-empty list (reported elsewhere).
    fn item_sample(&self, f: &ForeachDef, outer: &Enclosing<'a>) -> Value {
        match eval_value(&f.items, &self.ctx_for(outer)) {
            Ok(Value::Array(items)) => items.into_iter().next().unwrap_or(json!("")),
            _ => json!(""),
        }
    }

    /// Canonical loop context for a step inside a loop: iteration 1 with
    /// a *sample* previous iteration — every body step with exit "done"
    /// and its sample output. `previous = {}` would make any
    /// `loop.previous.<id>` template fail strict rendering even though it
    /// is valid from iteration 2 on, so the sample keeps such workflows
    /// valid while still catching references to ids outside the body.
    fn loop_ctx(&self, body: &'a [StepDef]) -> LoopCtx {
        let mut previous = Map::new();
        for s in body {
            previous.insert(
                s.id.clone(),
                json!({ "exit": "done", "output": self.step_output_sample(s) }),
            );
        }
        LoopCtx {
            iteration: 1,
            previous: Value::Object(previous),
        }
    }

    fn wf_input_samples(&self) -> Value {
        let mut obj = Map::new();
        for (name, f) in &self.lw.def.inputs {
            let sample = f.default.clone().unwrap_or_else(|| sample_from(&f.schema));
            obj.insert(name.clone(), sample);
        }
        Value::Object(obj)
    }

    /// Sample `steps.<id>` for every step into `canon_steps`. A foreach's
    /// sample is one item: `[{ item, steps: { <id>: { exit, output } } }]`,
    /// whose `item` comes from evaluating `items` over the samples so far.
    /// One foreach may read another's output, so foreach samples are
    /// rebuilt once per foreach step: each pass settles at least one more
    /// link of any chain, whatever the order of the ids.
    fn build_step_samples(&mut self) {
        let mut obj = Map::new();
        for (id, step) in &self.steps_by_id {
            let output = if step.foreach.is_some() {
                json!([])
            } else {
                self.step_output_sample(step)
            };
            obj.insert(id.clone(), json!({ "exit": "done", "output": output }));
        }
        self.canon_steps = Value::Object(obj);
        let foreach_steps: Vec<&'a StepDef> = self
            .steps_by_id
            .values()
            .copied()
            .filter(|s| s.foreach.is_some())
            .collect();
        for _ in 0..foreach_steps.len() {
            for step in &foreach_steps {
                let Some(f) = &step.foreach else { continue };
                let body: Map<String, Value> = f
                    .steps
                    .iter()
                    .map(|b| {
                        (
                            b.id.clone(),
                            json!({ "exit": "done", "output": self.step_output_sample(b) }),
                        )
                    })
                    .collect();
                let sample =
                    json!([{ "item": self.item_sample(f, &Enclosing::Top), "steps": body }]);
                self.canon_steps[step.id.as_str()] = json!({ "exit": "done", "output": sample });
            }
        }
    }

    fn step_output_sample(&self, step: &StepDef) -> Value {
        if let Some(name) = step.workflow.as_deref() {
            return self
                .called
                .contract(name)
                .map(|c| c.output_sample)
                .unwrap_or_else(|| json!({}));
        }
        match self.node_of(step) {
            Some(node) => node_output_sample(node),
            None => json!({}),
        }
    }

    // -- D.22: exit literals in when/until --------------------------------------

    fn check_exit_literals(&mut self) {
        let steps: Vec<&'a StepDef> = self.steps_by_id.values().copied().collect();
        for s in steps {
            if let Some(when) = &s.when {
                self.check_exit_literals_in(when, &format!("steps.{}.when", s.id));
            }
            if let Some(l) = &s.loop_ {
                self.check_exit_literals_in(&l.until, &format!("steps.{}.loop.until", s.id));
            }
        }
    }

    /// Find `steps.<id>.exit == 'literal'` (or `!=`) comparisons — bare
    /// (`steps.go.exit`) and bracketed (`steps['approve-spec'].exit`), in
    /// either operand order (`x == steps.go.exit` too) — and check the
    /// literal against the step's declared exits (its node's, or the
    /// called workflow's contract) plus the reserved ones.
    /// A hand-rolled scan: the pattern is fixed and keel does not depend
    /// on a regex crate. Unknown steps are skipped here; the template
    /// checks report them.
    fn check_exit_literals_in(&mut self, expr: &str, field: &str) {
        self.check_exit_literals_rhs(expr, field);
        self.check_exit_literals_lhs(expr, field);
    }

    /// `steps.<id>.exit == 'literal'`: the step reference on the left.
    fn check_exit_literals_rhs(&mut self, expr: &str, field: &str) {
        let mut search = expr;
        while let Some(pos) = search.find("steps") {
            let after_steps = &search[pos + "steps".len()..];
            let tail = strip_sep(after_steps);
            let mut matched = false;
            if let Some((id, after_id)) = step_ref(tail)
                && let Some(after_exit) = after_id.strip_prefix(".exit")
                && let Some(literal) = literal_after_op(after_exit)
            {
                search = after_exit;
                matched = true;
                self.check_exit_literal(&id, &literal, field);
            }
            if !matched {
                // Skip this occurrence and keep scanning after it,
                // advancing by whole chars: `steps` may sit right
                // before a multi-byte one (e.g. `!= 'steps→'`).
                if tail.is_empty() {
                    break;
                }
                let skip = tail.chars().next().map_or(1, char::len_utf8);
                search = &tail[skip..];
            }
        }
    }

    /// `'literal' == steps.<id>.exit`: the step reference on the right.
    fn check_exit_literals_lhs(&mut self, expr: &str, field: &str) {
        for quote in ['\'', '"'] {
            let mut search = expr;
            while let Some(start) = search.find(quote) {
                let literal_start = &search[start + quote.len_utf8()..];
                let Some(end) = literal_start.find(quote) else {
                    break;
                };
                let literal = &literal_start[..end];
                let after_literal = &literal_start[end + quote.len_utf8()..];
                if let Some(after_op) = op_after_literal(after_literal) {
                    let tail = strip_sep(after_op.trim_start());
                    // strip_sep removes a '.' separator; the reference must
                    // still start with `steps`, not a bare id.
                    if let Some(after_steps) = tail.strip_prefix("steps") {
                        let tail = strip_sep(after_steps);
                        if let Some((id, after_id)) = step_ref(tail)
                            && after_id.strip_prefix(".exit").is_some()
                        {
                            self.check_exit_literal(&id, literal, field);
                        }
                    }
                }
                search = after_literal;
            }
        }
    }

    fn check_exit_literal(&mut self, id: &str, literal: &str, field: &str) {
        let Some(step) = self.steps_by_id.get(id) else {
            return;
        };
        // The declared exits of a workflow step are the contract of the
        // workflow it calls (which may be no contract at all: not loaded,
        // no `result`, a result chain that loops); a `uses` step declares
        // its node's exits. With neither, nothing is checked: reporting
        // every literal against an empty list would only echo the call's
        // or the `uses` reference's own issue.
        if let Some(name) = step.workflow.as_deref() {
            let Some(c) = self.called.contract(name) else {
                return;
            };
            let declared = c.exits.iter().map(String::as_str).collect::<Vec<&str>>();
            self.report_undeclared_exit(id, literal, field, &declared);
        } else if let Some(node) = self.node_of(step) {
            let declared = node.exits();
            self.report_undeclared_exit(id, literal, field, &declared);
        }
    }

    /// The one exit-literal check: `literal` must be declared, or reserved
    /// by the runtime.
    fn report_undeclared_exit(&mut self, id: &str, literal: &str, field: &str, declared: &[&str]) {
        if !declared.contains(&literal) && !RESERVED_EXITS.contains(&literal) {
            let message = format!(
                "'{literal}' is not a declared exit of step '{id}' (declared: {})",
                declared.join(", ")
            );
            self.wf_issue(field.to_string(), message);
        }
    }

    // -- E.24: models -------------------------------------------------------------

    fn check_models(&mut self, pi_models: Option<&[String]>) {
        let Some(models) = pi_models else {
            return;
        };
        let steps: Vec<&'a StepDef> = self.steps_by_id.values().copied().collect();
        for s in steps {
            let Some(node) = self.node_of(s) else {
                continue;
            };
            match model::resolve_step(node, &s.overrides, &self.lw.def.defaults) {
                Ok(r) => {
                    // pi matches patterns case-insensitively as substrings
                    // of `provider/model`.
                    if !r.model.is_empty()
                        && !models
                            .iter()
                            .any(|m| m.to_lowercase().contains(&r.model.to_lowercase()))
                    {
                        self.wf_issue(
                            format!("steps.{}.model", s.id),
                            format!("unknown model '{}' (not in pi --list-models)", r.model),
                        );
                    }
                }
                Err(e) => self.wf_issue(format!("steps.{}.model", s.id), format!("{e:#}")),
            }
        }
    }
}

/// `cycle in needs: 'a' -> 'b' -> 'a'` for a cycle from [`find_cycle`].
pub(crate) fn describe_cycle(cycle: &[String]) -> String {
    let path = cycle
        .iter()
        .map(|id| format!("'{id}'"))
        .collect::<Vec<_>>()
        .join(" -> ");
    format!("cycle in needs: {path}")
}

/// `needs references unknown step '<need>'`, for a need naming no step of
/// its scope.
pub(crate) fn describe_unknown_need(need: &str) -> String {
    format!("needs references unknown step '{need}'")
}

/// The sample output of a node that exists: an agent's `output_schema`
/// sampled; a json script's schema (or `{type: object}`) sampled; a text
/// script's `{stdout: "", stderr: ""}`; an approval's `{comment: null}`
/// (fixed by the spec).
pub fn node_output_sample(node: &NodeDef) -> Value {
    match node {
        NodeDef::Agent(a) => sample_from(&a.output_schema),
        NodeDef::Script(s) => match s.output_format {
            OutputFormat::Json => sample_from(
                s.output_schema
                    .as_ref()
                    .unwrap_or(&json!({ "type": "object" })),
            ),
            OutputFormat::Text => json!({ "stdout": "", "stderr": "" }),
        },
        // Approval output is fixed by the spec: { comment: string | null }.
        NodeDef::Approval(_) => json!({ "comment": null }),
    }
}

/// DFS over the `needs` edges of one scope; returns the first cycle as a
/// closed path (`a`, `b`, …, `a`) or `None`. Needs pointing outside the
/// scope (reported separately) are ignored here.
pub(crate) fn find_cycle(steps: &[StepDef]) -> Option<Vec<String>> {
    let adj: BTreeMap<&str, Vec<&str>> = steps
        .iter()
        .map(|s| (s.id.as_str(), s.needs.iter().map(String::as_str).collect()))
        .collect();
    let mut state: BTreeMap<&str, u8> = steps.iter().map(|s| (s.id.as_str(), 0)).collect();
    let mut path: Vec<&str> = Vec::new();
    for s in steps {
        if state.get(s.id.as_str()) == Some(&0)
            && let Some(cycle) = dfs_cycle(s.id.as_str(), &adj, &mut state, &mut path)
        {
            return Some(cycle.into_iter().map(str::to_string).collect());
        }
    }
    None
}

fn dfs_cycle<'a>(
    id: &'a str,
    adj: &BTreeMap<&'a str, Vec<&'a str>>,
    state: &mut BTreeMap<&'a str, u8>,
    path: &mut Vec<&'a str>,
) -> Option<Vec<&'a str>> {
    state.insert(id, 1);
    path.push(id);
    if let Some(needs) = adj.get(id) {
        for n in needs {
            match state.get(n) {
                Some(0) => {
                    if let Some(cycle) = dfs_cycle(n, adj, state, path) {
                        return Some(cycle);
                    }
                }
                Some(1) => {
                    let start = path.iter().position(|p| *p == *n).expect("node on path");
                    let mut cycle = path[start..].to_vec();
                    cycle.push(n);
                    return Some(cycle);
                }
                _ => {}
            }
        }
    }
    path.pop();
    state.insert(id, 2);
    None
}

/// The step's templates and expressions with the field each sits in:
/// the strings in `with:` values, `when`, `workdir`, `loop.until` and `foreach.items`.
fn expression_fields(s: &StepDef) -> Vec<(String, &str)> {
    let mut texts: Vec<(String, &str)> = s
        .with
        .iter()
        .flat_map(|(k, v)| {
            strings_in(v)
                .into_iter()
                .map(move |t| (format!("steps.{}.with.{k}", s.id), t))
        })
        .collect();
    if let Some(tpl) = &s.workdir {
        texts.push((format!("steps.{}.workdir", s.id), tpl));
    }
    if let Some(when) = &s.when {
        texts.push((format!("steps.{}.when", s.id), when));
    }
    if let Some(l) = &s.loop_ {
        texts.push((format!("steps.{}.loop.until", s.id), &l.until));
    }
    if let Some(f) = &s.foreach {
        texts.push((format!("steps.{}.foreach.items", s.id), &f.items));
    }
    texts
}

/// Why `schema` is no valid JSON Schema.
fn schema_issue(schema: &Value) -> Option<String> {
    let e = jsonschema::validator_for(schema).err()?;
    let at = e.instance_path().to_string();
    let at = if at.is_empty() {
        String::new()
    } else {
        format!(" at {at}")
    };
    Some(format!("invalid JSON Schema{at}: {e}"))
}

/// What is wrong with an input's declaration: its schema, or a default the
/// schema rejects.
fn input_field_issue(field: &model::InputField) -> Option<String> {
    schema_issue(&field.schema).or_else(|| {
        let e = field.accept(field.default.clone()?).err()?;
        Some(format!("the default does not match the schema: {e}"))
    })
}

/// Whether a path relative to a node's folder (`nodes/<node>/`, two levels
/// into the workflow) leaves the workflow folder.
fn leaves_workflow(path: &Path) -> bool {
    let mut depth = 2i32;
    path.components().any(|c| {
        match c {
            Component::ParentDir => depth -= 1,
            Component::Normal(_) => depth += 1,
            _ => {}
        }
        depth < 0
    })
}

/// A step's `with:` against `inputs` (a node's or a called workflow's):
/// every extra key is unknown, every input without a `default` the step
/// does not pass is missing. `target` is what the messages name —
/// `node <uses>` or `workflow <name>`.
fn with_issues(step: &StepDef, inputs: &InputSpec, target: &str) -> Vec<(String, String)> {
    let mut issues = Vec::new();
    for (k, v) in &step.with {
        let field = format!("steps.{}.with.{k}", step.id);
        match inputs.get(k) {
            None => issues.push((field, format!("unknown input '{k}' for {target}"))),
            // What a template gives is only known, and checked, when the
            // step starts; a broken schema is the declaration's issue.
            Some(input) => {
                if !strings_in(v).into_iter().any(is_template)
                    && schema_issue(&input.schema).is_none()
                    && let Err(e) = input.accept(v.clone())
                {
                    issues.push((field, format!("{e} (input '{k}' of {target})")));
                }
            }
        }
    }
    for (name, f) in inputs {
        if f.default.is_none() && !step.with.contains_key(name) {
            issues.push((
                format!("steps.{}.with", step.id),
                format!("missing input '{name}' for {target}"),
            ));
        }
    }
    issues
}

fn kind_name(node: &NodeDef) -> &'static str {
    match node.kind() {
        NodeKind::Agent => "agent",
        NodeKind::Approval => "approval",
        NodeKind::Script => "script",
    }
}

/// After `.exit` (with optional whitespace): `==`/`!=` then a quoted
/// literal. Returns the literal's contents.
fn literal_after_op(after_exit: &str) -> Option<String> {
    let after_op = after_exit
        .trim_start()
        .strip_prefix("==")
        .or_else(|| after_exit.trim_start().strip_prefix("!="))?;
    let after_quote = after_op.trim_start();
    for quote in ['\'', '"'] {
        if let Some(literal_start) = after_quote.strip_prefix(quote) {
            if let Some(end) = literal_start.find(quote) {
                return Some(literal_start[..end].to_string());
            }
            return None;
        }
    }
    None
}

/// After a literal (with optional whitespace): the comparison operator.
fn op_after_literal(after_literal: &str) -> Option<&str> {
    let t = after_literal.trim_start();
    t.strip_prefix("==").or_else(|| t.strip_prefix("!="))
}
