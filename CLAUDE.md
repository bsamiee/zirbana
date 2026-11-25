# [ZIRBANA]

Zirbana is a software development kit for the whole backend and infrastructure of a company built from nothing, with a Rust engine: one definition grows from one machine to a cluster, to more regions, and from self-hosted to hosted with no code moved. `docs/BRIEF.md` governs every other file, and `docs/STANDARD.md` governs every line of Rust and the order of work.

## [01]-[RESUME]

At session start and after each compaction, before any edit, with context kept under 300,000 tokens:
1. Read `docs/STANDARD.md`, `docs/BRIEF.md`, `docs/SHAPE.md`, `docs/ARCHITECTURE.md`, and `docs/DESIGN.md` whole
2. Read `docs/research/coverage.md` and `docs/research/shape-whole.md` whole, since they hold what the product is for a real company, then under `docs/research` only files an open phase names below, agents read the others
3. Load `rust:coding` with each reference an open phase touches, then `code:refactor` and `code:test`, and `writing:prose` before a document edit
4. Read every file of the project's memory folder that `MEMORY.md` lists, `git status --short`, `git log --oneline -15`, running agents through `ListAgents`, and unread reports in the scratchpad
5. Find open cells in section 06 of `docs/STANDARD.md`, continue each, and fill every free slot of section 03
6. Run `mise run gate` on an export of `HEAD` (`git archive HEAD | tar -x -C <scratch>`) while agents hold uncommitted work

Research files by phase:

| [INDEX] | [PHASE]                      | [FILE]                                                                                                                                                                                    |
| :-----: | :--------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
|  [01]   | [03] Shapes                  | `shapes.md`, `environment.md`, `declaring-forms.md`, `option-types.md`                                                                                                                    |
|  [02]   | [04] Catalog and resolver    | `resolver.md`                                                                                                                                                                             |
|  [03]   | [05] This computer           | `this-computer.md`, `docker-access.md`, `ready-probes.md`, `reachability.md`                                                                                                              |
|  [04]   | [06] Parts                   | `phase-06-plan.md`, `parts.md`, `postgres-19.md`, `queue-store.md`, `image-distribution.md`, `accessors-typescript.md`, `accessors-python.md`, `accessors-csharp.md`, `accessors-rust.md` |
|  [05]   | [07] One machine             | `phase-07-plan.md`, `one-machine.md`, `build-input.md`, `lima-alone.md`                                                                                                                   |
|  [06]   | [W1] to [W3] Worker          | `worker-contract.md`, `queue-store.md`, `queue-alternatives.md`, `packaging-and-workers.md`                                                                                               |
|  [07]   | Crate choice, any phase      | `crates.md`, `versions.md`                                                                                                                                                                |
|  [08]   | Repository structure         | `rust-architecture.md`                                                                                                                                                                    |
|  [09]   | The whole product, any phase | `coverage.md`, `shape-whole.md`, `work-tools.md`, `queue-model.md`, and each of `work-model.md`, `observation.md`, `growth.md`, `integrations.md`, `delivery.md` once written             |
|  [10]   | Findings not yet landed      | `behind/decisions-to-write.md`, and each file of `behind` that open row [175] of `docs/STANDARD.md` names                                                                                 |

- Reports and diffs are read when acted on, a report through `jq -r .response <report>.json`
- Agents read whole files for the directing session wherever a summary serves, and return facts by `path:line`

## [02]-[RULES]

- The product is one definition for the whole backend and infrastructure of a company built from nothing (`docs/BRIEF.md` decisions [69] to [72]): every category such a company needs is inside, and a category in doubt is inside
- A design is held against the ten companies of `docs/research/coverage.md`: one that makes any of them write a second file, or move code as it grows to more machines, a cluster, a region, or a vendor's form, is refused
- A choice that shapes the product is one proper form found by research, never an optional field or two paradigms side by side, and two requests never share a server, a limit, or a failure in silence
- A recommendation reaches the owner with each caveat its research states
- `mise run gate` passes before a change is called done, and a metrics change is accepted in the commit that causes it
- Test first: a golden document or a live test fails, then the smallest code passes it
- Before a crate of the ledger (`docs/STANDARD.md` section 03) is first used, read its source at the pinned release under `~/.cargo/registry/src`, and call its member in place of writing one
- No `allow` attribute, no wrapper that only forwards, no type ahead of its consumer, no placeholder file or stub module
- A doc comment names no index in square brackets, since rustdoc reads `[01]` as a link and `cargo doc` of the gate fails on it
- A default that needs no context is the stated type's own, and a stage declares only the fields it decides, keeping every other field unchanged
- A structural change to the repository needs proof from named Rust projects, read from their source, before it is proposed
- Newest only: each crate, tool, and setting is at its newest release, a prerelease included, and nothing is written for an older one
- Work delegated to another agent is reviewed line by line against the standard by the session that delegated it, and its claims are checked against the gate
- Each kind of work on each phase is committed when its gate is green, as `Phase NN <work>: ...`, with loose work beside it, and no commit waits for approval
- Section 06 of `docs/STANDARD.md` is updated in each commit that lands work
- A landing is the moment to stop and compare: reread the specs the phase rests on, and correct a document only where it and the code differ
- A focused second reading of landed files by another model (`delegate:antigravity`, `delegate:codex`) feeds rebuild and deepen work

