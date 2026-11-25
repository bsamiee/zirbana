BASE: `1c9bf2a`, which holds the rebuild `f63f0d1`. `own.patch` also applies cleanly on the newer HEAD `1cbcd32`, which touches none of its files.

Slice R1 is done and its checks pass. One test cannot catch one break, and I pushed back on three things, all listed below.

**What a consumer gets** (decision [639] unless noted)
- `Worker::open` (sync) runs one task per worker, on the tokio runtime current at the open or else on one multi-thread runtime the core builds for the process. The `task::` tests on a paused clock show:
  - A poll with `lease: false` takes no work and hears a timeout cancel at its exact instant (130 s); a cancelled lease's work comes back at its end (150 s).
  - A cancel that fell due while no poll was open reaches the next poll, once.
  - An idle memory poll takes a send at 2.5 s and delayed work at 10 s, not on a 1-second tick.
  - Shutdown reaches the open poll at the end of its grace; later polls answer Shutdown and a send is refused as `Ended` (decision [321]).
  - A completion inside the grace ends the open poll at once.
  - A dropped poll leases nothing.
  - A worker opened outside any runtime runs on the core's own.
- Live cases on the member image:
  - The 40 s renewal case: a worker whose binding never polls keeps its lease through two failed renewal windows (`zirbana.renew` dropped at 5–20 s and 28–33 s), while two rivals read once a second (decision [305]) and never get the job. The next poll hears `42883` (the renew function was missing).
  - Six workers on one URL hold at most four sessions (decision [306]), each over TLS with `sslmode=require`.
- All 23 cases of the live worker file pass.

**What was missing at BASE and is now in:** the per-worker task, the core's own runtime, one pool per URL, TLS, and waking at each due instant. Renewals happened only inside polls.

**Added**
- `Worker` with `open`, `poll`, `complete`, `send` and `shutdown`; R3 to R7 read it.
- `WorkerError` variants `Runtime`, `Postgres`, `Unbuilt`, `Shared` and `Ended`. Internal `due`, `left`, `renewed` and `pool`.
- Manifest and lock rows: tokio becomes required with `macros`, `rt`, `rt-multi-thread`, `sync`, `time` (and `test-util` in tests); jiff gains `std`; sqlx gains `tls-rustls-aws-lc-rs`; the lock gains `webpki-roots`; `deny.toml` allows `CDLA-Permissive-2.0`.

**Fault fixed:** the rebuild's `Leases::renewing` counted a renewal before the server answered it. One transient failure then lost the lease, because the next scheduled renewal lands on the lease's end. Renewals now count only once confirmed, and the task retries one second after any store failure.

**Choices and pushbacks**
- **The module is `task.rs`, not `driver.rs`.** `ARCHITECTURE.md:327` says "driver" names an engine crate alone; the plan at `phase-w3-plan.md:85` and `:101` needs correcting.
- **No `Notify`.** The task owns its memory queue, so a memory send is a message on the task's channel and wakes it at once.
  - Proposed text for decision [639]: "an idle `memory()` worker wakes on its send, an ask on its task's channel, and at the instant its next work grows visible; a store failure rests one second and a failed renewal is retried then."
- **`Worker::send` works only for a memory worker.** A worker on the PostgreSQL store refuses it as `Shared`, because PostgreSQL sends go through `Sender`.
- **Root certificates:** I kept `webpki-roots` because it carries its own roots and so works in any container image. That needed `CDLA-Permissive-2.0` added to `deny.toml`.
- **TLS needs a C compiler but no CMake.** That was the plan's open question: aws-lc-sys built with `--locked` on stable 1.100.0 in `rust:1.100.0-slim-trixie`, which has gcc and no CMake. A consumer's toolchain still needs a C compiler.

**Breaks:** 17 in `breaks.tsv`. All are red after but one: losing work handed back by a reply dropped mid-send. A single-thread test never interleaves that race, so no test catches it.

**Caveats**
- A pool belongs to the runtime current at its first open. A process that drops that runtime and opens again on another keeps the stale pool.
- A held failure is answered even after the store recovers.

**What R2 reads:** `Worker`'s asks (the R2 calls `step`, `sleep`, `wait`, `emit` and `key` become new asks), `Store`, `Memory::due` and `Leases::due`, and `postgres::pool`. R4 to R7 read `Worker`.

**New `[FRONT]` cell for [W3]:** "Open: slice R1 landed, the core's task per worker with renewal, timeout, shutdown, a poll that leases, the core's own runtime, and one pool per URL over TLS; owed: R2 to R8"

**Spec lines to correct:** `ARCHITECTURE.md:327` against the plan, `phase-w3-plan.md:143` (Notify), `:221` (the aws-lc-sys item is now verified). Ledger: row [9] adds jiff `std` for the worker, row [18] the worker's tokio features.

**Checks**, on an export of `1c9bf2a` with the patch: `cargo metadata --locked` exit 0; `cargo deny check -D warnings` exit 0; `cargo test --no-run --workspace --locked` exit 0. `check.sh` ran on `1cbcd32` and every step exited 0: fmt, clippy, dylint, doc, nextest (230 passed), the stable check, deny, both shears, and xtask.

**This computer:** Colima, `~/.lima`, `~/.docker` and launchd are as I found them. No trial container is left, nothing was pulled or removed, and no prune was run.

Files are in `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/front-w3-r1/`:
- `own.patch`
- `breaks.tsv`
