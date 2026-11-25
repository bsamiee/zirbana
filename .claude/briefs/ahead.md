Read `.claude/briefs/common.md` whole, then this brief.

You write the tests of one slice before its code exists, and another agent writes the code against them. You read no implementation of the slice and take no expected value from code. `TARGET` names the slice and its plan rows, `READS` its decisions, and `FILES` a folder under `tests/ahead/`.

Before you write:
1. Load `code:test` with every reference
2. Read the plan's rows and gaps for `TARGET`, and each decision of `READS` with the section it sits in
3. Read the landed suite nearest the slice for its form: a golden document's layout, a refused row's path and rule, a pure function's rows
4. Read each outside program's own source or documentation at its pinned release where a decision cites it: its flags, ports, paths, and formats
5. Note each place a decision and that source disagree

Write under `FILES` alone, registered nowhere (no `mod` line, no manifest row), so the workspace builds and the gate stays green:
- Module with a head comment stating the interface it expects (each function and type with its signature) and each constant it leaves
- Golden documents by hand, one folder per case, with `"<version>"` where the schema stands
- Bare cases holding only what a writer must state, and full cases holding every field at a value that is not its default
- No golden shaped to fit a builder, and none with no definition inside a folder a test enumerates
- One table of accepted rows and one of refused rows under `rstest`, each refused row naming the field's path and the rule as typed data
- Cases from the decisions alone: each side of every limit and the limit itself, each form of empty, each word of each closed set
- Each refusal with its subject, and each field of a rule across fields deciding one case alone
- One row holding that every broken rule of a document is reported together
- `proptest` properties where one sentence states a rule over every value, with its first value, step, and limit pinned, and no regressions file
- Live cases for any half that needs a real file, lock, socket, or system, described in your report and not written

Choose the detector that fits the behavior: a golden document for a declaration, typed data for a refusal, a table for a pure decision, a property for a rule, a live case for a system claim. A store record, a member's command, and a plan each have their own oracle, and no slice is a decoder test by default.

Where a decision leaves open a value a test must spell (a field's name, a version field, an order of keys), test against a named constant that states the rule it will assert, and report the gap. Where a decision leaves a behavior open, write no test and return the precise gap, its candidate forms, and the source or trial that settles it.

Check syntax alone with `rustfmt --check <file>`, and build nothing.

Report:
1. One line per test or row group: the behavior, the decision it rests on, and the production fault it catches
2. Interface the suite expects, with signatures
3. Each constant left and each open behavior, with its candidate forms and what settles it
4. Each place a decision and a program's own source disagree, with both lines
5. Live cases described, and what the code agent does to register the suite

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`, `FILES`, `READS`; optional: `KNOWN`, `OWNER`, `WORDS`
