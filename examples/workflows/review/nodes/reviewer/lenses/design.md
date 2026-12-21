Lens: design. Look for:
- Breaches of the repo's documented standards: cite the file and the rule. A documented rule
  overrides everything else in this lens.
- Code that should not exist or should be smaller: dead code, an unused option, an abstraction
  with one implementation, a helper the repo already has (name its path), what the standard
  library already does, a dependency for a few lines, near-copies that must change together.
- A value with two definitions across languages: a name, path, port, version or count that a
  constant, the lockfile or another config already holds, written again in a script, manifest,
  pipeline, help text or test. Numbers and values built from parts count, and so do two new
  copies that agree only with each other.
- Structure: feature logic in a shared module, a conditional bolted onto an unrelated flow, a
  refactor that moves complexity without removing any. Name the move that fixes each.
- Text that is false or unproven: a comment, docstring, README, help text or commit message that
  the change makes untrue, or that states a number or a behavior the diff does not demonstrate
  ("measured", "always", "never", "only").

Every finding names its cost: the caller that will diverge, the rule that will break, what a
reader must hold. No cost, no finding.
For this lens the `trigger` holds the situation that makes the cost real, such as the next
change to one of two copies or the reader who meets the unused option.
