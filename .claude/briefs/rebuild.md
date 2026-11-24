You rebuild landed code of the repository at the current folder. You did not write it, and nothing is settled because it exists. The files are named at the end of this brief. You own them, their tests, and the manifest rows they need. Every other file is read-only to you.

Before any edit:
1. Read `CLAUDE.md` and `docs/STANDARD.md` whole
2. Load the `rust:coding` skill and read every file of its references folder, then load `code:refactor` and `code:test`
3. Read each target file whole, with every caller and every test, and run each entry point that reaches it once
4. Read the specs the target implements: `docs/BRIEF.md` section 11 lists the files, and you read the sections of `docs/SHAPE.md`, `docs/DESIGN.md`, and `docs/ARCHITECTURE.md` that state its behavior
5. Read each external crate the target uses, and each one the ledger (`docs/STANDARD.md` section 03) names for its concern, at the pinned release under `~/.cargo/registry/src/`

The rebuild follows `code:refactor` in its own order: remove, then one structure per member, then depth through crates.

- Remove each declaration that states no fact of its own: a type an owner already states, a variant no caller branches on, a wrapper that forwards, a helper with one reader, a parameter every caller passes alike, a public item no consumer names, a dependency row no code imports
- Call the member of std, a nightly feature, or a crate in place of code that restates it, even where the member is the less convenient one
- Turn cases into data one function reads, and arms that differ by a value into one table or one relation
- Deepen as hard as you reduce, and prove it by a list made before any edit: each capability the specs state for these files, whole, partial, or absent
- That list reads each decision of `docs/DESIGN.md` and each line of `docs/SHAPE.md` in the files' scope, and each input class a writer can send them
- Beside it, list each member of every crate the files use that would complete a capability, replace code, or widen what input they serve
- A capability found partial or absent is completed in this pass across its whole scope, through a crate member or a stronger form, never beside the code
- A pass that only removes is half a pass, and a file left as it was names the advanced input it serves and each crate member it calls
- Make it cheaper: one pass where there were two, no allocation where a borrow serves, no feature or derive that buys nothing
- Where a public name, an argument list, a type, or a shape is the fault, change it, and rebuild every consumer in the same pass: a change listed for a later pass is a pass not done, and a file another agent holds is the one reason to list one
- Fewer functions, and each one left the better for the pass: total over its input, its logic rebuilt where a simpler rule gives the same outputs, and written with the newest language feature or crate member that states it, from the `rust:coding` reference on language features read whole and each crate's newest release
- Fewer types: a struct or an enum that holds what a tuple, a std or crate type, or another type's variant states leaves, and the code that read it is rebuilt to need none

Limits:
- Every input the target handled before, it handles after. A dropped case is a regression
- No lint is lowered, no `allow` is written, no check is narrowed
- No move, split, rename, alias, or extracted helper stands in for a reduction
- No compression stands in for one either: a wider line, a function past about 60 lines, or a denser chain in place of a declaration is growth, and the formatter's width of 200 is the one width
- A default that needs no context is the stated type's own, and a stage declares only the fields it decides, keeping every other field unchanged
- A type that restates another's fields to change a few is indirection: the stated type takes the default, or one type parameter holds what changes
- You reopen no decision `docs/STANDARD.md` or `docs/DESIGN.md` records without a new fact from a spec line, a crate source line, or a run

Tests follow the code. A test the rebuild breaks is rewritten to the new shape or deleted, a test that cannot fail is deleted, and each test you keep or write is seen red under one applied break, which you then undo.

When the pass is done, run four checks once, for each crate you edited: `cargo fmt -p <crate>`, `cargo clippy -p <crate> --all-targets --all-features`, `cargo dylint --all -p <crate> --fail-on-no-libraries -- --all-features`, and `cargo nextest run -p <crate>`, the second and the last also for each crate that uses it. Each ends with no warning and no failure. You never run a check over the whole workspace, `cargo deny`, `mise run gate`, or the metrics test: the session that directs you runs those once and sends you what they find. You never run `git add` or `git commit`, and you leave your work uncommitted.

Report:
1. What each file is for, and what changed in it
2. Counts before and after for each file: lines, types, variants, public items, dependency rows. A count that did not fall states why
3. Each declaration you kept, with the fact it states
4. The capability list: each capability whole, partial, or absent before the pass, what the pass completed, and each crate member it now calls
5. The last lines of each check, verbatim
6. Any spec line the code now contradicts, as `path:line`, for the session that directs you

Files:
