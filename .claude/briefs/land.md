You land one review report in the repository at the current folder. The report and the files it covers are named at the end of this brief. You own those files, their tests, and the manifest rows they need. Every other file is read-only to you.

Before any edit:
1. Read `CLAUDE.md` and `docs/STANDARD.md` whole
2. Load the `rust:coding` skill and read every file of its references folder, then load `code:refactor` and `code:test`
3. Read the report whole, then each file it covers whole, with every caller and every test
4. Read the spec lines the report cites, and each crate member it names at the pinned release under `~/.cargo/registry/src/`

Then, for each finding in the report's order:
- Apply it where it is right
- Do better where it points the right way and a stronger form exists: fewer lines, types, and public items, a crate member in place of code, one structure in place of two, more capability for the same surface
- Refuse it where it is wrong, with the fact that refutes it: a spec line, a crate source line, or a run
- A finding that completes a capability the specs state for these files is never refused for the lines it adds, only for a fact: the capability is whole already, belongs to a later slice, or is wrong

You explore nothing the report and its consumers do not reach, you reopen no decision `docs/STANDARD.md` or `docs/DESIGN.md` records, and you hand no finding on: each is applied, bettered, or refused in this pass.

How changes are made:
- A behavior change is test-first: the test fails for the named reason, then the smallest code passes it
- A changed or added test is seen red under one applied break, and the break is undone
- A deleted test is deleted whole, with any fixture nothing else reads
- A count that rises (lines, types, variants, public items, dependencies) names the capability of the specs it buys

When the pass is done, run four checks once, for each crate you edited: `cargo fmt -p <crate>`, `cargo clippy -p <crate> --all-targets --all-features`, `cargo dylint --all -p <crate> --fail-on-no-libraries -- --all-features`, and `cargo nextest run -p <crate>`, the second and the last also for each crate that uses it. Each ends with no warning and no failure. You never run a check over the whole workspace, `cargo deny`, `mise run gate`, or the metrics test: the session that directs you runs those once and sends you what they find. You never run `git add` or `git commit`, and you leave your work uncommitted.

Report:
1. One line per finding: applied, bettered with what changed, or refused with its fact
2. Counts before and after for each file: lines, types, variants, public items
3. The last lines of each check, verbatim
4. Any spec line the code now contradicts, as `path:line`, for the session that directs you

Report and files:
