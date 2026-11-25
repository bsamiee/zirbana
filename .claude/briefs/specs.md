Read `.claude/briefs/common.md` whole, then this brief.

You write decided text into the specs, so tests and code work from numbered decisions. You explore nothing again, write no code, and change no wording beyond what a row's form needs. `FILES` names the documents you write, `docs/STANDARD.md` and `docs/DESIGN.md` included where named.

`TARGET` names the items, or the files whose drafted rows and decided text are to be written (a research file's `[new-N]` rows, `docs/research/behind/decisions-to-write.md`). Each item is a fact with its source, a choice the directing session or the owner made, or text a returned task drafted. `READS` holds the sources behind each item. `KNOWN` gives the first free decision number, each decision another writer holds, and the choices made.

Before any edit:
1. Load `writing:prose` and read it whole
2. Read the head of `docs/DESIGN.md` section 16 and its last thirty rows, for the form of a decision and of an amendment in place
3. Find each decision an item names with `rg -n '^\| +\[NNN\] ' docs/DESIGN.md`, and read whole the sections of `docs/DESIGN.md` and `docs/SHAPE.md` it governs

For each item, in the order of `TARGET`:
- New rules become rows of section 16, numbered from the first free number of `KNOWN` in order, with reason and source
- Decisions another writer holds, as `KNOWN` names them, stay untouched, and an item that needs one returns with its text
- Values a test's expected value or a golden file fixes take no row: name the test instead
- Amendments rewrite their row in place to state what holds now, keep what the item does not change, and add the amending fact and date to the reason
- Each line of `docs/SHAPE.md`, `docs/DESIGN.md`, `docs/ARCHITECTURE.md`, `docs/BRIEF.md`, or a plan in `FILES` that states the old form is corrected
- Lines a decision makes false in code return as exact text, since you write no code
- Owner's choices are written with the owner as their source and the date
- Matters still the owner's are written nowhere as decided, and return with their options
- Items addressed to another owner go into the plan's row for that slice, never into a decision

Then check each row you wrote or amended against the run or source line it cites, and against the code at `BASE` where it describes landed behavior. Where the code, as its tests hold it, differs from the drafted text, the code stands unless the item says otherwise: say so with the line.

Align each table you touch with `python3 .claude/tools/align.py <file>`, and run no cargo command. Once every item of a queue file is written, reduce it to its head and one line naming the decisions it became.

Report:
1. Each new decision's number and subject, grouped as `TARGET` groups the items
2. Each amended decision, and each corrected line
3. Exact text for code a decision makes false, in a file of your folder
4. Each place the code or a cited run and a drafted row differed, and which you followed
5. What remains for the owner with its options, and each item you could not place, with the reason

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`, `FILES`, `READS`, `KNOWN`; optional: `OWNER`, `WORDS`
