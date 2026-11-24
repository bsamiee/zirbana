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

- One to four fresh agents work at a time, each on one scoped task: the front lane, one rebuild of named files, one deepen of a named weakness, or one reading that returns facts
- Agents work in this checkout, never in a worktree: a brief names the files an agent owns, and no two running agents own one file
- An agent runs the checks of its own crate (`cargo clippy -p`, `cargo nextest run -p`), and leaves the full gate, the census, and the commit to the session that directs it
- An agent never runs `git add -A`, `git commit`, or a command that rewrites files it does not own
- The directing session reads every returned diff line by line against `docs/STANDARD.md` and commits each lane on its own: on the checks of the lane's crates while other agents hold work in the checkout, and on `mise run gate` at each quiet point and before a phase's front lane is marked landed
- Every landed file is rebuilt once by a reader that did not write it, and section 06 of `docs/STANDARD.md` shows which are still owed
- Review and landing are two agents: a second model family (`agy`, through `delegate:antigravity`) reads three or four landed files in depth against the standard and returns a report of code changes by `path:line`, and one Opus agent with the skills loaded and the docs read lands that report
- The landing agent explores nothing again: it applies what is right, pushes back in writing where a finding is wrong, and does better where a finding points the right way but a stronger form exists, with fewer lines, types, and public items, and more depth
