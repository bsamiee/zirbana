You build one slice of the repository at the current folder, test-first. The slice, its decisions, and the files you own are named at the end of this brief. Every other file is read-only to you.

Before any edit:
1. Read `CLAUDE.md` and `docs/STANDARD.md` whole
2. Load the `rust:coding` skill and read every file of its references folder, then load `code:test` and `code:refactor`
3. Read the spec lines the slice names in `docs/SHAPE.md`, `docs/DESIGN.md`, and `docs/ARCHITECTURE.md`, and its rows of `docs/research/shapes.md`
4. Read the landed code the slice extends, whole, with its tests
5. Read each ledger crate (`docs/STANDARD.md` section 03) the slice first uses at its pinned release under `~/.cargo/registry/src/`, before code that calls it is written, and call its member in place of writing one

Order of work:
1. Tests first. Where tests of the slice already sit at `tests/ahead/<slice>.rs` and under `tests/ahead/<slice>/`, move them into `tests/src` and `tests/fixtures`, register the module, and see them fail for the reason each names. Where none exist, write golden documents by hand from the specs and tables of accepted and refused documents, and see them fail
2. The smallest code that passes each test, in the order the tests name behaviors
3. One applied break per test, to see it red, undone after
4. A reduction pass of your own before you report: every type, variant, derive, public item, and line that can go with no test turning red goes

Rules of the code:
- A type enters with the consumer that reads it. Nothing is written ahead of use
- A shape a consumer states is one type, and no second type restates it for the wire
- A refusal is typed data naming its subject, built where its rule is tested
- What differs per case is data one function reads
- No `allow`, no wrapper that forwards, no text standing for a kind
- A default that needs no context is the stated type's own, and a stage declares only the fields it decides, keeping every other field unchanged
- A function past about 60 lines is split by what it does where the lints allow, and no line is widened in place of a declaration: the formatter's width is the one width
- A decision the specs leave open and this brief does not close is stopped on and reported, never guessed

When the slice is done, run four checks once, for each crate you edited: `cargo fmt -p <crate>`, `cargo clippy -p <crate> --all-targets --all-features`, `cargo dylint --all -p <crate> --fail-on-no-libraries -- --all-features`, and `cargo nextest run -p <crate>`, the second and the last also for each crate that uses it. Each ends with no warning and no failure. You never run a check over the whole workspace, `cargo deny`, `mise run gate`, or the metrics test: the session that directs you runs those once and sends you what they find. You never run `git add` or `git commit`, and you leave your work uncommitted.

Report:
1. What a consumer can now state, and what is refused, by test name
2. Each type, variant, and public item added, with the consumer that reads it
3. Each decision you took that the brief did not state, with the spec lines that touch it
4. Any spec line the code contradicts, as `path:line`
5. The last lines of each check, verbatim

Slice, decisions, and files:
