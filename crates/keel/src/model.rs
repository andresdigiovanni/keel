//! Domain model for workflows, steps and nodes, deserialized from the YAML
//! the user writes (`workflow.yaml` and each node's `NODE.md` frontmatter).
//!
//! Data and value resolution only. Loading — which fills `path` and `body` —
//! lives in the loader; static checks live in validate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

/// Effective values for one step, resolved by [`resolve_step`].
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub model: String,
    pub thinking: Option<String>,
    pub limits: Limits,
    /// Whether the agent may ask the person (`ask: true` on the node or
    /// `defaults.ask`); always false for script and approval nodes.
    pub ask: bool,
}

/// Resolve the effective model, thinking and limits for a step.
///
/// Model and thinking live only in `workflow.yaml`: step > workflow
/// default. Limits: node field > step override > workflow default > plan
/// default. For script and approval nodes the model is empty and
/// model/thinking are ignored; validate reports those, not this function.
/// Node limits apply to every node kind. The caller wraps any error with
/// its file and node name.
pub fn resolve_step(
    node: &NodeDef,
    step_overrides: &StepOverrides,
    wf_defaults: &Defaults,
) -> Result<Resolved> {
    let node_limits = match node {
        NodeDef::Agent(a) => a.limits.as_ref(),
        NodeDef::Script(s) => s.limits.as_ref(),
        NodeDef::Approval(_) => None,
    };

    let model = match node {
        NodeDef::Agent(_) => step_overrides
            .model
            .as_ref()
            .or(wf_defaults.model.as_ref())
            .cloned()
            .with_context(|| "no model resolved for agent node")?,
        _ => String::new(),
    };

    let thinking = match node {
        NodeDef::Agent(_) => step_overrides
            .thinking
            .as_ref()
            .or(wf_defaults.thinking.as_ref())
            .cloned(),
        _ => None,
    };

    let mut limits = Limits::default();
    // Field by field, most specific level first. Only fields a level
    // explicitly set count, so a value equal to the plan default still
    // wins when it was actually written.
    for level in [
        node_limits,
        step_overrides.limits.as_ref(),
        wf_defaults.limits.as_ref(),
    ] {
        limits.overlay_timeout_min(level);
        limits.overlay_max_attempts(level);
        limits.overlay_cost_usd(level);
    }

    let ask = match node {
        NodeDef::Agent(a) => a.ask.or(wf_defaults.ask).unwrap_or(false),
        _ => false,
    };

    Ok(Resolved {
        model,
        thinking,
        limits,
        ask,
    })
}

impl Limits {
    /// Take `timeout_min` from `upper` if it set the field and no more
    /// specific level did.
    fn overlay_timeout_min(&mut self, upper: Option<&Self>) {
        if self.set_timeout_min {
            return;
        }
        if let Some(u) = upper.filter(|u| u.set_timeout_min) {
            self.timeout_min = u.timeout_min;
            self.set_timeout_min = true;
        }
    }

    /// Take `max_attempts` from `upper` if it set the field and no more
    /// specific level did.
    fn overlay_max_attempts(&mut self, upper: Option<&Self>) {
        if self.set_max_attempts {
            return;
        }
        if let Some(u) = upper.filter(|u| u.set_max_attempts) {
            self.max_attempts = u.max_attempts;
            self.set_max_attempts = true;
        }
    }

    /// Take `cost_usd` from `upper` if it set the field and no more
    /// specific level did.
    fn overlay_cost_usd(&mut self, upper: Option<&Self>) {
        if self.set_cost_usd {
            return;
        }
        if let Some(u) = upper.filter(|u| u.set_cost_usd) {
            self.cost_usd = u.cost_usd;
            self.set_cost_usd = true;
        }
    }
}

/// The kind of a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Agent,
    Approval,
    Script,
}

/// `session:` policy of a step; `continue` is the only value so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum SessionPolicy {
    #[serde(rename = "continue")]
    Continue,
}

/// `output_format:` of a script node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
}

/// Inputs of a workflow or node: name → JSON Schema with optional default.
pub type InputSpec = BTreeMap<String, InputField>;

/// One input declaration. Every key other than `default` is schema content
/// (`type`, `properties`, …), so the schema is the flattened remainder of
/// the map and unknown keys are schema keys, not errors.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct InputField {
    #[serde(flatten)]
    pub schema: serde_json::Value,
    pub default: Option<serde_json::Value>,
}

impl InputField {
    /// Whether the input declares one type other than `string`: text given
    /// for it is read as JSON.
    pub fn reads_json(&self) -> bool {
        self.schema
            .get("type")
            .and_then(|t| t.as_str())
            .is_some_and(|t| t != "string")
    }

    /// `value` as a node gets it: text for an input that is no string is
    /// read as JSON, and the result must satisfy the schema.
    pub fn accept(&self, value: serde_json::Value) -> Result<serde_json::Value, String> {
        let value = match value {
            serde_json::Value::String(s) if self.reads_json() => {
                serde_json::from_str(&s).unwrap_or(serde_json::Value::String(s))
            }
            other => other,
        };
        let validator = jsonschema::validator_for(&self.schema).map_err(|e| e.to_string())?;
        match validator.validate(&value) {
            Ok(()) => Ok(value),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDef {
    pub description: Option<String>,
    #[serde(default)]
    pub inputs: InputSpec,
    #[serde(default)]
    pub defaults: Defaults,
    #[serde(default)]
    pub limits: RunLimits,
    /// Template for the directory steps run in, e.g.
    /// `"{{ steps.workspace.output.dir }}"`. The steps it names (and what
    /// they depend on) run in the launch directory; every other step must
    /// depend on them. Unset: every step runs in the launch directory.
    pub workdir: Option<String>,
    /// The top-level step whose exit and output a step calling this
    /// workflow gets.
    pub result: Option<String>,
    pub steps: Vec<StepDef>,
}

impl WorkflowDef {
    /// The steps the `workdir:` template reads (`steps.<id>` references).
    pub fn workdir_producers(&self) -> Vec<String> {
        self.workdir
            .as_deref()
            .map(crate::template::referenced_steps)
            .unwrap_or_default()
    }

    /// Every step that calls another workflow, as `(step id, workflow
    /// name)`, in declaration order with each loop/foreach body right
    /// after its step.
    pub fn calls(&self) -> Vec<(&str, &str)> {
        fn collect<'s>(steps: &'s [StepDef], into: &mut Vec<(&'s str, &'s str)>) {
            for step in steps {
                if let Some(workflow) = step.workflow.as_deref() {
                    into.push((step.id.as_str(), workflow));
                }
                if let Some(body) = step.body() {
                    collect(body, into);
                }
            }
        }
        let mut calls = Vec::new();
        collect(&self.steps, &mut calls);
        calls
    }

    /// The step with `id`, at the top level or inside any loop or foreach
    /// body.
    pub fn find_step(&self, id: &str) -> Option<&StepDef> {
        fn find<'s>(steps: &'s [StepDef], id: &str) -> Option<&'s StepDef> {
            steps.iter().find_map(|s| {
                if s.id == id {
                    Some(s)
                } else {
                    s.body().and_then(|body| find(body, id))
                }
            })
        }
        find(&self.steps, id)
    }

    /// Every top-level step `id` depends on through `needs`, directly or
    /// through other steps.
    pub fn ancestors(&self, id: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut queue = vec![id.to_string()];
        while let Some(current) = queue.pop() {
            let Some(step) = self.steps.iter().find(|s| s.id == current) else {
                continue;
            };
            for need in &step.needs {
                if seen.insert(need.clone()) {
                    queue.push(need.clone());
                }
            }
        }
        seen
    }

