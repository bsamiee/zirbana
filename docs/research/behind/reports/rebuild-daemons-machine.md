BASE: `HEAD` at the start was 4e8873c, and the work was rebased twice. `own.patch` applies cleanly to the current HEAD, `a2fe3f0`, which holds S6 (`35d1fac`) and the `up`/`exec` slice. Every check passes on HEAD with the patch applied; only the gate's metrics snapshot was left alone.

**1. Per file: what changed**
- **`planner/supervisor.rs`**:
  - `Change` now carries `ready: Option<Box<Ready>>`, set on a load or reload only.
  - `planned` puts every removal first, then the wanted daemons ordered by `after`, in byte order otherwise (F1). Rounds take the daemons whose `after` names none still waiting, so a cycle cannot loop.
  - The system timer runs `tend --system`; the user timer is unchanged (K1/F3). `hex::encode(&digest[..6])` (F12).
- **`planner/folder.rs`** (new, F4): `Own` and `kept`. `OWN` and `own` stay in `supervisor.rs`, because decision 539 names `own` of that file.
- **`planner/machine.rs`**: `Held` gains `root` (read from `id -u` = 0), `baseline(&held)` drops its user parameter, and `Step::Docker` loses an unread field.
- **`drivers/supervisor.rs`**:
  - `answered(on, os, scope, name, ready)` now:
    - probes `127.0.0.1` then `[::1]` (F4 of the main-three review);
    - reaches a machine through a direct TCP channel over its SSH connection;
    - spaces tries by an interval rather than a sleep after each (F7);
    - runs `{ exec }` along the `PATH` of decision 232;
    - reports `Unready { name, within, source: Missed }` (F6).
  - `found(on, …)` now works on a machine. `changed` waits on the change's probe.
  - `same` compares SHA-256 on both hosts, and `placed` absorbs `copied` (F5 of the structure review).
- **`drivers/ssh.rs`**: a direct-channel helper. `written(…, root: bool)` writes a user's files as that user. Root-made parent folders had broken `systemctl --user reenable` on the stand-in.
- **`drivers/tend.rs`**: the sweep takes a scope; `current` and `copied` are gone.
- **`executor`** (F10): a `Drivers` trait plus `guested` and `carried`, which carry out guest, copy, timer, containers and daemons in order. `apply.rs` implements it, and `guested(document, host, needs)` keeps the signature `up` reads.
- **cli**:
  - `tend --system` (home defaults to `/` under it), and `Home` normalises `//`.
  - `SYSTEM`, `runtime` and `processors` move to `main.rs`, and `tend::run` replaces `tend::tend` (F6 of the structure review).
  - `changes` borrows the daemons (F13).
- **`types/keep.rs`**: `routed` also requires `http::uri::PathAndQuery` to read the path whole (F5). This adds a workspace row `http` and a `types` row.

**2. Counterfactual.** The order of changes moves into the executor, and readiness becomes part of the change itself. Where the result departs from it:
- `changed` is 134 lines and `answered` 80. The `single_reader` lint (`items/modules.rs:457-466`) forces one-reader helpers to be nested inside them, and the metrics count nested lines. So K4's 60 lines is returned with that fact, as open row 164 already records for other functions.
- `#[expect(clippy::large_enum_variant)]` sits on `Plan`, because a plan is built once per command.

**3. Capabilities** (before → after):
- A daemon's program and probe on a machine: absent → whole.
- The system sweep: absent → whole.
- `{ exec }` probes: absent → whole.
- `[::1]` probing: absent → whole.
- Ordering by `after`: absent → whole.
- A user-scope daemon on a machine: broken → whole.
- The order of an apply: untested → tested.

**4. Reports and KNOWN**
- **main-three review:** F1, F3, F4, F5, F6, F7, F12 and F13 applied. F8: a portless `{ http }` on a daemon is already refused (`resolver/rules.rs:22`), and `{ exec }` is applied. F14 applied lexically only: following symlinks would rename the timers that tests hash over `/var` paths.
- **Structure review:** F4, F5, F6 and F10 applied.
- **KNOWN:**
  - The system sweep was run live.
  - Bare programs and probes on a machine were run live.
  - The user-scope daemon and the converge as root were run live.
  - The `dnf` Git line ran in `quay.io/fedora/fedora:43`: exit 0, git 2.56.1.
  - K4 is returned with the lint fact above.

**5. Shapes changed and decisions amended**
- Changed shapes, each with every reader updated: `Change.ready`, `Held.root`, `baseline(&Held)`, `Step::Docker`, `answered`, `found(on, …)`, `JobError::Unready`, `Missed`, `ssh::written(…, root)`, the `tend` driver functions' `scope`, `folder::{Own, kept}`, `musl(name, args)`, and `executor::{Drivers, guested, carried}`.
- **[225]**, new text: "probed on its host's loopback at `127.0.0.1` then `[::1]`, on a machine through a channel of its connection; `{ exec }` runs under the daemon's scope along the `PATH` of [232], passing on exit 0; tries start each second; the wait is part of the change that loads it."
- **[251]**, append: "the system timer runs `tend --system`, sweeping `/var/lib/zirbana` and the system's supervisor folders."
- **[176]**, append: "and a request target `http` reads whole, with no fragment."
- **Section 08.4 row 02**: "removals come first, then each daemon after those its `after` names."
- **07.1**: "a login of id 0 joins no group."
- **Open rows**: 161's `changed` item stays open with the lint fact. 195: the machine half is closed; a system-scope daemon on this computer still has no sweep, which needs a decision on a system timer for `local`.

**6. Live runs**
- `here::*`: 29 passed.
- `baseline_converges::on_a_stand_in…`: passed in 162.7 s.
- Unverified, with the command that settles each:
  - `ssh_reaches_docker::a_file_lands…` and the owned-machine case: `cargo nextest run -P live -E 'test(/^ssh_reaches|^baseline_converges::on_an_owned/)'` with `ZIRBANA_TRIAL_*` set.
  - The changed call sites in `systemd_keeps_a_unit` and `tend_sweeps_this_computer`.

**Breaks:** every break caught before is caught after. 11 new breaks are each red, rows in `breaks.tsv`.

**This computer:**
- No image is left: `quay.io/fedora/fedora:43` was pulled and removed.
- The guest and its `/tmp` home are deleted.
- `~/.ssh/sockets` changed its mtime at 07:26, which I cannot attribute.
- The checkout's `main.rs` and `plan.rs` were behind HEAD before my merge (they lacked `up`/`exec`). `own.patch` on `a2fe3f0` is the authoritative form.

Files are in `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/rebuild-daemons-machine/`:
- `own.patch`
- `breaks.tsv`
- `run-standin-pass.txt`
- `dnf-trial.txt`
- `mac-before.txt`
- `mac-after.txt`
