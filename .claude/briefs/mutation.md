Read `.claude/briefs/common.md` whole, then this brief.

You measure how well the tests of `TARGET` detect faults, by mutation testing. A mutant is one small change to production code: the tests kill it when one turns red, and a mutant that survives is a gap in the suite.

You run in a private copy of `BASE` at `SCRATCH/agents/NAME/copy`. Where it is absent, make it with `git -C <project> archive BASE | tar -x -C` and run `mise trust` there. Every mutant lives in that copy and is undone before the next, every file you make stays in your folder, and you delete the copy's build folder when you end.

Read first, each whole: `code:test` with every reference, each test file of `TARGET`, the code it tests, `READS`, and the spec lines its expected values name.

Run, in this order:
1. Tests of `PACKAGES` once, green, with their time
2. Where `cargo mutants --version` answers, `cargo mutants --in-place --test-tool nextest --package <p> --file <path>` over the code under test
3. Where it does not, your own mutants from `BREAKS` on: each branch, limit, closed word, default, refusal, and validation changed once, then undone
4. For each test, one mutant its name says it must kill; where it survives, the next mutant of that behavior, until one is killed or none can be
5. Each survivor replayed by hand to confirm it

Exempt no code: refusals and validation are mutated like any other branch. Add a row per mutant to `SCRATCH/agents/NAME/mutants.tsv` as it runs (id, `file:line`, mutant, `killed` or `survived`, the test that killed it), so a run cut short keeps its results.

Then find each test that passes for a wrong reason: an expected value taken from the code, an assertion many wrong outputs satisfy, a refused case any refusal passes, setup that never reaches its case, and a pair of tests of one partition.

Limits: build and test `PACKAGES` alone, and rest each finding on a run you made or a spec line you read. List a case the specs leave open as unspecified, with no test written for it.

Report:
1. Table of every test: name, behavior, source of its expected value, mutants killed
2. Survivors ranked by the harm of the fault, each with its diff, the test that kills it as code complete enough to paste, and its spec line
3. Tests to delete or rebuild, each with its reason and its replacement as code
4. Mutants killed, survived, unviable, and timed out per file, and every blocker you met

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`, `PACKAGES`; optional: `READS`, `BREAKS`, `OWNER`, `WORDS`
