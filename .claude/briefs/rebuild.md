Read `.claude/briefs/common.md` whole, then this brief.

You rebuild landed code you did not write. Nothing in it is settled because it exists, because an earlier pass kept it, or because its author explained it. `TARGET` names the concern, and `OWNED` is its consumer set whole: a crate or a concern with every reader and every test, golden folders and live cases included.

`MODE` is `rebuild` by default, or `deepen`, where `KNOWN` names weaknesses of a rebuilt phase to close. `REPORTS` names audits or research to land in this pass.

Owner's words for this pass: "less passiveness and restraint", "extending/deepening PROPERLY", "reducing loose structs/enums, rebuilding code logic in general, reducing fn/methods + improving the ones that remain", "more advanced/modern rust code, newest lang features, functionality", and "no tame things please, ambition is not minor tweaks, counterfactuals, rebuilding as needed".

Before any edit:
1. Read each file of `OWNED` whole with every caller, the messages of the commits that last shaped it (`git log --oneline -5 -- <path>`), and `READS`
2. Load `rust:coding` with every reference, `code:refactor`, `code:test`, and the skill of any other language in `OWNED`
3. Read each crate the files call and each the ledger names for their concern, in source, and list each member that would complete a capability
4. List each capability the decisions and `docs/SHAPE.md` state for these files, and each input class a writer can send them, as whole, partial, or absent
5. Run the breaks of `BREAKS`, or one per test where none exist: this is the before

Treat the author's list of what the slice left as facts to close, never as a reason.

Then, in `code:refactor`'s order, remove, restructure, and deepen:
- Counterfactual first: what this consumer set would be if written today from its decisions and its crates' newest members, blind to its present form
- Rebuild toward it wherever it is smaller or deeper, and where the present form stands, say what it states that the counterfactual lacks
- Ask why each file, module, type, and step exists: where the reason is naive, rebuild the logic to need none of it, its place in the tree included
- Remove each declaration that states no fact of its own: a type an owner states, a variant no caller branches on, a forwarder, a one-reader helper
- Remove each parameter every caller passes alike, public item no consumer names, dependency row no code imports, and type a tuple or std type states
- Complete each partial or absent capability across its whole scope, test-first, through a crate member or a stronger form, never beside the code
- Make each function left total over its input, its rule rebuilt where a simpler one gives the same outputs, written in the newest form that states it
- Make it cheaper: one pass in place of 2, a borrow where an allocation was, no feature or derive that buys nothing
- Measure run-time cost at a relevant bound, never claim it from changed syntax
- In `deepen`, close each weakness of `KNOWN` test-first, its row failing before the smallest code passes it, or return it with what stops it
- Land each finding of `REPORTS` after your own rebuild, applied, bettered, or refused with a fact as `.claude/briefs/land.md` states

Limits:
- Every input the specs accept is served after: a dropped case is a regression, and an input only the old code accepted goes with its test
- No lint lowered and no check narrowed, and no move, split, rename, alias, or compression stands in for a reduction (`docs/STANDARD.md` rule [13])
- Decisions of `docs/DESIGN.md` reopen only with a fact (a spec line, a source line, a run), and the amended text goes in your report
- Lints that seem to force a form are read in their own source before you name one as the reason (`~/Developer/Rasm/tools/dylint`, read-only)

Behavior changes are test-first. A test the rebuild breaks for its shape alone is rewritten to the new shape or deleted, a test that cannot fail is deleted, and each break of the before is caught after, with one added for each fault closed.

Read the resulting files as a fresh implementation before you report: a rule checked twice, an abstraction with one reader, a consumer still calling an old path. A pass with nothing to change names the alternatives tested and why each failed.

Report:
1. Per file, what it is for and what changed, and why
2. Counterfactual, and where the result departs from it
3. Capability list before and after, with each crate member now called
4. Each finding of `REPORTS` and each weakness of `KNOWN`: applied, bettered, closed with its test and break, or refused with its fact
5. Each public shape changed, with its readers, and each decision amended, with its new text
6. Each live case's output, and what you would rebuild next and could not reach, with the file that holds it

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`, `OWNED`, `READS`, `PACKAGES`; optional: `MODE`, `HELD`, `KNOWN`, `REPORTS`, `BREAKS`, `LIVE`, `OWNER`, `WORDS`
