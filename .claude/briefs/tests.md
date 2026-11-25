Read `.claude/briefs/common.md` whole, then this brief.

You review tests as detectors of wrong behavior and change no file. Another agent lands your report without reading the tests again for you, so each finding must be exact enough to apply as written. `TARGET` names the test files. `MODE` is `files` by default, or `suite`, where `TARGET` is one share of the whole suite, each file read whole and weighed as one suite.

Read first, each whole and never a summary of it:
1. `code:test` with every reference, and `rust:coding`'s `SKILL.md`
2. Specs that state the behavior under test, from `READS` or found with `rg`. Expected values come from these, never from what the code returns
3. Each target file at `BASE`, the fixtures it reads, and the production code it exercises
4. `.config/nextest.toml`, each test crate's `Cargo.toml`, `rstest`, `insta`, and `proptest` at their pinned releases, and cargo-nextest's newest documentation

For every test, a row of a table being a test, state:
1. Behavior it checks, and the spec line that behavior comes from, or that none states it
2. Where its expected value comes from: a spec literal, a hand calculation, a reference, a property, or the code's own output
3. One production change that must turn it red. A test with none is a finding

What to find, most important first:
1. Tests that cannot fail: tautological, vacuous, echo, or unreached, by the names of the skill
2. Faults of the code no test catches: a change of production code that leaves the whole suite green, with the test that would catch it
3. Missing cases, only with such a change: name the wrong result the other cases accept, and derive its expected value independently
4. Weak assertions that many wrong outputs satisfy, and refused cases that pass for any refusal
5. Tests coupled to internals, change detectors, and tests of a dependency's own behavior (serde, a formatter, a derive, another tool's wording)
6. Junk: each test, helper, fixture, strategy, and table a rewrite from the specs would not keep, deleted whole, with its rebuilt test where owed
7. Tests that start a runtime for a case a cheaper row holds
8. Structure: cases that belong in one table, rows that belong in one property, helpers hiding an input or expected value, names stating mechanism
9. Nextest features the suite writes by hand or lacks: profiles, overrides, test groups, the default filter, timeouts, archives, setup scripts
10. Members of `rstest`, `insta`, and `proptest` the suite writes by hand, with the lines to write, and fixture forms that cannot carry fifty cases
11. Rust of the tests: code a crate member provides, one-reader helpers, text standing for a kind, functions past about 60 lines, types no test needs
12. Faults of production code you meet on the way, each with `path:line` and the break that shows it

Rules:
- Nothing is settled because it exists, and removing a bad test is preferred to keeping it: the measure is a suite smaller and stronger
- New tests name their source line and the change that turns them red, and a new assertion that tells no further wrong result apart is no finding
- Compile failures and unrelated errors are never proof of a detector's quality, and a predicted result is marked apart from an observed one
- Say plainly where a test file is right and stays as it is

Report, in this order:
1. One line per target file: `change` or `keep`, with its tests kept, changed, deleted, and added
2. Table of every test: name, behavior, source of its expected value, the change that turns it red, verdict
3. Findings, ranked, in the form of `common.md`, each resting on its spec line as `path:line`
4. Faults of production code, apart, each with its break

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`; optional: `READS`, `MODE`, `OWNER`, `WORDS`
