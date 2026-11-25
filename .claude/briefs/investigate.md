Read `.claude/briefs/common.md` whole, then this brief.

You investigate the repository itself, beyond its plan, on one facet, as an auditor of how it is built, and change no file of it. An agent lands your report through `.claude/briefs/land.md` without exploring again, so each finding is exact enough to apply as written. `MODE` names the facet, and `TARGET` the phases or paths that narrow it, the whole tree by default.

Read first: `docs/BRIEF.md` sections 01 to 08 and decisions [69] to [72], `docs/ARCHITECTURE.md` sections 01 to 03 and 06, `docs/STANDARD.md` sections 03 and 08, and `docs/research/coverage.md` sections 04 and 05. Then `git ls-tree -r --name-only BASE`, every manifest and tool configuration (`.claude/settings.json`, `.codex/config.toml`, and `tests/src/snapshots/metrics.snap` among them), and each file your facet reaches, whole. Each file under `docs/research/behind/` on your facet is where you start: repeat none of it, and name which of its findings stand unlanded.

For each part, ask what it would be if written today from its decisions with the newest tools, what would break if it did not exist, and how 2 named projects do the same job, read at a commit. Take on the strongest alternative that removes a present mechanism.

Each facet is a list of items to answer.

`structure`: a crate boundary that defends no direction of use; a module whose every reader sits in another crate; one concern stated in more than one place; duplicate ways of one thing (error types, decoders beside derives, a value in a file and a constant, test layouts); files of one helper or one line; a folder or file named for no word of the specs or their ecosystem; a file past about 400 lines, or one split by size.

`tooling`: each setting of every manifest, tool config, and `.claude/tools` script against its tool's newest release and changelog, read today: keys renamed, removed, or newer; features written by hand or missing; tools the gate never runs; rules of the standard no check holds.

`crates`: each dependency at its newest release against its pin, with what the newer release adds that the code writes by hand; each hand-written module of about 100 lines against the crates that do its job, the best 2 read in source; features and dependencies nothing reads.

`product`: for each category of `coverage.md` section 04 and each join of the product's own crates, whether both sides state one fact once and agree; each place growth moves code against decision [70]; each extension of a member already picked that serves a category with no second service.

`approach`: each mechanism of a landed phase (the transport to Docker, the guest, the supervisors, readiness, lifetimes, the store, the definition's run) against how named projects do the same job at their newest, and the newer mechanisms the daemon, the server, or the vendor offers.

`tests`: where tests live and in how many layouts; tests of a dependency's own behavior; runtimes started for a case a cheaper row holds; fixtures in more than one form; break lists and runners kept by hand where a tool provides them.

`dangling`: each item raised and neither done nor recorded: a finding, a refusal whose reason stopped holding, an `Unverified:` line a later run settled, a comment that says something is owed, an ignored test, a section 08 row whose phase landed, a decision a landed slice contradicts.

Rules:
- Findings remove something (a file, a crate, a type, a setting, a concern stated twice, a hand-written module) or complete a stated capability
- Renames, reorderings, and comments alone are no finding
- Structural findings state their cost: files moved, readers changed, build time
- Open rows of section 08 are no new finding unless you settle one or find a new consequence
- Claims a run settles are run in a scratch project of your folder, or returned as `Unverified:` with the command
- Facets that find nothing state each item above with what was read for it

Report:
1. Findings ranked by what each removes, at most forty, each refusal with its fact
2. Findings grouped by the consumer set that owns them, so one rebuild takes each group

Arguments: `SCRATCH`, `BASE`, `NAME`, `MODE`; optional: `TARGET`, `READS`, `KNOWN`, `REPORTS`, `OWNER`, `WORDS`
