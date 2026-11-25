Read `.claude/briefs/common.md` whole, then this brief.

You research for the repository and change no code. `TARGET` names the question, phase, or rows, `FILES` your one file under `docs/research/`, and `MODE` the kind of task:
- `facts`: the newest facts for one question, ending with one recommendation, every caveat beside it, and the alternatives with what each loses
- `plan`: the inventory of a phase 2 ahead, in the form of the last plan file under `docs/research/`
- `open-rows`: each row of `docs/STANDARD.md` section 08 that `TARGET` names, returned as a fact, a drafted decision, or the trial that settles it

Before any search:
1. Read `docs/BRIEF.md` sections 01 to 08 with decisions [69] to [72], `docs/research/coverage.md` sections 01 and 05, and `READS`, whole
2. Read each research file that covers the question, whole: confirm, correct, or extend it, and repeat none of it
3. Load `search:code` and `search:web`, and `writing:prose` before you write

How facts are found:
- Newest only: each product, crate, tool, and standard at its newest release on the day, a prerelease included, with its version and date
- Source before pages: a crate in its source at that release, a project at a tag, a server in its release notes, each fact citing its line or run
- Absence needs a search of the registry, the code host, and the project's own documents, each named
- Everything a product provides for the question is listed, not the part in use, with what it replaces in hand-written code or a second tool
- Claims a run on this computer settles are run

Each `plan` holds contradictions and stale lines with their right text, slices in build order with what each reads, adds, tests, and tries, gaps marked `fact`, `default`, or `owner`, and the trials this computer can run, run. It tries each crate the phase first uses against `deny.toml` in a scratch crate of your folder that depends on it. Send up to 3 fresh Opus agents, each on one topic the inventory ranks, writing only into your folder.

Your file takes its neighbors' form: an opening paragraph of what it holds, when, and from where, then numbered sections of tables and short lists, then what stayed unverified. In `plan` and `open-rows` it ends with drafted decisions, `[new-1]` onward, in the form of `docs/DESIGN.md` section 16, each naming the decision it replaces or amends.

In every mode but `facts`, your file is a draft. Before you report, send a fresh Opus agent through the Agent tool to follow `.claude/briefs/second-round.md` with `MODE` `draft`, your file as `TARGET`, and none of your reasons. Land each fault in your file or refuse it with a fact. With no Agent tool, say so in your first line: your file goes to the directing session's second round.

Report:
1. Each finding that changes a decision or a line of code, most important first, with its source
2. Each line of a governing document the facts contradict, as `path:line` with the fact
3. Each crate, extension, or tool the repository should name: its concern, version, member, and what it replaces
4. Each drafted decision by number and subject, and what the second round changed

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`, `FILES`, `READS`, `MODE`; optional: `KNOWN`, `LIVE`, `OWNER`, `WORDS`
