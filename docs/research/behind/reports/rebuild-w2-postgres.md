BASE: `f891e92`. HEAD moved during the pass (it was `a3b7df3` at my last check). Nothing in my files changed under me, and `own.patch` applies to a fresh export of HEAD.

All 21 live cases of `postgres_store_keeps_its_work` pass, and the 195 worker tests pass. Each of the eight earlier breaks and each of the 13 new ones is caught. `check.sh` passed everything (fmt, clippy, dylint, doc, nextest, stable check, deny, both shears, xtask). That run came just before a last test-only edit; that edit was re-linted with clippy and dylint and the live case re-run, all clean. On a fresh HEAD with `own.patch` applied, `cargo metadata --locked` and `cargo fmt --check` exit 0.

**What changed and why**
- **One lease ledger for both stores** (`Leases` in `decisions.rs`): timeout cancels, renewal schedule, lapse, fencing by delivery token, and shutdown order. It replaces the poll and shutdown logic each store wrote apart, plus `Held` and `Stopping`. `memory.rs` got smaller; `postgres.rs` lost its copy of that logic and gained the sender below.
- **Memory store fences by token and refuses a lapsed holder** (decisions [563], [641]). `complete` now takes `(id, delivery, outcome, now)`.
- **Poll states whether it may lease** (`poll(now, lease: bool)`, decision [639]). A worker whose handlers are all busy can poll to renew and hear cancels without taking work.
- **Gathered sends**: new `Sender` type. Sends made while another's statement runs join the next single statement. If the server refuses that statement, each message is resent alone, so a refused send fails only its own sender (decision [572]). `send` moved off `Postgres` onto it. This adds a `tokio` (`sync`) row to the worker's manifest and one `"tokio"` line to the worker's entry in `Cargo.lock`.
- **`diverged`**: new `Outcome::Diverged` and `Cause::Diverged`. The core sends such a run to its dead place with `dead: diverged`. New golden message `tests/messages/diverged.json`.
- **Schema (`postgres.sql`)**:
  - `zirbana.sleep(id, delivery, duration)` takes no name and is matched by kind under the name `sleep` (decision [640]).
  - `zirbana.wait` refuses a missing timeout as `22004`.
  - `send` and `emit` are `security definer set search_path = pg_catalog, pg_temp`, as you asked. A role granted only schema usage sends and emits, and gets `42501` reading `zirbana.job`.

**KNOWN items**
- **Stream poll in Rust: returned, not built.** No decision says what retry or failure of a stream entry does to the group's kept position, and the worker's opening message carries no group name or `from`.
- **Gathered sends**: closed. 50 sends at once went into 2 transactions.
- **Renamed step**: closed (`dead diverged`).
- **One lease per poll**: closed as the `lease` flag. I did not batch leases: a poll answers one result, so extra leases would sit in the core with no handler, against decision [305]'s own reason.
- **Memory fence**: closed.
- **Real-clock renewals**: closed by a 40 s live case with a rival worker polling.
- **W2 at 50,000 rows**: closed.
- **Detach while a group reads**: closed. The detach waits on the open read, another session's read goes on beside it, and nothing unread is dropped.

**W3 plan findings and the mutation report**
- F1 (renewal only inside poll): partly closed by the `lease` flag. The renewing task per worker is decision [639]'s, in W3's R1.
- F2 (no steps or events in the memory store) is W3's R2 (decision [641]).
- F9 (TLS): the caller passes its own `PgPool` today, so TLS is the pool owner's choice; R1's pool per URL brings it.
- F3: applied. F4: applied, but the plan's claim is wrong. A null timeout was already refused as `23502` by `deadline not null`; only a replay with no timeout passed.
- Mutation report: F2 to F7 applied as tests; F1 and F8 rebuilt for token fencing; F9 refused, since decision [442] already accepts that input.

**Public shapes changed** (readers: `crates/worker/tests`, the live case, and the W3 bindings):
- `Memory::poll` and `Postgres::poll` take `lease: bool`.
- `Memory::complete` takes a delivery token in place of an attempt.
- `Postgres::send` is replaced by `Sender::send(name, message)`.
- `PostgresError::Unanswered` is new: a gathered send's carrier was dropped before the server answered.

**Decision text for the specs writer**
- Amend [565]: "…a replay meeting a step name other than its next recorded one fails the run as `diverged`, which its binding answers as the outcome `diverged` and the core sends to its dead place with header `dead: diverged`."
- Amend [572]: "…the core's `Sender` gathers one process's concurrent sends into one statement, and resends one message at a time a statement the server refuses."

**Spec lines that now disagree**
- `docs/ARCHITECTURE.md:338` (Complete message) and `docs/SHAPE.md:540` lack `diverged`.
- `docs/research/phase-w3-plan.md:28` (F4) is wrong, as above.

**Machine**: Colima, `~/.lima`, `~/.docker` config, and launchd jobs are as found. No container is left and no prune was run. The live case pulled the member's pinned image `ghcr.io/bsamiee/zirbana-postgres:19` (`5dc9978190a9`); nothing was removed.

**Next to rebuild**: the per-worker driver task and pool per URL (R1, decision [639]), steps and events in the memory store (R2, [641]), and the stream poll once its outcome semantics are decided, all in `crates/worker`.

Unverified: a TLS connection to a hosted PostgreSQL, settled by R1's live case with `sslmode=require`.

Files are in `/private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/rebuild-w2-postgres`:
- `own.patch`
- `breaks.tsv`
