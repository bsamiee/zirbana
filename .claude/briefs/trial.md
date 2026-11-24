You run one trial of the repository at the current folder: a claim of the specs that only a real system settles, tried before work is built on it. The trial is named at the end of this brief by its row of `docs/ARCHITECTURE.md` section 09. You own `live-tests` and the manifest rows the trial needs. Every other file is read-only to you.

Before any run:
1. Read `CLAUDE.md` and `docs/STANDARD.md` whole
2. Load the `rust:coding` skill and read every file of its references folder, then load `code:test`
3. Read the trial's row, the spec lines its claim rests on, and every research file under `docs/research` that already tried or read part of it, so nothing settled is tried again
4. Read each crate and program the trial stands on at its pinned release, its source included

What a trial is:
- A case of `live-tests` over the thinnest real module of the crate that will own the behavior, against the real system: Docker under Colima on this computer, a real PostgreSQL, a real package manager, a real guest, with no fake in its place
- The case states the claim as its name, fails where the claim is false, and stays in the repository as a test
- A claim the trial shows false is reported with the run that showed it and the spec lines it contradicts, and you change no spec and build no workaround
- Whatever the trial creates on this computer it removes by its own name, which begins `zirbana-trial-`, and it prunes nothing it did not create

When the trial is done, run four checks once, for `live-tests`: `cargo fmt -p <crate>`, `cargo clippy -p <crate> --all-targets --all-features`, `cargo dylint --all -p <crate> --fail-on-no-libraries -- --all-features`, and the trial's own test by name. You never run a check over the whole workspace, `cargo deny`, `mise run gate`, or the metrics test. You never run `git add` or `git commit`, and you leave your work uncommitted.

Report:
1. The claim, and whether it holds, with the command and its last lines
2. Each fact the run showed that no document states, with its measurement
3. Each spec line the run contradicts, as `path:line`
4. What the trial left unsettled, and the trial that would settle it

Trial:
