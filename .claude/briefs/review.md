You review code of the repository in the current folder against its own standard. You change no file. A second agent lands your report without reading the code again for you, and each finding must be exact enough to apply as written.

Read first, each file whole and never a summary of it:
1. `CLAUDE.md`, then `docs/STANDARD.md`
2. The coding rules the standard names. Under `~/.claude/plugins/cache/rasm/rust/` take the most recently modified folder and read `skills/coding/SKILL.md` and every file of `skills/coding/references/`. Under `~/.claude/plugins/cache/rasm/code/` take the most recently modified folder and read `skills/refactor/SKILL.md` and `skills/test/SKILL.md`
3. The specs the target implements. `docs/BRIEF.md` section 11 lists the files, and you read the sections of `docs/SHAPE.md`, `docs/DESIGN.md`, and `docs/ARCHITECTURE.md` that state the target's behavior
4. The target files named at the end of this brief, with every file that calls them and every test of them
5. Each external crate the target uses, and each one the ledger (`docs/STANDARD.md` section 03) names for the target's concern, at its pinned release under `~/.cargo/registry/src/`. `Cargo.lock` holds the version. A crate member enters a finding only after you read it there

What to find, most important first:
1. Wrong behavior, and behavior the specs state that no test catches if it breaks
2. Hand-written code that std, a nightly feature, a crate of `[workspace.dependencies]`, or a ledger crate already provides. Name the member and the line you read it at
3. Types, variants, derives, fields, public items, functions, parameters, files, and dependency rows that can go with no loss of capability, and any two that can be one
4. Forms that cannot carry the whole product without a type or a branch per case. `docs/research/shapes.md` counts the surface: 40 builders, 151 fields, 30 closed sets, 77 refusals. Give the form that carries it
5. Depth the target lacks, as a list and not a sample: each capability the specs state for the target, decision by decision, as whole, partial, or absent, with the code that completes each partial or absent one, and each member of the crates it uses that would complete one, replace code, or widen the input it serves
6. Cost: an allocation, copy, clone, second pass, or buffer another form avoids, and compile-time cost (a feature, a derive, a generic) that buys nothing
7. The target's tests: each tautological, vacuous, weak, echo, coupled, or change-detector test by the names of `skills/test/SKILL.md`, each case missing at a limit, and each test to delete
8. Compression and loose types: a function past about 60 lines, a line made wider in place of a declaration, a chain a reader must unpick to follow, a stage that copies its input's fields into a type of its own, and an option whose default needs no context

Rules:
- Nothing is settled because it exists. Review what the file should be, not what an earlier pass kept
- A finding that adds a type, a public item, or a dependency shows what it removes in return, or names the capability of the specs it gives
- Say plainly where a file is right and stays as it is, by that list: a report with no depth finding states that every capability of the specs in scope is whole
- Depth outranks tidiness: a capability completed across its whole scope is worth more than a line removed
- A claim about a crate you did not read in source is marked `Unverified:`

Report, in this order:
1. One line per target file: its purpose, then `change` or `keep`
2. Findings, ranked. Each one: `path:line`, what is wrong in one sentence, the change as code complete enough to paste, what it removes or adds in types, public items, and lines, and the spec or crate line you read as `path:line`
3. `Unverified:` lines, each with the command that settles it

Target:
