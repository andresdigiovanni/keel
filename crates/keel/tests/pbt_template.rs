//! Property tests for template.rs `referenced_steps`.

use keel::template::referenced_steps;
use proptest::prelude::*;

/// A bare id as `step_ref` parses it: ASCII alphanumerics and `_` (a `-`
/// is a subtraction to the expression engine, so it ends the id).
fn bare_id() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9_]{1,8}"
}

#[derive(Debug, Clone)]
enum Frag {
    Bare(String),
    Bracketed(String, char),
    /// Text between references: no `s`, so it never spells `steps`.
    Filler(String),
}

fn frag() -> impl Strategy<Value = Frag> {
    // Bracketed ids "may contain any character except their quote"
    // (step_ref doc), quoted with `'` or `"`.
    prop_oneof![
        bare_id().prop_map(Frag::Bare),
        "[^']{1,8}".prop_map(|id| Frag::Bracketed(id, '\'')),
        "[^\"]{1,8}".prop_map(|id| Frag::Bracketed(id, '"')),
        "[a-rt-z0-9 =().']{0,6}".prop_map(Frag::Filler),
    ]
}

/// Render fragments; every reference is preceded by a space (a `steps`
/// after an identifier character or `.` is not a root reference, per the
/// doc) and followed by `.exit`.
fn render(frags: &[Frag]) -> String {
    frags
        .iter()
        .map(|f| match f {
            Frag::Bare(id) => format!(" steps.{id}.exit"),
            Frag::Bracketed(id, q) => format!(" steps[{q}{id}{q}].exit"),
            Frag::Filler(t) => t.clone(),
        })
        .collect()
}

fn expected(frags: &[Frag]) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for f in frags {
        if let Frag::Bare(id) | Frag::Bracketed(id, _) = f
            && !ids.contains(id)
        {
            ids.push(id.clone());
        }
    }
    ids
}

proptest! {
    /// Doc: "Step ids a template references as `steps.<id>` or
    /// `steps['<id>']`, in order of first appearance, each once."
    #[test]
    fn pbt_referenced_steps_finds_every_reference_in_order(frags in prop::collection::vec(frag(), 0..8)) {
        let tpl = render(&frags);
        prop_assert_eq!(referenced_steps(&tpl), expected(&frags), "template: {:?}", tpl);
    }
}
