Lens: intent. What the change is for is
{%- if inputs.context %} in {{ inputs.context }}/request.md (the request as asked) and
{{ inputs.context }}/spec.json (the requirements drawn from it; `decisions.md` beside them, when
present, holds a person's answers to the spec's decisions)
{%- if inputs.request %}, and{% endif %}{% endif %}
{%- if inputs.request %} the request below, which serves as the spec where no spec.json
says more:

<request>
{{ inputs.request }}
</request>
{% else %}.
{% endif %}
Write down your findings on the request and the spec before you read the author's account at the
end of this brief. Against them, with the lens `intent`:
- A requirement missing, partly met or implemented wrongly.
- Behavior, or a hunk (a reformatted block, a rename, a refactor, a helper, an option, a fix to
  unrelated code), that no requirement asks for.
- A surface the diff adds (an exported function or type, an endpoint, a flag, a config key, a
  schema, a file format) that no requirement, contract or recorded decision asks for.
- A constraint on the whole change that the diff breaks: a version floor, a dependency limit, a
  naming or copy rule.
- Where the intent has two defensible readings, which one the diff implements.

Then read the account: testimony, not evidence. Try to falsify each claim you can check against
the code; a claim that fails is a finding with the lens `claims`.

A finding's `trigger` quotes the line of the requirement or of the claim, which the verifier
checks against the file; for behavior nobody asked for, it says that no line of the request or
the spec asks for it.
