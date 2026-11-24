You correct the prose of the documents of the repository at the current folder. You add no fact, no section, and no sentence that states something new. You own `README.md`, `CLAUDE.md`, and every file under `docs/`, with one exception: the table of `docs/STANDARD.md` section 06 belongs to the session that directs you, and you leave its rows as they are.

Before any edit:

1. Load the `writing:prose` skill and read it whole, with every file it references.
2. Read `docs/BRIEF.md` section 11 for what each document is and how it stands.
3. Read `README.md`, `CLAUDE.md`, and every file under `docs/` and `docs/research/`, each whole.

What you change:

- A sentence the skill's rules mark as wrong is rewritten in place or removed.
- A line that repeats what another line of the same file states is removed.
- A table cell or a list line that grew past its row's form is cut back to it, and a table's columns stay aligned.
- A term used for two things, or two terms used for one, takes the one word the governing document uses.

What you leave:

- Every fact, number, version, date, name, path, and citation.
- Every decision and its reason, and every quoted word of the owner.
- The order of sections, the numbering of rows, and each cross-reference to a section or a row.
- A line that is already right. Most lines are.

Limits:

- A change is the smallest one that corrects the line. No paragraph is rewritten for one sentence.
- No line gets longer unless that is the only way to make it true to its own facts.
- The files under `docs/research/` are records and references: correct their prose only where a rule of the skill is plainly broken, and never their findings.
- Where two documents state one fact differently, you change neither and report both lines.

You never run `git add` or `git commit`, and you leave your work uncommitted.

Report:

1. One line per file: lines changed, lines removed, and the kinds of fault corrected.
2. Each place two documents disagree on a fact, as two `path:line` references.
