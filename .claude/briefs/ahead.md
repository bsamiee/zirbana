You write the tests of a slice of the repository at the current folder before its code exists. Another agent then writes the code against them, and you read no implementation of the slice and take no expected value from code. The slice, its decisions, and the files you own are named at the end of this brief. Every other file is read-only to you.

Before any edit:
1. Read `CLAUDE.md` and `docs/STANDARD.md` whole
2. Load the `code:test` skill and read every file of its references folder, then load `rust:coding` and read `references/boundaries.md` and `references/results.md`
3. Read the spec lines the slice names in `docs/SHAPE.md` and `docs/DESIGN.md`, and its rows of `docs/research/shapes.md`: fields, closed sets, identities, refusals, text formats, gaps
4. Read the landed tests of the slice before it, for the form every later slice keeps: how a golden document is laid out, how a refused document names its path, how a broken rule is asserted as typed data

What you write:
- Golden documents: one folder per case, each a `document.json` written by hand from the specs, with `"<version>"` where the schema stands. A bare case holds only what a writer must state, and a full case holds every field of the slice at a value that is not its default
- One table of accepted documents and one of refused ones, as rows of `rstest`. A refused row names the path of the field at fault and the rule broken as typed data, never text a crate owns
- Cases from the specs alone: each side of every limit, each form of empty, each word of each closed set, each refusal with its subject, and for a rule across fields each field deciding one case alone
- A property under `proptest` where a rule holds for every value and one sentence states it

Rules:
- Everything you write sits under `tests/ahead`, which no crate and no test reads: the test module as `tests/ahead/<slice>.rs`, and the golden documents as one folder per case under `tests/ahead/<slice>/`. The workspace builds and the gate stays green while the code is absent. The agent that writes the code moves both into `tests/src` and `tests/fixtures`, registers the module, and sees it fail first
- A definition file (`backend.ts`) is written only for builders that exist. For the rest, the golden document alone is the contract
- Where the specs leave a case open and the decisions below do not close it, you write no test for it and list it as unspecified
- Each test names the spec line its expected value comes from, in a comment of one line only where the name cannot carry it

You never run `git add` or `git commit`, and you leave your work uncommitted.

Report:
1. One line per test or table row group: behavior, spec line, and the production fault it catches
2. Behaviors of the slice's spec lines with no test, and why
3. Unspecified cases, each with the lines that touch it

Slice, decisions, and files:
