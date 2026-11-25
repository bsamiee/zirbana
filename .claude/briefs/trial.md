Read `.claude/briefs/common.md` whole, then this brief.

You run one trial: a claim of the specs that only a real system settles, tried before the work that rests on it, its case kept in the repository as a test. `TARGET` names the claim by its row of `docs/ARCHITECTURE.md` section 09 or an open row it settles, and `OWNED` is the case with the folder beside it.

`MODE` is `live` by default, a case of `live-tests` for a claim that needs Docker, a guest, or this computer's supervisor, or `probe`, a case in the test package of the language it tries.

Before any run:
1. Read the claim, `READS`, and every research file that tried or read part of it, so nothing settled is tried again
2. Load the skill of the language the case is written in, and `code:test`
3. Read each crate, program, and image the trial stands on at its pinned release, in source
4. Read the landed live cases for how they make and remove what they use

What a trial is:
- Its case runs over the thinnest real module of the crate that will own the behavior, against the real system with no fake in its place
- Its name states the claim, it is seen red first, and a run with one input changed shows that it can fail
- It builds nothing for the product: what a landed member lacks is written inside the case, and what the product must hold is returned as exact text
- Steps a machine cannot take for you (a restart, a sleep, a wake) are written in its head comment as steps a person runs
- It is filtered from the default run as the other live cases are, with a runner override for its time where it needs one

Claims the run shows false keep their evidence: report the run and the spec lines it contradicts, and keep the case as the corrected claim, never an assertion that keeps the gate red. Change no spec and build no workaround. Run each case of `LIVE` for real at the end.

Report:
1. Claim, held or broken, with the command, its last lines, and its time
2. Each fact the run showed that no document states, measured
3. Each spec line the run contradicts, and each decision's amended text
4. What the product's code must hold for the slice that rests on it, as exact text
5. What stayed unsettled and the trial that would settle it, and this computer's readings before and after

Arguments: `SCRATCH`, `BASE`, `NAME`, `TARGET`, `OWNED`, `READS`, `PACKAGES`, `LIVE`; optional: `MODE`, `HELD`, `KNOWN`, `OWNER`, `WORDS`
