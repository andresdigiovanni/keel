Lens: tests. For each behavior the change alters, find the smallest realistic regression a
consumer would see, and ask whether an assertion would fail on it. A finding is one test to add or
change, named with the regression it would catch:
- No test runs the path.
- The test mocks the seam the change touches, or asserts nothing about the changed result.
- A site that should adopt the new behavior has no test that pins it.
- A test the change made wrong.
- A test deleted, skipped, marked expected-to-fail or focused, or whose expected value or
  assertion was changed or loosened, with no requirement that changes the behavior it pins.
- A check (a linter, a formatter, a type checker, the CI configuration) loosened to get green.
- A test that substitutes the seam it should exercise: a module attribute or class replaced by
  hand (`cls.method = fake`, `del Registry.attr`), a fixture that patches what production runs
  for every test, or a test that reaches the network or a package registry.
- One test that checks several inputs or claims in one body, a loop over cases included: the first
  failing case hides the rest.

Not a finding: a coverage number, a missing test file by itself, what the type checker enforces,
code the change did not touch.
