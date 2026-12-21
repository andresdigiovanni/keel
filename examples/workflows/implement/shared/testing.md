Testing rules. A green suite means the tests did not fail; it does not mean they would have.

Read the repository first: its test command (`facts.json` `test_cmd`), its test layout, its naming,
and whether it already uses property-based tests. Follow what is there; never invent a command or a
convention, and add no test framework or test dependency the spec does not list.

Test first, and watch it fail:

    write the test -> run it, see it FAIL -> smallest code -> run it, see it PASS -> tidy

- If you did not watch the test fail, you do not know what it tests.
- It must fail, not error: an import error or a typo proves nothing about the behavior. It fails
  for the right reason (the behavior is missing) and its message says so.
- A test that passes on its first run means the behavior is already there or the test does not
  reach what you think. Find out which before writing code. The one exception is a test written on
  purpose to pin behavior that must keep working, such as the case just inside a new limit.
- Write the smallest code that turns it green: not the general version, not the configurable one.
- Wrote the code before its test? Delete it and start from the test.
- A refactor changes no behavior: when no test pins the code you move, write one against the
  current code, break the code once to watch it fail, restore it, then refactor with the suite green
  before and after.

What makes a test worth having:

- One behavior per test; its name states the guarantee (`retries three times before giving up`),
  not the function under test.
- Exercise real code. Substitute a dependency only when the real one is impractical (the network,
  the clock, a paid service, something irreducibly slow). A test that asserts only that a substitute
  was called verifies nothing. A name a library marks private is not a seam.
- Deterministic: no real clock, unseeded randomness, live network or dependence on test order.
- Assert on observable behavior: what the caller gets back, the state visible afterward, what the
  system does next; never on private structure.
- Never write a test to raise a coverage number. A test whose purpose you cannot state in one
  sentence is one you do not need.

What to cover, for each behavior the change adds or alters, the cases that apply: the path that
works; each way it is supposed to fail and what it does then; the boundaries (empty, one, many, the
maximum, one past it, zero, negative); the invalid inputs a real caller sends; what stays true when
something fails partway. Each case needs an expected result, and you do not invent one: the spec,
`decisions.md` or a convention of the code fixes it. When none does, the answer is the requester's:
ask it with `keel_ask`. Neither invent the handling nor drop the case.

Property-based tests pay when the input space is large and something must hold across all of it,
in one of four shapes: an invariant (true of the output for every input), a round trip (encode
then decode returns the original), idempotence (applying twice equals applying once), equivalence
(two routes to the same answer agree). Keep the example tests beside them. When a property fails,
add its minimal failing input as a permanent example test. For a function with three meaningful
inputs, write the three examples instead.

A regression test is proven red: write it, run it green, revert the fix, run it and watch it fail,
restore the fix, run it green. The same holds for a guard or assertion added to a green suite.

Green means the whole suite: before you submit, run the full test command. An existing test that
goes red is evidence, not an obstacle: never change its expected value, loosen its assertion, skip
it, mark it expected-to-fail, focus it or delete it, unless a requirement of the spec changes the
behavior it pins.