    /// Steps that run in the launch directory even though `workdir:` is
    /// set: its producers, what they depend on, and the bodies of any of
    /// those that are loops or foreach steps.
    pub fn launch_dir_steps(&self) -> BTreeSet<String> {
        let mut top = BTreeSet::new();
        for producer in self.workdir_producers() {
            top.extend(self.ancestors(&producer));
            top.insert(producer);
        }
        let mut all = top.clone();
        for step in self.steps.iter().filter(|s| top.contains(&s.id)) {
            if let Some(body) = step.body() {
                collect_ids(body, &mut all);
            }
        }
        all
    }
}

fn collect_ids(steps: &[StepDef], into: &mut BTreeSet<String>) {
    for step in steps {
        into.insert(step.id.clone());
        if let Some(body) = step.body() {
            collect_ids(body, into);
        }
    }
}

/// A step of the workflow DAG. `model`, `thinking` and `limits` live at step
/// level: the flattened [`StepOverrides`] carries them. Loop, foreach and
/// workflow steps have no node of their own, so `uses` may be empty. `StepDef`
/// itself cannot carry `deny_unknown_fields` (serde does not support it
/// together with `flatten`);
/// the manual `Deserialize` of [`StepOverrides`] rejects unknown step-level
/// keys instead, with the same message serde's derive would produce.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StepDef {
    pub id: String,
    /// Empty for loop, foreach and workflow steps, whose steps live in their
    /// body or in the workflow they call.
    #[serde(default)]
    pub uses: String,
    #[serde(default)]
    pub needs: Vec<String>,
    pub when: Option<String>,
    #[serde(default)]
    pub with: BTreeMap<String, serde_json::Value>,
    #[serde(rename = "loop")]
    pub loop_: Option<LoopDef>,
    pub foreach: Option<ForeachDef>,
    /// The workflow this step runs as a linked run of its own; exclusive
    /// with `uses`, `loop` and `foreach`.
    pub workflow: Option<String>,
    pub session: Option<SessionPolicy>,
    /// Optional template for this step's own working directory, rendered
    /// like `with:` and resolved against the launch directory. Replaces
    /// the workflow `workdir` for this step. Only valid on steps with
    /// `uses` or `workflow` (validate rejects it on loop and foreach steps).
    pub workdir: Option<String>,
    #[serde(flatten)]
    pub overrides: StepOverrides,
}

impl StepDef {
    /// The sub-DAG of a loop or foreach step; None for a node or workflow
    /// step.
    pub fn body(&self) -> Option<&[StepDef]> {
        self.loop_
            .as_ref()
            .map(|l| l.steps.as_slice())
            .or_else(|| self.foreach.as_ref().map(|f| f.steps.as_slice()))
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopDef {
    #[serde(default = "default_loop_iterations")]
    pub max_iterations: u32,
    pub until: String,
    pub steps: Vec<StepDef>,
}

fn default_loop_iterations() -> u32 {
    3
}

/// A `foreach` step: its body runs once per element of `items`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForeachDef {
    /// Expression (minijinja, like `when`) that must evaluate to a list.
    pub items: String,
    /// At most how many items may run at once (a sliding window over the
    /// list, in order); None means every item, within `limits.concurrency`.
    #[serde(default)]
    pub concurrency: Option<u32>,
    pub steps: Vec<StepDef>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentDef {
    /// Path of the node file; assigned by the loader.
    #[serde(skip)]
    pub path: PathBuf,
    pub description: Option<String>,
    #[serde(default)]
    pub inputs: InputSpec,
    pub tools: Option<Vec<String>>,
    /// Whether this agent may ask the person a question mid-task
    /// (`keel_ask`); unset falls back to `defaults.ask`.
    pub ask: Option<bool>,
    #[serde(default)]
    pub skills: Vec<String>,
    /// pi MCP servers this node may use, by name (a key of `mcpServers` in
    /// pi's user config), each with the tool patterns it may call.
    #[serde(default)]
    pub mcp: BTreeMap<String, Vec<String>>,
    #[serde(default = "default_context_files")]
    pub context_files: bool,
    #[serde(default = "default_exits")]
    pub exits: Vec<String>,
    #[serde(default = "default_output_schema")]
    pub output_schema: serde_json::Value,
    pub limits: Option<Limits>,
    /// Prompt body of the `.md` node; assigned by the loader.
    #[serde(skip)]
    pub body: String,
}

fn default_context_files() -> bool {
    true
}

fn default_exits() -> Vec<String> {
    vec!["done".to_string()]
}

fn default_output_schema() -> serde_json::Value {
    serde_json::json!({ "type": "object" })
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalDef {
    /// Path of the node file; assigned by the loader.
    #[serde(skip)]
    pub path: PathBuf,
    pub description: Option<String>,
    #[serde(default)]
    pub inputs: InputSpec,
    /// The exits a person may pick; the planner routes on the one picked.
    #[serde(default = "default_approval_exits")]
    pub exits: Vec<String>,
    /// Message shown to the person; assigned by the loader.
    #[serde(skip)]
    pub body: String,
}

fn default_approval_exits() -> Vec<String> {
    vec!["done".to_string(), "rejected".to_string()]
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptDef {
    /// Path of the node file; assigned by the loader.
    #[serde(skip)]
    pub path: PathBuf,
    pub description: Option<String>,
    #[serde(default)]
    pub inputs: InputSpec,
    pub script: Option<PathBuf>,
    #[serde(default = "default_exit_codes")]
    pub exit_codes: BTreeMap<i32, String>,
    #[serde(default)]
    pub output_format: OutputFormat,
    pub output_schema: Option<serde_json::Value>,
    pub limits: Option<Limits>,
}

impl ScriptDef {
    /// The `script:` file, resolved against the node's folder.
    pub fn script_path(&self) -> Option<PathBuf> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        self.script.as_ref().map(|script| dir.join(script))
    }
}

fn default_exit_codes() -> BTreeMap<i32, String> {
    [(0, "done".to_string())].into_iter().collect()
}

/// A loaded node: agent, approval or script.
#[derive(Debug, Clone, PartialEq)]
pub enum NodeDef {
    Agent(AgentDef),
    Approval(ApprovalDef),
    Script(ScriptDef),
}

impl NodeDef {
    pub fn kind(&self) -> NodeKind {
        match self {
            NodeDef::Agent(_) => NodeKind::Agent,
            NodeDef::Approval(_) => NodeKind::Approval,
            NodeDef::Script(_) => NodeKind::Script,
        }
    }

    pub fn path(&self) -> &Path {
        match self {
            NodeDef::Agent(a) => &a.path,
            NodeDef::Approval(a) => &a.path,
            NodeDef::Script(s) => &s.path,
        }
    }

    /// The inputs the node declares.
    pub fn inputs(&self) -> &InputSpec {
        match self {
            NodeDef::Agent(a) => &a.inputs,
            NodeDef::Approval(a) => &a.inputs,
            NodeDef::Script(s) => &s.inputs,
        }
    }

    /// The exits this node declares (the reserved `failed`, `exhausted` and
    /// `skipped` not included): an agent's or an approval's `exits`, a
    /// script's `exit_codes` values in code order; each once, where it first
    /// appears.
    pub fn exits(&self) -> Vec<&str> {
        let all: Vec<&String> = match self {
            NodeDef::Agent(a) => a.exits.iter().collect(),
            NodeDef::Approval(a) => a.exits.iter().collect(),
            NodeDef::Script(s) => s.exit_codes.values().collect(),
        };
        let mut exits: Vec<&str> = Vec::new();
        for exit in all {
            if !exits.contains(&exit.as_str()) {
                exits.push(exit);
            }
        }
        exits
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    pub model: Option<String>,
    pub thinking: Option<String>,
    /// Whether agent nodes may ask the person by default (`ask: true`);
    /// a node's own `ask` wins.
    pub ask: Option<bool>,
    pub limits: Option<Limits>,
}

/// Step-level `model`, `thinking` and `limits`, flattened into [`StepDef`].
/// Deserialized by hand because `deny_unknown_fields` on a derived struct is
/// silently ignored when the struct is the target of a `#[serde(flatten)]`;
/// this way an unknown step-level key (`loopx:`, say) is rejected here, where
/// serde delivers every key the `StepDef` derive did not consume.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StepOverrides {
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub limits: Option<Limits>,
}

impl<'de> Deserialize<'de> for StepOverrides {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = StepOverrides;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("step overrides (model, thinking, limits)")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut overrides = StepOverrides::default();
                while let Some((key, value)) = map.next_entry::<String, serde_json::Value>()? {
                    match key.as_str() {
                        "model" => {
                            overrides.model = Some(
                                serde_json::from_value(value)
                                    .map_err(|e| serde::de::Error::custom(format!("model: {e}")))?,
                            )
                        }
                        "thinking" => {
                            overrides.thinking =
                                Some(serde_json::from_value(value).map_err(|e| {
                                    serde::de::Error::custom(format!("thinking: {e}"))
                                })?)
                        }
                        "limits" => {
                            overrides.limits =
                                Some(serde_json::from_value(value).map_err(|e| {
                                    serde::de::Error::custom(format!("limits: {e}"))
                                })?)
                        }
                        unknown => {
                            return Err(serde::de::Error::custom(format!(
                                "unknown field `{unknown}`, expected `model`, `thinking` or `limits`"
                            )));
                        }
                    }
                }
                Ok(overrides)
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

/// Limits for one run. The public fields keep the plain types of the plan
/// interface (`u32`, `Option<f64>`, defaults 30/2/no cap), but deserialization
/// records, per field, whether the YAML `limits:` block actually wrote it:
/// [`resolve_step`] merges limits field by field, and an explicit value that
/// happens to equal the plan default must still win over a less specific
/// level. Build values from [`Limits::default`] or from YAML; the presence
/// markers are private and `PartialEq` compares them too.
#[derive(Debug, Clone, PartialEq)]
pub struct Limits {
    pub timeout_min: u32,
    pub max_attempts: u32,
    /// `None` = no cost limit.
    pub cost_usd: Option<f64>,
    set_timeout_min: bool,
    set_max_attempts: bool,
    set_cost_usd: bool,
}

/// Raw `limits:` map as written, before defaults fill absent fields.
/// `deny_unknown_fields` lives here; [`Limits`]'s manual `Deserialize`
/// reconstructs each field together with its presence. Note: serde's
/// `invalid type` messages for a non-map `limits:` name this internal struct;
/// acceptable for now (see follow-up in the ledger).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    timeout_min: Option<u32>,
    max_attempts: Option<u32>,
    cost_usd: Option<f64>,
}

impl<'de> Deserialize<'de> for Limits {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawLimits::deserialize(deserializer)?;
        Ok(Self {
            timeout_min: raw.timeout_min.unwrap_or_else(default_timeout_min),
            max_attempts: raw.max_attempts.unwrap_or_else(default_max_attempts),
            cost_usd: raw.cost_usd,
            set_timeout_min: raw.timeout_min.is_some(),
            set_max_attempts: raw.max_attempts.is_some(),
            set_cost_usd: raw.cost_usd.is_some(),
        })
    }
}

fn default_timeout_min() -> u32 {
    30
}

fn default_max_attempts() -> u32 {
    2
}

impl Default for Limits {
    /// The plan defaults, with no field marked as explicitly set.
    fn default() -> Self {
        Self {
            timeout_min: default_timeout_min(),
            max_attempts: default_max_attempts(),
            cost_usd: None,
            set_timeout_min: false,
            set_max_attempts: false,
            set_cost_usd: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunLimits {
    #[serde(default = "default_cost_usd")]
    pub cost_usd: f64,
    #[serde(default = "default_concurrency")]
    pub concurrency: u32,
}

fn default_cost_usd() -> f64 {
    30.0
}

fn default_concurrency() -> u32 {
    4
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            cost_usd: default_cost_usd(),
            concurrency: default_concurrency(),
        }
    }
}
