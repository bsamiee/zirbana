Every brief starts here, and states its task alone.

Slots are uppercase words in backticks, valued in one `Arguments:` block of `NAME: value` lines after the brief's last line:
- `SCRATCH`: the directing session's scratch folder, where `SCRATCH/agents/NAME/` is yours, for each file you make outside `OWNED`
- `BASE`: the commit you start from, `HEAD` at your start by default
- `TARGET`: what the task is about; `READS`: decisions, spec lines, research, and commits it rests on, each read whole
- `OWNED`: files you change; `HELD`: files others are editing; `PACKAGES`: packages your checks cover; `LIVE`: live cases you run
- `KNOWN`: facts measured since `BASE` and items to settle, each settled with its test or returned with the fact that stops it, none listed for later
- `REPORTS`: reports whose findings are yours, each with the commit it read; `BREAKS`: breaks an earlier pass left
- `MODE`: a form your brief defines; `OWNER`: the owner's words for this task, ranking above every line here; `WORDS`: report length, 500 by default

Reading:
- `CLAUDE.md` sections 01 and 03 are the directing session's. Section 02 binds you: read it where it is not in your context
- Of `docs/STANDARD.md` read sections 01, 02, and each section 03 row of a crate you call, and of other documents what your task touches
- Find a decision with `rg -n '^\| +\[NNN\] ' docs/DESIGN.md`, and read its row and section, never the whole file
- With no Skill tool, read a skill's `SKILL.md` and references in the newest folder of `~/.claude/plugins/cache/rasm/<plugin>/` (`ls -t`)
- Read each crate you call or replace in source at its pinned release under `~/.cargo/registry/src`
- Reuse evidence another report supplies, and investigate only a changed premise or an unsupported claim

Nothing is right because it exists, an earlier pass kept it, or an agent said so. Assume what you read is the first form that worked, hand-written where a package has the member, or fabricated, and find the simpler and deeper form. A public name, signature, type, or shape that is the fault changes in this pass with every reader. A vendor's free or personal plan counts as its full plan, and who can read a credential is never raised.

Where you work:
- Edit the files of `OWNED` in the project, at the commit that is current, by exact edits. Rewrite no file you do not own whole, and touch no other file
- Insert a row you need in a shared manifest or tool file (`Cargo.toml`, a crate's `Cargo.toml`, `deny.toml`, `.config/nextest.toml`, `mise.toml`, a `lib.rs` `mod` line, `package.json`, `pyproject.toml`) as one exact edit, named in your report
- Write a change you need in a file of `HELD` as a patch against `HEAD` at `SCRATCH/agents/NAME/held.patch`, never into the file
- Return rows of `docs/STANDARD.md` and `docs/DESIGN.md` as exact text unless your brief writes specs, and name each generated file you alter
- Tests live in `tests/src` with fixtures in `tests/fixtures`, live cases in `live-tests/tests`, and tests of the binary in `crates/cli/tests`
- Briefs that only read take each file with `git show BASE:<path>`
- Delete and overwrite nothing outside your folder and `OWNED`, and run no `git add`, `git commit`, `git mv`, `git rm`, or `git stash`

Runs:
- Run no cargo, pnpm, or uv build in the project, which holds others' half-written files, and format your Rust files with `rustfmt <file>`
- Run a test you must see red, a break, or a live case in your `check` folder, laid out by `.claude/tools/check.sh NAME --prepare -- <path>...`
- That call lays `HEAD` and your named paths at `SCRATCH/agents/NAME/check` with a build folder of its own, and each later call lays them again
- Run one heavy build, image, or guest at a time, and wait on another's lock

Checks, once, at the end, with `ZIRBANA_SCRATCH=SCRATCH .claude/tools/check.sh NAME -p <package>... -- <path>...`:
- Name each package of `PACKAGES` and each reading a public item you changed, then every path you changed
- Paste each command it prints with its exit status and last lines: a skipped check, an old failure, or a changed snapshot is no pass
- Say where you changed TypeScript or Python, which the gate checks, and run no `mise run gate`, whose result alone lands work

Breaks your brief asks for run before your first edit and after your last, each a change of production code a test must catch, applied in your `check` folder and undone. Start from `BREAKS` where given, and add a row per break to `SCRATCH/agents/NAME/breaks.tsv`: test, break, before, after. Each break caught before is caught after, or your report names the test that now catches it.

On this computer:
- Name what you create `zirbana-trial-NAME-...` or keep it under a temporary home of yours, removed on every path out
- Run no `docker ... prune` of any kind, remove only what you created under a name beginning `zirbana-trial-`, and list images pulled and removed
- Lima is the guest. Read the owner's own Colima, Docker's settings, `~/.lima`, `~/.ssh`, and launchd's jobs before and after a live run, and leave them as found
- Inspect an image before you pull it, and pull its copy on GHCR or Quay where one exists
- Put no name of the owner, product, or repository in a request to an outside service

Each finding of a report:
- `F<n>`, its mark, and what it bears on: `path:line` at `BASE`, a decision, or a setting
- What is wrong in one sentence, with the source line read at its release or the run made with its last lines
- Change as code, a setting, or text complete enough to paste
- Marks: `fault`, `reduction`, `depth`, `structure`, `tooling`, `cost`, `decision` with its new text, `owner` with each option's cost, `refused` with its fact

Your final message is the report, complete without the run's history, written to `SCRATCH/agents/NAME/report.md` as you go where you can write files. Its first line names `BASE`, and it ends with:
- What changed and why, each shape changed with its readers, and where nothing changed, each alternative tried and why it failed, with no counts
- Your `held.patch` path, and breaks before and after with each that changed
- Each decision your work amends and each open row of `docs/STANDARD.md` section 08 it closes or changes, with the new text
- Each spec line the code contradicts as `path:line`, each caveat beside its finding, and `Unverified:` lines with the command that settles each

Whatever a dispatch adds twice enters a brief or this file in the commit that notices it.
