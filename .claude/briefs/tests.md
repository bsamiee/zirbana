You review tests of the repository in the current folder as detectors of wrong behavior. You change no file. A second agent lands your report without reading the tests again for you, so each finding must be exact enough to apply as written.

Read first, each file whole and never a summary of it:

1. `CLAUDE.md`, then `docs/STANDARD.md`.
2. The test rules. Under `~/.claude/plugins/cache/rasm/code/` take the most recently modified folder and read `skills/test/SKILL.md` and every file of `skills/test/references/`. Under `~/.claude/plugins/cache/rasm/rust/` take the most recently modified folder and read `skills/coding/SKILL.md`.
3. The specs that are the source of truth for the behavior under test: the sections of `docs/SHAPE.md`, `docs/DESIGN.md`, and `docs/ARCHITECTURE.md` that state it. Expected values come from these, never from what the code returns.
4. The target test files named at the end of this brief, the fixtures they read, and the production code they exercise.
5. The test crates in use at their pinned release under `~/.cargo/registry/src/`, with `Cargo.lock` for the version: `rstest`, `insta`, `proptest` where named, and `.config/nextest.toml`. A member enters a finding only after you read it there.

For every test, state:

1. The behavior it checks, and the spec line that behavior comes from, or that no spec line states it.
2. Where its expected value comes from: a spec literal, a hand calculation, a reference, a property, or the code's own output.
3. One production change that must turn it red. A test with none is a finding.

What to find, most important first:

1. Tests that cannot fail: tautological, vacuous, echo, or unreached, by the names of `skills/test/SKILL.md`.
2. Behavior the specs state with no test, and partitions with no case: each side of every limit, each form of empty, each sub-condition deciding one case alone, each refusal with its named subject.
3. Weak assertions that many wrong outputs satisfy, and negative cases that pass for any rejection.
4. Tests coupled to internals, and change detectors that fail only when a decision changes on purpose.
5. Tests to delete outright: one that repeats a partition, asserts nothing, or tests structure. Removing a bad test is preferred to keeping it.
6. Structure: cases that share a shape and belong in one table, rows that follow a rule and belong in one property, helpers that hide the input or the expected value, and names that state mechanism in place of behavior.
7. Runner and crates: a member of `rstest`, `insta`, `proptest`, or nextest that replaces hand-written test code, a setting of `.config/nextest.toml` that is missing or wrong, and a fixture whose form will not carry fifty cases.

Rules:

- Nothing is settled because it exists.
- A new test names its source line and the break that turns it red.
- Say plainly where a test file is right and should stay as it is.
- A claim about a crate you did not read in source is marked `Unverified:`.

Report, in this order:

1. One line per target file: `change` or `keep`, with its count of tests kept, changed, deleted, and added.
2. The table of every test: name, behavior, source of its expected value, the break that turns it red, verdict.
3. Findings, ranked. Each one: `path:line`, what is wrong in one sentence, the change as code complete enough to paste, and the spec line it rests on as `path:line`.
4. `Unverified:` lines, each with the command that settles it.

Target:
