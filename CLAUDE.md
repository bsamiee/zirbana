# [ZIRBANA]

Zirbana is a software development kit for a whole backend, with a Rust engine. `docs/BRIEF.md` governs every other file, and `docs/STANDARD.md` governs every line of Rust and the order of work.

## [01]-[RESUME]

At the start of a session and after each compaction of context, before any edit:

1. Read `docs/STANDARD.md` whole, then `docs/BRIEF.md` and `docs/SHAPE.md`, then the sections of `docs/DESIGN.md` and `docs/ARCHITECTURE.md` the open phase names
2. Load the `rust:coding` skill and read every reference file of it the open phase touches, then load `code:refactor` and `code:test`
3. Run `mise run gate`, and read `git status` and `git log --oneline -15`
4. Find the open cell in section 06 of `docs/STANDARD.md`, and continue that lane of that phase

## [02]-[RULES]

- `mise run gate` passes before a change is called done, and a census change is accepted in the commit that causes it
- Test first: a golden document or a live test fails, then the smallest code passes it
- Before a crate of the ledger (`docs/STANDARD.md` section 03) is first used, read its source at the pinned release under `~/.cargo/registry/src`, and call its member in place of writing one
- No `allow` attribute, no wrapper that only forwards, no type ahead of its consumer
- A structural change to the repository needs proof from named Rust projects, read from their source, before it is proposed
- Newest only: each crate, tool, and setting is at its newest release, a prerelease included, and nothing is written for an older one
- Work delegated to another agent is reviewed line by line against the standard by the session that delegated it, and its claims are checked against the gate
- Each lane of each phase is committed when its gate is green, as `Phase NN lane: ...`, with loose work beside it, and no commit waits for approval
- Section 06 of `docs/STANDARD.md` is updated in the commit that lands a lane
- A landed lane is the moment to stop and compare: reread the specs the phase rests on, and correct a document only where it and the code differ
- A focused second reading of landed files by another model (`delegate:antigravity`, `delegate:codex`) feeds the rebuild and deepen lanes

## [03]-[TEAM]

Up to five Opus agents and five `agy` runs work at a time, each fresh and each on one scoped task. A lane that can move never waits on a free slot being filled elsewhere, and no agent is started to redo work another holds.

| [INDEX] | [TASK]  | [RUN_BY] | [DOES]                                                                                | [BRIEF]                     |
| :-----: | :------ | :------- | :------------------------------------------------------------------------------------ | :-------------------------- |
|  [01]   | Front   | Opus     | Builds one slice test-first                                                           | `.claude/briefs/front.md`   |
|  [02]   | Ahead   | Opus     | Writes the next slice's tests from the specs, unwired, while the current one is built | `.claude/briefs/ahead.md`   |
|  [03]   | Rebuild | Opus     | Rebuilds named files it did not write, with no report to follow                       | `.claude/briefs/rebuild.md` |
|  [04]   | Review  | `agy`    | Reads three or four files in depth and reports code changes by `path:line`            | `.claude/briefs/review.md`  |
|  [05]   | Tests   | `agy`    | Reads test files as detectors and reports each test's source and break                | `.claude/briefs/tests.md`   |
|  [06]   | Land    | Opus     | Lands one report: applies, betters, or refuses each finding                           | `.claude/briefs/land.md`    |
|  [07]   | Prose   | Opus     | Corrects the documents with `writing:prose` after each phase lands, adding nothing    | `.claude/briefs/prose.md`   |

- A brief is sent as it is written, with the target appended after its last line: files, a report path, or a slice with its decisions. No other sentence is added, so every pass of one kind reads one instruction
- An Opus agent is told to read its brief file and follow it. An `agy` run takes the brief as its prompt: `agy -p "$(cat .claude/briefs/review.md) <target>" --disable-slash-commands --model gemini-4-neon --effort xhigh --settings '{"permissions":{"deny":["write_file(*)"]}}' --output-format json --print-timeout 60m > <report>.json`, and its report is `.response` of that file
- Agents work in this checkout, never in a worktree: a brief names the files an agent owns, and no two running agents own one file
- An agent runs the checks of its own crate (`cargo clippy -p`, `cargo nextest run -p`), and leaves the full gate, the census, and the commit to the session that directs it
- An agent never runs `git add -A`, `git commit`, or a command that rewrites files it does not own
- The directing session reads every returned diff line by line against `docs/STANDARD.md` and commits each lane on its own: on the checks of the lane's crates while other agents hold work in the checkout, and on `mise run gate` at each quiet point and before a phase's front lane is marked landed
- A file fresh from the front lane takes a rebuild by an Opus agent that did not write it, and a file rebuilt once takes review and landing passes after that, as often as a slot is free. No file is finished, and section 06 of `docs/STANDARD.md` shows which have had no pass
- Review and landing are two agents: `agy` reads and reports, and one Opus agent lands that report. The landing agent explores nothing again: it applies what is right, refuses in writing what is wrong, and does better where a stronger form exists, with fewer lines, types, and public items, and more depth
- Tests are reviewed as code is: a test that cannot fail is deleted, never kept, and tests of a slice are written ahead of its code where the specs and the slice before it fix their form
- Work is sequential where one slice reads another's types and parallel everywhere else: section 06 of `docs/STANDARD.md` states which phases and slices run beside each other
