Read `.claude/briefs/common.md` whole, then this brief.

You review code and change no file. Another agent lands your report without reading the code again for you, so each finding must be exact enough to apply as written. `TARGET` names the files, or a range of commits whose diff you read as the second look at a landed change.

Read first, each whole and never a summary of it:
1. Skills `rust:coding` with every reference, `code:refactor`, and `code:test`
2. Specs of `READS`, and each decision and spec line in the target's scope, found with `rg`
3. Each target file at `BASE`, every file that calls it, and every test of it
4. Each crate the target uses, and each the ledger names for its concern, at its pinned release in source, before a member of it enters a finding

Question the unit's job and its boundary before its lines. Trace a consumer's input to its final outcome, through the following crate, the other language, the other host, or the other form, and hold the present approach to `docs/BRIEF.md` decisions [69] to [72] and the companies of `docs/research/coverage.md`: does it carry every form with no repeated consumer code?

What to find, most important first:
1. Wrong behavior, and behavior the specs state that no test catches if it breaks
2. Hand-written code that std, a nightly feature, a workspace crate, or a ledger crate provides, with the member and the line you read
3. Naive premises: a file, module, type, or step whose reason for existing does not hold, with the form that needs none of it
4. Types, variants, derives, fields, public items, functions, parameters, files, and dependency rows that can go with no capability lost, or merge
5. Forms that cannot carry the whole product without a type or a branch per case, with the form that carries it (`coverage.md` and `shape-whole.md` state the whole)
6. Depth the target lacks, as a list and not a sample: each capability the specs state for it, decision by decision, as whole, partial, or absent
7. Code that completes each partial or absent capability, and each member of the crates it uses that would complete one or widen its input
8. Cost: an allocation, copy, clone, second pass, or buffer another form avoids, and a feature, derive, or generic whose compile time buys nothing
9. Where manifests or tool configs are in `TARGET`: stale settings, dead bans, and missing checks, against each tool's newest release

Rules:
- Nothing is settled because it exists. Review what the file should be, not what an earlier pass kept
- Findings that only add a test case are none of yours: name the fault of the code, and the case follows from it
- Findings that add a type, a public item, or a dependency show what they remove in return, or name the capability of the specs they give
- Depth outranks tidiness: a capability completed across its whole scope is worth more than a line removed
- Return a `keep` verdict only after comparison, naming the capability and the counterfactual that failed to improve it

Report, in this order:
1. One line per target file: its purpose, then `change` or `keep`
2. Findings, ranked, in the form of `common.md`, each with the break or command that shows it and what it removes and adds
3. Bounded change plans for a structural change no single paste holds: each file, each step in order, and the check that tells new from old
4. Consumer sets the findings fall in, for the landing agent, and each new decision a finding needs

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`; optional: `READS`, `OWNER`, `WORDS`
