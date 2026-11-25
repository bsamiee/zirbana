BASE: HEAD `1552391`. I started at `7aa1260` and rebased through `53ba55c` (S8 and S2) and `87590ca`.

`zirbana up` and `zirbana exec` now work on this computer's Docker, and the live case `up_serves_an_app` passes in 85 s. Two parts of S11 are not built: the log export of [594] (with the Collector's endpoint of [580]), and the mover beside `up`. The landing has to take `apply.rs`, `plan.rs`, `main.rs` and `.config/nextest.toml` from own.patch, because I left the checkout's copies as the daemons rebuild has them.

**1. What a consumer can run, and what is refused**
- **`up`** ([288], [361], [362], [474], [566]): starts one part per category and member under `zirbana.session=<backend>.local`, makes every share, prints each part's ports and each app's file, and holds until `INT` or `TERM`. The live case checks all of this:
  - one part each for `postgres`, PgBouncer, `seaweedfs`, `valkey-cache` and `valkey-key-value`;
  - an `exec` beside `up` starts no second part;
  - the role's `rolconnlimit` is 10, from its process's 2 replicas;
  - after `INT` the parts end 8 to 30 s later, each still-held volume is kept, and the session process ends idle.
- **`exec <app> -- <cmd>`** ([331], [335], [473], [580], [594]): the live case logs in from the Mac with the app's values alone: PostgreSQL directly and through PgBouncer, both Valkey users within their prefix, and a signed S3 put and get. `crates/cli/tests/exec.rs` (7 cases) checks:
  - the exit status is the command's, and 143 when `TERM` ends it;
  - plain settings, the caller's secret and the OpenTelemetry variables are set;
  - each output stream is a raw terminal of its own, with `\n` unchanged;
  - the command runs in the engine's process group.
- **Refused:**
  - a secret the caller's environment lacks: named, exit `Config`, and nothing runs;
  - an app the definition lacks: names the apps it holds, exit `Usage`;
  - a queue or stream request: `Unshared`, exit `Unavailable`, refused before anything changes.
- `tests/src/variables.rs` (14 cases) checks every output value and the OpenTelemetry variables for each base.

**2. Capabilities, before → after**
- Absent → whole: `up`, `exec`, host values, settings and secrets, raw terminals, signals and exit status, the session hold, replicas.
- Absent → partial: [580] lacks `OTEL_EXPORTER_OTLP_ENDPOINT`, and [594] lacks the log export. Both wait on the Collector, which is in no catalog and is open row [198]'s phase.
- Still absent:
  - the Collector and stores of [593];
  - the mover of [562] (slice [14]): there is no worker program, the engine may not link the worker crate, and nothing exists to move before S9;
  - Mailpit and the identity member of [596], since `mail()` is not in the document yet.

**3. Added, and who reads it**
- `planner::variables::{outputs, telemetry}`, read by `exec` and the tests.
- `planner::docker::{project, name}` made public, read by `up`.
- `session::held`, lifted out of `attach` and read by `attach`, `up` and `exec`.
- `apply::guested` lifted out of `apply`, read by `apply` and `up`.
- `plan::steps` takes `parts`; `Written.files` lists the app files `kept` returns.
- `EngineError::{Store, Part, Share, Unshared, Stranger, Unset, Unkept}` and `Operation::{Signal, Terminal, Run}`.
- Manifest rows: `rustix` with `pty` and `termios`, `tokio` with `signal`, `rand` with `sys_rng`, and `zirbana-store` in `crates/cli/Cargo.toml`; the live case added to the `sweep` group in `.config/nextest.toml`.

**4. Choices the decisions left open**
- `up` and `exec` plan the declared containers beside the parts. Otherwise the planner removes, as no row's, any project container a session does not hold.
- Output is copied to the terminal as it arrives, not a line at a time, so a prompt with no newline still shows.
- Under `exec`, `service.instance.id` is `<app>.<engine pid>`; `service.version` and `zirbana.process` are left out.
- Replicas: the sum of the app's processes, counting 1 for a process with none stated and 1 for an app with no process.
- The live case avoids building a guest on the Mac by giving the engine a stand-in `limactl` that lists the guest as running.

**5. What later slices read:** `up::started` (S12), `variables::outputs` (S9 adds queue and stream values), and `guested` and `steps`, which the daemons rebuild carries.

**6. New `[FRONT]` text to append:** "…; slice S11: `zirbana up` starting each part under `<backend>.local`, making its shares, and printing its ports and each app's file until `INT` or `TERM`, and `zirbana exec <app> -- <command>` running a command with its app's values, settings, secrets from its environment, and OpenTelemetry's variables on two raw pseudo-terminals in the engine's process group, its live case passed on 2026-11-25; owed: the Collector's endpoint and decision 594's export, the mover beside `up` after S9, and decision 596's members"

**Breaks:** 13 rows are in `breaks.tsv`. Every unit and binary break was red after the code landed. The "shares never carried" live break was red but was not rerun after the replicas edit, and "replicas ignored" was red. I wrote code before running the tests, so red-first comes from these breaks, not from seeing each test fail.

**Decisions to amend**
- [473] add: "a command a signal ends exits 128 and the signal's number; a secret its environment lacks is refused by its variable before any part starts".
- [336] add: "`up` and `exec` plan `local`'s declared containers beside the parts".

**Spec lines the code contradicts**
- `docs/DESIGN.md:1334` [109] and [623] name the PostgreSQL instance `main`, while [270] and `catalog::instance` name it `postgres`.

**Checks** (fresh export plus patch, all exit 0): `cargo metadata --locked`, fmt, workspace clippy, dylint, doc, nextest (2409 passed; the metrics snapshot left to the gate), deny, shear, `xtask check`. No TypeScript or Python changed.

**Caveats**
- The checkout does not build until own.patch lands: `commands.rs`, which I merged in, declares `up` and `exec`, but the checkout's `main.rs` has no arms for them yet.
- On this computer, the engine built `ghcr.io/bsamiee/zirbana-postgres:19` at `5dc99781` (not published), which moved the tag off `1696a35c`. Nothing was pulled or removed. Colima, `~/.lima`, `~/.docker` and launchd are as I found them, and no `front-06-s11` object is left.
- Open row [201] is unchanged, and trial [36] is held only under Colima, not the engine's own guest.

Unverified:
- `up` on Linux. Settle with the same live case on a Linux host.
- The window-size copy and `TERM` forwarding. Settle by running `exec` under `script -q /dev/null` and sending `SIGWINCH` and `TERM`.
- A grandchild still holding the terminal would delay `exec`'s exit. Settle with `exec web -- sh -c 'sleep 30 &'`.

Files are in `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/front-06-s11/`:
- own.patch
- breaks.tsv
- checks.out