## [03]-[TEAM]

Three groups work at once, each agent fresh and on one scoped task, and each task is one role of `[WORK_THROUGHPUT]` in the owner's global instructions:

| [INDEX] | [GROUP]  | [SLOTS]                                                               | [WORK]                                                                      |
| :-----: | :------- | :-------------------------------------------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | Phases   | One agent per slice that can run                                      | Front and ahead tasks of every phase section 06 of `docs/STANDARD.md` opens |
|  [02]   | Behind   | Three to five Opus agents, five `agy` runs, two or three `codex` runs | Rebuild, review, tests, land, and prose tasks over committed files          |
|  [03]   | Research | Two or three Opus agents                                              | Research tasks: newest facts for open and coming phases                     |

| [INDEX] | [TASK]     | [ROLE]             | [RUN_BY] | [DOES]                                                                                                    | [BRIEF]                        |
| :-----: | :--------- | :----------------- | :------- | :-------------------------------------------------------------------------------------------------------- | :----------------------------- |
|  [01]   | Front      | Landing            | Opus     | Builds one slice test-first                                                                               | `.claude/briefs/front.md`      |
|  [02]   | Ahead      | Landing            | Opus     | Writes next slice's tests from specs, unregistered, while its predecessor is built                        | `.claude/briefs/ahead.md`      |
|  [03]   | Rebuild    | Reviewer/Rebuilder | Opus     | Rebuilds named files it did not write, with no report to follow                                           | `.claude/briefs/rebuild.md`    |
|  [04]   | Review     | Auditor            | `agy`    | Reads three or four files in depth and reports code changes by `path:line`                                | `.claude/briefs/review.md`     |
|  [05]   | Tests      | Auditor            | `agy`    | Reads test files as detectors and reports each test's source and break                                    | `.claude/briefs/tests.md`      |
|  [06]   | Land       | Reviewer/Rebuilder | Opus     | Applies, betters, or refuses each finding of one report                                                   | `.claude/briefs/land.md`       |
|  [07]   | Prose      | Doc-cleaner        | Opus     | Corrects documents under `writing:prose` after each phase, adding nothing                                 | `.claude/briefs/prose.md`      |
|  [08]   | Research   | Researcher         | Opus     | Reads newest sources for one question and writes facts into `docs/research`                               | `.claude/briefs/research.md`   |
|  [09]   | Attack     | Auditor            | `codex`  | Breaks code in a private copy of one commit and reports each fault its tests let through                  | `.claude/briefs/attack.md`     |
|  [10]   | Trial      | Landing            | Opus     | Runs one trial of `docs/ARCHITECTURE.md` section 09 on real systems, as a case of `live-tests` that stays | `.claude/briefs/trial.md`      |
|  [11]   | Land tests | Reviewer/Rebuilder | Opus     | Lands one audit of test files with breaks run before and after, deleting what cannot fail                 | `.claude/briefs/land-tests.md` |
|  [12]   | Design     | Researcher         | Opus     | Settles one topic of the whole product as one form, its draft attacked by a fresh agent before it reports | `.claude/briefs/design.md`     |

Dispatch:
- Briefs go out unchanged with their target appended: files, a report path, or a slice with its decisions
- The directing session's tools are `.claude/tools`, each reading its scratch folder from `ZIRBANA_SCRATCH`: `verify.sh <path>...` runs the gate on an export of `HEAD` with the named paths laid over it, `land.sh` commits only on `gate exit=0`, `agy.sh` and `suite.sh` start an audit, `sol.sh` an attack, and `align.py` aligns a document's tables
- A rebuild owns a whole consumer set, a crate with every reader and its tests, changes a faulty public shape with its consumers, and runs breaks before and after; a file another agent holds is reached by a patch against the commit the agent copied
- A design or research result that shapes the product takes a second round by a fresh agent before it is written as a decision, and the writer of a decision checks each drafted row against the run it cites
- Opus agents are told to read their brief file and follow it
- `agy` runs take a brief as prompt: `agy -p "$(cat .claude/briefs/<brief>.md) <target>" --disable-slash-commands --model gemini-4-neon --effort xhigh --settings '{"permissions":{"deny":["write_file(*)"]}}' --output-format json --print-timeout 60m > <report>.json`
- `codex` runs take the attack brief, or the review brief for landed code in question, in a copy of `HEAD` with a warm `target`: `timeout 90m codex exec --cd <copy> -m gpt-6.2-sol -c model_reasoning_effort='"xhigh"' -o <report>.md "$(cat .claude/briefs/<brief>.md) <target>" </dev/null`
- One `codex` run takes the tests of one crate or one large test file, so two or three cover what a phase landed
- Agents work in this checkout, never in a worktree, and no two running agents own one file
- Agents run their own crate's checks once, at the end (`cargo fmt -p`, `cargo clippy -p`, `cargo dylint -p`, `cargo nextest run -p`), and never `git add` or `git commit`
- The directing session alone runs workspace-wide checks, bans, and the gate, once per commit, and sends each finding to its file's agent

Phases:
- Slices run in order where one reads another's types, and at once everywhere else, as section 06 of `docs/STANDARD.md` states
- A phase is prepared by four tasks, each started when the one before returns: an inventory two phases ahead, deeper research on each topic that inventory ranks, drafted decisions one phase ahead, and tests while its predecessor is built
- Each preparing task is handed every earlier finding that bears on its phase, named by file: research, decisions, audits of related code, and trials already run
- The directing session accepts drafted decisions into `docs/DESIGN.md`, and brings the owner only a choice that changes what a consumer writes or sees, with its research
- A preparing task starts only when its inputs are settled: no inventory of a phase whose predecessor's shape is still open, and no tests on an undecided gap
- Front tasks of a prepared phase start the moment its predecessor's types are committed
- A drafted decision enters `docs/DESIGN.md` where it changes what a consumer writes or sees or what two crates agree on, and a value a golden file fixes is recorded by that file alone
- A trial of `docs/ARCHITECTURE.md` section 09 runs as a task of its own before the slice that rests on it

Behind:
- Passes remove, rebuild, and deepen: hand-written code a crate provides, text standing for a kind, and each type no consumer reads go
- No pass adds a type, a public item, or a line without a capability of the specs it gives
- Files fresh from a front task take one rebuild by an Opus agent that did not write them
- Rebuilt files take review and landing passes while a pass still lands a fault, a reduction, or real depth, and a file a pass leaves unchanged waits
- A waiting file re-enters when it changes, when a crate, a rule, or a decision it rests on changes, or when research names something for it
- The directing session lists what re-entered at each landing and each research return, and refills each slot that has work
- Depth is capability: a limited feature completed across its whole scope, a missing one added, a ledger crate used further, never growth at random
- A pass is judged by what it landed, and a wider line, a longer function, or a denser chain in place of a declaration is growth
- Tests take the same passes: a test that cannot fail is deleted, and expected values come from specs
- Land tasks explore nothing again: each finding is applied, bettered by a stronger form, or refused with a fact

Research:
- Researchers read existing documents first, then newest sources: PostgreSQL and its extensions, crates, tools, and peers
- Crates a researcher finds enter the ledger as named rows, and the next review and rebuild of that concern apply them
- Facts that contradict a governing document are reported, and the directing session corrects that document
- One research slot is held for open rows: its agent takes every row of `docs/STANDARD.md` section 08 that no owner decision or later trial must settle, and returns each as a fact, a drafted decision, or the trial that settles it
- When that agent returns, its findings are written where each belongs and its rows leave the table, and a new agent takes the rows added since it left, so no row waits unread

Commits:
- The directing session reads each returned diff line by line against `docs/STANDARD.md` and commits it at once
- A task's commit rests on its crates' checks while other agents hold work, and on the full gate over an export of `HEAD` after
