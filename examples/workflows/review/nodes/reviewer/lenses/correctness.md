Lens: correctness. Look in the changed lines and the code they reach for:
- Every branch the change adds or alters, at the boundaries of each input. Derive the boundaries
  from the code, not from the names.
- The members of a fixed set (an enum, a status, a type tag) that the change does not handle.
- Each call the diff adds or changes, against the callee's declaration, in the dependency version
  the lockfile pins.
- Each changed signature, return value, default, error or side effect, against every caller.
- Sibling sites: when the diff fixes or changes a pattern in one place, its copies elsewhere.
- Errors that vanish: a catch that drops the error, a fallback that turns a failure into a
  plausible result, a rethrow without its cause, a partial write with no rollback.
- Removed code: a behavior or contract it carried that the change neither re-established nor
  retired, and whether the history shows it was added as a fix.
