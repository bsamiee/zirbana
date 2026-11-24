You attack the tests of the repository in the current folder, to find each fault of the code they would let through. The folder is a private copy of one commit: every file in it is yours to change, nothing you change leaves it, and you restore each change before the next. The test files are named at the end of this brief.

Read first, each file whole:
1. `CLAUDE.md`, then `docs/STANDARD.md`
2. Under `~/.claude/plugins/cache/rasm/code/` take the most recently modified folder and read `skills/test/SKILL.md` with every file of `skills/test/references/`
3. Each test file named below, the code it tests, and the spec lines its expected values name in `docs/SHAPE.md`, `docs/DESIGN.md`, and `docs/ARCHITECTURE.md`

For each test, where each row of a table is a test:
- State the behavior it claims, and where its expected value comes from: a spec line, a hand calculation, or the code under test
- Apply one break to the code under test that its name says it must catch, run that crate's tests, record red or green, and restore the code
- Where a break stays green, apply the next break of that behavior, until one turns the test red or no break can

Then attack the tests as a whole:
- For each branch, limit, closed word, default, and refusal of the code under test, apply a break and record which test turns red
- A break no test catches is a finding, with the test that catches it written out
- Find each test that passes for a wrong reason: an expected value taken from the code, an assertion many wrong outputs satisfy, a refused case any refusal passes, setup that never reaches its case, two tests of one partition

Limits:
- Run `cargo nextest run -p <crate>` and `cargo check -p <crate>` for the crates under attack alone, and no command over the whole workspace
- A finding rests on a run you made or a spec line you read, as `path:line`, never on a guess
- Where the specs leave a case open, list it as unspecified and write no test for it

Report, as a final message that is complete without the run's history:
1. The table of every test: name, behavior, source of its expected value, break applied, red or green
2. Breaks no test caught, ranked by the harm of the fault, each with the test to add as code complete enough to paste and its spec line as `path:line`
3. Tests to delete or rebuild, each with its reason and its replacement as code
4. Every blocker you met

Test files:
