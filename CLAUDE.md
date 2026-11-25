# [ZIRBANA]

Zirbana is a software development kit for the whole backend and infrastructure of a company built from nothing, with a Rust engine: one definition grows from one machine to a cluster, to more regions, and from self-hosted to hosted with no code moved. `docs/BRIEF.md` governs every other file, and `docs/STANDARD.md` governs every line of Rust and the order of work.

## [01]-[RESUME]

Sections 01 and 03 are the directing session's, and an agent sent here by a brief follows section 02 alone. The directing session, at its start and after each compaction, before any edit, with context kept under 300,000 tokens:
1. Read `docs/STANDARD.md`, `docs/BRIEF.md`, `docs/SHAPE.md`, `docs/ARCHITECTURE.md`, and `.claude/briefs/common.md` whole, and of `docs/DESIGN.md` the head of section 16 and each decision an open cell names, found with `rg -n '^\| +\[NNN\] ' docs/DESIGN.md`
2. Read `docs/research/coverage.md` and `docs/research/shape-whole.md` whole, since they hold what the product is for a real company, then under `docs/research` only files an open phase names below, agents read the others
3. Load `rust:coding` with each reference an open phase touches, then `code:refactor` and `code:test`, and `writing:prose` before a document edit
4. Read every file of the project's memory folder that `MEMORY.md` lists, `git status --short`, `git log --oneline -15`, running agents through `ListAgents`, and unread reports in the scratchpad
5. Find open cells in section 06 of `docs/STANDARD.md`, continue each, and fill each standing slot of section 03 by its refill rule and the free slots with what waits longest
6. Run the gate through `.claude/tools/verify.sh`, which gates an export of `HEAD`, while agents hold uncommitted work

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
- A vendor's free or personal plan counts as its full plan, and who can read a credential is never raised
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

Twenty standing slots hold one facet each, and five more stay free for whatever waits longest. Each task is one brief of `.claude/briefs`, each brief rests on `.claude/briefs/common.md`, and each is one role of `[WORK_THROUGHPUT]` in the owner's global instructions:

| [INDEX] | [RUNNER] | [BRIEF]                     | [ROLE]             | [FACET]                                                                       | [REFILLED_BY]                                            |
| :-----: | :------- | :-------------------------- | :----------------- | :---------------------------------------------------------------------------- | :------------------------------------------------------- |
|  [01]   | Opus     | `front.md`                  | Landing            | First open slice, built test-first                                            | Next slice whose inputs are committed                    |
|  [02]   | Opus     | `front.md`                  | Landing            | A slice that reads none of slot [01]'s types                                  | Same                                                     |
|  [03]   | Opus     | `ahead.md`                  | Landing            | Tests of the slice after a running front, from specs alone                    | Decisions written for a coming slice                     |
|  [04]   | Opus     | `rebuild.md`                | Reviewer/Rebuilder | Consumer set a front just landed, by an agent that did not write it           | Each front commit                                        |
|  [05]   | Opus     | `rebuild.md`, `deepen`      | Reviewer/Rebuilder | A consumer set that re-entered, or named weaknesses of landed code            | Each re-entry list, each open row that names landed code |
|  [06]   | Opus     | `land.md`                   | Reviewer/Rebuilder | Review, investigation, and second-round reports on code                       | Each such report                                         |
|  [07]   | Opus     | `land.md`                   | Reviewer/Rebuilder | Audits of tests and surviving mutants                                         | Each such report                                         |
|  [08]   | Opus     | `specs.md`                  | Landing            | Decided text into the specs, each row checked against the run it cites        | Each return that holds drafted rows                      |
|  [09]   | Opus     | `research.md`, `open-rows`  | Researcher         | Rows of `docs/STANDARD.md` section 08 no owner decision or trial must settle  | Its own return, with the rows added since                |
|  [10]   | Opus     | `research.md`               | Researcher         | Inventory of the phase two ahead, then each topic that inventory ranks        | Each plan or facts return                                |
|  [11]   | Opus     | `design.md`                 | Researcher         | One topic of the whole product as one form                                    | Next topic `docs/research/coverage.md` ranks             |
|  [12]   | `agy`    | `review.md`                 | Auditor            | Code of the last rebuilt consumer set                                         | Each rebuild or land commit                              |
|  [13]   | `agy`    | `tests.md`                  | Auditor            | Tests of the last rebuilt consumer set, then each phase's from [00] onward    | Same, then the next phase in order                       |
|  [14]   | `agy`    | `investigate.md`            | Researcher         | `structure`: crates, folders, names, files of one helper, where tests sit     | Each phase landing                                       |
|  [15]   | `agy`    | `investigate.md`            | Researcher         | `tooling`: every config, the gate, and these tools against newest releases    | Each phase landing, each release of a tool the gate runs |
|  [16]   | `agy`    | `investigate.md`            | Researcher         | `crates`: dependencies at newest, hand-written code a crate owns              | Each phase landing                                       |
|  [17]   | `agy`    | `investigate.md`            | Researcher         | `product`: joins between the product's own crates, categories, dangling items | Each design return and phase landing                     |
|  [18]   | `agy`    | `investigate.md`            | Researcher         | `approach`: one landed phase's mechanisms against named peers                 | Next landed phase in order, from [00]                    |
|  [19]   | `codex`  | `mutation.md`               | Auditor            | Tests of one crate the last landing changed                                   | Each landing                                             |
|  [20]   | `codex`  | `second-round.md`, `landed` | Auditor            | Diff of the last rebuild or deepen                                            | Each rebuild commit                                      |

Free slots take a trial (`trial.md`) before the slice that rests on it, a third front, a second crate under `mutation.md`, a `codex` second round of a draft that shapes the product, and `prose.md` (Doc-cleaner) where a phase ended or durable documents changed.

Dispatch:
- A dispatch is a brief, unchanged, then one `Arguments:` block of the slots `.claude/briefs/common.md` defines, and whatever two dispatches add by hand enters a brief or that file in the commit that notices it
- Opus agents are told to read their brief and follow it, with the block appended; `agy` and `codex` runs start through `.claude/tools/agy.sh <name> <brief> <arguments-file>` and `.claude/tools/sol.sh <name> <brief> <arguments-file> [copy]`, which send the same text
- Agents edit what their task needs in this checkout, never in a worktree or a private copy, and run their checks once through `.claude/tools/check.sh`, on an export of `HEAD` with their paths laid over it
- No file is any agent's and no work waits on another agent's scope: the owner's global `AGENTS` lines are the whole rule, and no dispatch, brief, or report adds to it
- A private copy is made only by a run that changes code to see a test fail, and reading agents read files as their `BASE` holds them
- A rebuild takes a whole consumer set: a crate or a concern with every reader and its tests, so a faulty public shape changes with its consumers
- A report lands through `land.md` by an agent of another runner, finding by finding, each held against what changed in its file since the report's `BASE`
- A design or research result that shapes the product takes a second round by a fresh agent (`second-round.md`), given the draft and the goal and none of its writer's reasons, before `specs.md` writes it as a decision
- A question goes out as the question, its goal, and its sources, under `research.md` in `facts`, with no drafted answer, option, lean, or expected finding of the sender, and `second-round.md` judges one finished draft and answers no question
- Agents sent one brief, one question file, or one premise are one voice: agreement between them stands only where each cites a source or a run of its own
- A new or changed brief is tried once on a target whose answer is known before a standing slot rests on it
- No turn of the directing session ends with a slot empty: before it stops, it lists the twenty slots with what each runs and fills the rest, so one long agent never leaves the others idle
- A slot whose returns are thin gets a stronger brief or a better target, found by one or two agents sent to map what the repository still owes, before it is ever left to rest
- A decision is sent to work the moment `specs.md` writes it: the next dispatch that touches its subject names its number in `READS`, and no agent reopens a decision without a new fact
- Each dispatch that lets an agent call a model states a dollar cap, and `df -h` is read whenever many agents build
- The directing session's tools are `.claude/tools`, each reading its scratch folder from `ZIRBANA_SCRATCH`: `verify.sh <path>...` runs the gate on an export of `HEAD` with the named paths laid over it, `land.sh <verify-out> <message-file>` commits exactly the tree that gate checked, whatever was written in the checkout meanwhile, and `align.py` aligns a document's tables
- The directing session alone runs workspace-wide checks, bans, and the gate, once per commit, and sends each finding to its file's agent
- Agents never `git add` or `git commit`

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
- The five facets of `investigate.md` run over landed phases as research runs ahead of coming ones, and their reports land as audits do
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
