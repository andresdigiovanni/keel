//! Strict minijinja rendering of workflow templates (`with:`, `when:`,
//! `until:`, `foreach.items`), over the run context: `inputs`, `run`,
//! `steps`, `loop` and `foreach`.
//!
//! Undefined is an error, not an empty string: a template naming a step that
//! has not run yet is a workflow bug keel reports, not something it renders
//! silently.

use anyhow::{Result, bail};
use minijinja::{Environment, UndefinedBehavior, value::ValueKind};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// The current run, as seen from templates.
#[derive(Debug, Clone, Serialize)]
pub struct RunCtx {
    pub id: String,
    pub artifacts: PathBuf,
    pub workdir: PathBuf,
}

/// The enclosing loop iteration, when a step runs inside a loop.
#[derive(Debug, Clone, Serialize)]
pub struct LoopCtx {
    pub iteration: u32,
    /// `{ "<step_id>": { "exit": str, "output": value } }` of the previous
    /// iteration.
    pub previous: serde_json::Value,
}

/// The enclosing foreach item, when a step runs inside a foreach.
#[derive(Debug, Clone, Serialize)]
pub struct ForeachCtx {
    pub item: serde_json::Value,
    /// Position of `item` in the list, from 0.
    pub index: u32,
}

/// Everything a template can see.
#[derive(Debug, Serialize)]
pub struct Ctx {
    pub inputs: serde_json::Value,
    pub run: RunCtx,
    /// `{ "<step_id>": { "exit": str, "output": value } }` of finished steps.
    pub steps: serde_json::Value,
    #[serde(rename = "loop")]
    pub loop_: Option<LoopCtx>,
    #[serde(rename = "foreach")]
    pub foreach_: Option<ForeachCtx>,
}

/// Render `tpl` with strict-undefined minijinja. Any error names the
/// offending template or expression.
pub fn render_strict(tpl: &str, ctx: &Ctx) -> Result<String> {
    render_in(&environment(), tpl, ctx)
}

/// Render a node body with strict-undefined minijinja, `{% include %}`
/// resolving against `base` (the workflow folder): a name with a segment
/// starting with `.` cannot leave it. Other errors as for
/// [`render_strict`].
pub fn render_body(tpl: &str, ctx: &Ctx, base: &Path) -> Result<String> {
    let mut env = environment();
    env.set_loader(minijinja::path_loader(base));
    render_in(&env, tpl, ctx)
}

/// Serialize `ctx` and render `tpl` in `env`; any error names the offending
/// template or expression.
fn render_in(env: &Environment<'_>, tpl: &str, ctx: &Ctx) -> Result<String> {
    let value = serde_json::to_value(ctx)
        .map_err(|e| anyhow::anyhow!("serialize template context: {e}"))?;
    env.render_named_str("template", tpl, value)
        .map_err(|e| anyhow::anyhow!("{}: {e}", snippet(tpl)))
}

/// `value` with every string in it, however deep in lists and objects,
/// rendered as a template; keys and other literals stay as they are.
pub fn render_value(value: &serde_json::Value, ctx: &Ctx) -> Result<serde_json::Value> {
    use serde_json::Value;
    Ok(match value {
        Value::String(tpl) => Value::String(render_strict(tpl, ctx)?),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| render_value(v, ctx))
                .collect::<Result<_>>()?,
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(k, v)| Ok((k.clone(), render_value(v, ctx)?)))
                .collect::<Result<_>>()?,
        ),
        other => other.clone(),
    })
}

/// Every string in `value`, however deep in lists and objects.
pub(crate) fn strings_in(value: &serde_json::Value) -> Vec<&str> {
    use serde_json::Value;
    match value {
        Value::String(s) => vec![s],
        Value::Array(items) => items.iter().flat_map(strings_in).collect(),
        Value::Object(fields) => fields.values().flat_map(strings_in).collect(),
        _ => Vec::new(),
    }
}

/// Whether `text` holds a template expression or tag.
pub(crate) fn is_template(text: &str) -> bool {
    text.contains("{{") || text.contains("{%")
}

/// The expression of a template that is nothing but one `{{ … }}`.
pub(crate) fn lone_expression(tpl: &str) -> Option<&str> {
    let expr = tpl.trim().strip_prefix("{{")?.strip_suffix("}}")?;
    (!is_template(expr) && !expr.contains("}}") && !expr.starts_with('-') && !expr.ends_with('-'))
        .then_some(expr)
}

/// Evaluate `when:`/`until:` as a boolean expression: only a real boolean
/// result counts, never a string spelled like one ("True").
pub fn eval_expr(expr: &str, ctx: &Ctx) -> Result<bool> {
    let value = eval(expr, ctx)?;
    match value.kind() {
        ValueKind::Bool => Ok(value.is_true()),
        _ => bail!(
            "{}: expression did not evaluate to boolean: got {value:?}",
            snippet(expr)
        ),
    }
}

/// Evaluate an expression (`foreach.items`) to a JSON value. An expression
/// whose result is undefined (a missing last field) is an error, as it is
/// for `render_strict`: strict mode only fails on a lookup *through* an
/// undefined value.
pub fn eval_value(expr: &str, ctx: &Ctx) -> Result<serde_json::Value> {
    let result = eval(expr, ctx)?;
    serde_json::to_value(&result).map_err(|e| anyhow::anyhow!("{}: {e}", snippet(expr)))
}

/// Evaluate `expr` over `ctx` in strict mode; an undefined result is an
/// error.
fn eval(expr: &str, ctx: &Ctx) -> Result<minijinja::Value> {
    let env = environment();
    let value = serde_json::to_value(ctx)
        .map_err(|e| anyhow::anyhow!("serialize template context: {e}"))?;
    let result = env
        .compile_expression(expr)
        .and_then(|compiled| compiled.eval(value))
        .map_err(|e| anyhow::anyhow!("{}: {e}", snippet(expr)))?;
    if result.is_undefined() {
        bail!("{}: undefined value", snippet(expr));
    }
    Ok(result)
}

/// A strict, loader-less environment; built per call, cheap at this scale.
fn environment() -> Environment<'static> {
    let mut env = Environment::empty();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env
}

/// Step ids a template references as `steps.<id>`, `steps['<id>']` or
/// `steps["<id>"]`, in order of first appearance, each once. A `steps`
/// after a `.` is a field of some value (`steps.each.output[0].steps.per`),
/// not the context root.
pub fn referenced_steps(tpl: &str) -> Vec<String> {
    references_under(tpl, "steps")
}

/// Step ids a template reads the previous loop iteration of, as
/// `loop.previous.<id>` or `loop.previous['<id>']` (either quote), in
/// order of first appearance, each once.
pub fn referenced_previous_steps(tpl: &str) -> Vec<String> {
    references_under(tpl, "loop.previous")
}

/// The ids right after each standalone `<root>.` or `<root>[` in `tpl`. A
/// match inside a reference already read (`steps['a steps.b']`) is part
/// of that reference's id, not a reference of its own.
fn references_under(tpl: &str, root: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut read_up_to = 0;
    for (pos, _) in tpl.match_indices(root) {
        if pos < read_up_to {
            continue;
        }
        let preceded_by_ident = tpl[..pos]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        let rest = &tpl[pos + root.len()..];
        if preceded_by_ident || !(rest.starts_with('.') || rest.starts_with('[')) {
            continue;
        }
        if let Some((id, after)) = step_ref(strip_sep(rest)) {
            read_up_to = tpl.len() - after.len();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

/// After `steps`: strip the `.` of a bare reference so `step_ref` sees
/// the id. Bracketed references (`steps['id']`) start with `[` and are
/// left for `step_ref` to parse; anything else is not a reference.
pub(crate) fn strip_sep(s: &str) -> &str {
    s.strip_prefix('.').unwrap_or(s)
}

/// Parse the step id of a `steps…` reference at the head of `s`: either a
/// bare id (`steps.go.exit` → ("go", ".exit…")) or a bracketed one
/// (`steps['approve-spec'].exit` → ("approve-spec", ".exit…")), quoted
/// with `'` or `"`. A bare id is ASCII alphanumerics and `_`: a `-` ends
/// it, as the expression engine reads `steps.a-b` as `steps.a - b`.
/// Bracketed ids may contain any character except their quote.
pub(crate) fn step_ref(s: &str) -> Option<(String, &str)> {
    if let Some(bracketed) = s.strip_prefix('[') {
        let quote = bracketed
            .chars()
            .next()
            .filter(|c| *c == '\'' || *c == '"')?;
        let rest = &bracketed[1..];
        let end = rest.find(quote)?;
        let after = rest[end + 1..].strip_prefix(']')?;
        Some((rest[..end].to_string(), after))
    } else if s.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
        let end = s
            .char_indices()
            .find(|(_, c)| !c.is_ascii_alphanumeric() && *c != '_')
            .map(|(i, _)| i)
            .unwrap_or(s.len());
        Some((s[..end].to_string(), &s[end..]))
    } else {
        None
    }
}

/// Template or expression excerpt for error messages, ~80 chars.
fn snippet(source: &str) -> String {
    let mut s: String = source.chars().take(80).collect();
    if source.chars().count() > 80 {
        s.push('…');
    }
    format!("[{s}]")
}
