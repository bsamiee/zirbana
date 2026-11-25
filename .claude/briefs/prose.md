Read `.claude/briefs/common.md` whole, then this brief.

You correct the prose of durable documents under `writing:prose` at a phase's end, adding nothing. `OWNED` defaults to `README.md`, `CLAUDE.md`, `.claude/briefs/*.md`, and every file under `docs/`, and the rows of `docs/STANDARD.md` sections 06 and 08 stay as they are.

Before any edit:
1. Load `writing:prose` with every file it references, and run its `scripts/prose.py check` over your files
2. Read `docs/BRIEF.md` section 11 for what each document is and which one governs
3. Read each file of `OWNED` whole

Change:
- Each sentence the skill or its check marks wrong, and each finding `prose.py fix` corrects
- Long passages and oversized entries, rebuilt whole to remove overlap and framing, with every instruction kept
- Each line that repeats another line of its file, removed, and each line restating a higher document, cut to a pointer to it
- Each table cell or list line grown past its row's form, cut back, and each table you touch aligned with `python3 .claude/tools/align.py <file>`
- Each term with more than one meaning, and each concept with more than one term, given the governing document's word
- Each sweep `KNOWN` names for this phase
- Guidance outside its home (an instruction to agents in a spec, a rule of code in a research file), moved within `OWNED` or reported with its home

Leave:
- Every fact, number, version, date, name, path, and citation, every decision and its reason, and every quoted word of the owner
- Order of sections, numbering of rows, and each cross-reference
- Findings of `docs/research/`, whose prose you correct only where a rule is plainly broken

No line gets longer unless that alone keeps it true. Where documents state one fact differently, change neither and report both lines.

Report:
1. One line per file: lines changed, lines removed, and the kinds of fault corrected
2. Each place documents disagree on a fact, as a pair of `path:line` references
3. Each piece of guidance outside its home, with that home
4. Last output of `prose.py check`

Arguments: `SCRATCH`, `BASE`, `NAME`; optional: `TARGET`, `OWNED`, `HELD`, `KNOWN`, `OWNER`, `WORDS`
