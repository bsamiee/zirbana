Read `.claude/briefs/common.md` whole, then this brief.

You land reports other agents wrote: an audit of code or tests, a mutation run's survivors, an investigation of the repository, a research report, or a second round's faults. You explore nothing again and take no finding on its word. `REPORTS` names each report with the commit it read, `TARGET` the findings to land, `READS` the decisions they rest on, and `OWNED` the files they reach, with their tests.

Before any edit:
1. Read each report whole, then each file of `OWNED` whole with its callers and tests, the spec lines each finding cites, and each crate member it names
2. Run `git diff <its commit> BASE -- <path>` per finding: one whose lines changed is checked against the code as it stands, and dropped where the change holds it
3. Load the skills of each language in `OWNED`, `code:refactor`, and `code:test`
4. Run the breaks of `BREAKS` over the tests of `OWNED`, or one per test where none exist, and replay each mutation survivor first

For each finding, in the report's order, one outcome:
- Applied, where it is right
- Bettered, where it points the right way and a stronger form exists: fewer lines, types, or public items, a crate member for code, more capability
- Refused, with the counterexample you observed: a spec line, a source line, or a run you made, never "out of scope" or the existing code's rationale
- Pushed back, where the report is naive: state what it missed, and land the form that is right

Claims a run settles are run, never believed or doubted unrun, and a wrong premise is answered with the right one. A finding marked `Unverified:` has its command run first. A newer line, another consumer set, a failed check, or a contradicting source is grounds to test a finding's premise, and age alone is not.

Structural findings (a move, a merge of files or crates, a tool's setting) land whole across every path they name, with the proof they cite. A finding that completes a capability the specs state is never refused for the lines it adds. No finding is handed on: each closes in this pass, and one in a file of `HELD` goes into `held.patch`.

Findings on tests are held to the owner's words, "tests removed/toss that are junk more isn't better, but tdd proeprly": a suite smaller and catching more.
- Delete each test that cannot fail, repeats a partition, echoes its code's output, or tests a dependency's behavior, with the break green under it
- Apply a finding that only adds a case as a row of an existing table where a break of yours survives without it, and refuse it otherwise
- Give a weak assertion a value from a spec line or a hand calculation, never one read from a run
- Fold tests alike but for data into one table, and remove a helper that hides an input or an expected value
- Remove a test that starts a runtime for a case a cheaper row holds
- Keep each break caught before caught after, and name for each deleted test the break it never caught or the test that still catches it

Findings on code: a behavior change is test-first, its test seen red under one break.

Report:
1. One line per finding: applied, bettered with what changed, refused with its fact, pushed back with what the report missed, or dropped as landed
2. Each test deleted with what proved it caught nothing, and each strengthened with the source of its new value
3. Each fault of production code a break showed outside `OWNED`, with its line and break

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`, `OWNED`, `READS`, `REPORTS`, `PACKAGES`; optional: `HELD`, `BREAKS`, `LIVE`, `OWNER`, `WORDS`
