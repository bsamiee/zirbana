# [CODE_WORKER]

Inventory of `crates/worker` at `HEAD` `02cb5cc`, read whole on 2026-11-29: every line of its 10 source and manifest files, its 5 test files, and its 15 message fixtures, against `ARCHITECTURE.md` section 05, `DESIGN.md` sections 10 and 11, `STANDARD.md`, and `docs/research/peers-work.md` section 02. Crate facts cite `~/.cargo/registry/src` or `~/.cargo/git/checkouts` at the version `Cargo.lock` pins: croner 5.0.1, sqlx at `af2b683a30`, jiff 1.0.3. Rows marked inferred rest on reading, not on a run. This file decides nothing.

## [01]-[FILES]

| [INDEX] | [PATH]                  | [LINES] | [SERVES]           | [VERDICT] |
| :-----: | :---------------------- | ------: | :----------------- | :-------- |
|  [01]   | `Cargo.toml`            |      42 | 11.2               | Keep      |
|  [02]   | `src/lib.rs`            |      20 | 11.2               | Rebuild   |
|  [03]   | `src/error.rs`          |      67 | 11.4               | Rebuild   |
|  [04]   | `src/messages.rs`       |     179 | 11.3               | Rebuild   |
|  [05]   | `src/decisions.rs`      |     280 | 11.4, 11.5, 11.6   | Rebuild   |
|  [06]   | `src/memory.rs`         |     123 | 11.8               | Rebuild   |
|  [07]   | `src/task.rs`           |     560 | 11.4, 11.6         | Rebuild   |
|  [08]   | `src/postgres.rs`       |     340 | 10.3 to 10.9, 11.4 | Rebuild   |
|  [09]   | `src/postgres.sql`      |     797 | 10.3 to 10.9, 11.7 | Rebuild   |
|  [10]   | `src/postgres.version`  |       1 | 10.3               | Keep      |
|  [11]   | `tests/main.rs`         |      50 | 21                 | Keep      |
|  [12]   | `tests/decisions.rs`    |     125 | 11.4 to 11.6       | Rebuild   |
|  [13]   | `tests/messages.rs`     |     208 | 11.3               | Rebuild   |
|  [14]   | `tests/messages/*.json` |      15 | 11.3               | Rebuild   |
|  [15]   | `tests/memory.rs`       |     190 | 11.4, 11.5, 11.8   | Rebuild   |
|  [16]   | `tests/task.rs`         |     178 | 11.2, 11.4         | Rebuild   |

Work each file does:

| [INDEX] | [PATH]                  | [DOES]                                                                                      |
| :-----: | :---------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | `Cargo.toml`            | Package, `postgres` feature, one test binary                                                |
|  [02]   | `src/lib.rs`            | Module lines and exports                                                                    |
|  [03]   | `src/error.rs`          | `WorkerError`, and `transient` over SQLSTATE text                                           |
|  [04]   | `src/messages.rs`       | Opening, poll, envelope, completion, send, and stop messages with serde                     |
|  [05]   | `src/decisions.rs`      | Retry, renewal schedule, lease state machine, shutdown order, cron slots                    |
|  [06]   | `src/memory.rs`         | `memory()` store: jobs, visibility, keys, dead work                                         |
|  [07]   | `src/task.rs`           | Worker task: store calls, poll hand-off, timers, runtime, memory queue                      |
|  [08]   | `src/postgres.rs`       | Pool per runtime and URL, lease, renew, end, schedule, gathered sends, install, mover steps |
|  [09]   | `src/postgres.sql`      | Work schema: 15 relations, 40 functions, 9 indexes                                          |
|  [10]   | `src/postgres.version`  | Schema version `4`, read by `include!` here and in `catalog`                                |
|  [11]   | `tests/main.rs`         | Test binary root, `decoded` with paths, `memory` opener                                     |
|  [12]   | `tests/decisions.rs`    | Retry cases, renewal schedule, cron slots by proptest, shutdown table                       |
|  [13]   | `tests/messages.rs`     | Decode defaults and refusals by path, encode of poll answers                                |
|  [14]   | `tests/messages/*.json` | One JSON value per message form                                                             |
|  [15]   | `tests/memory.rs`       | Memory store through a whole worker: order, keys, lapses, attempts, dead, shutdown          |
|  [16]   | `tests/task.rs`         | Open polls, dropped polls, shutdown, runtimes, unbuilt store                                |

Reason for each verdict:
- `Cargo.toml`: Sound; `publish = false` contradicts `ARCHITECTURE.md` 04.3 and 04.4, which publish `zirbana-worker`
- `src/lib.rs`: Re-exports `croner` and `jiff` types; exports decisions only tests read
- `src/error.rs`: 2 variants of one field, 3 variants of one relation, behavior decided by code text
- `src/messages.rs`: Names invert `DESIGN.md` 11.3; no stream source and no call message; cancel unfenced; link text unvalidated
- `src/decisions.rs`: Pure and correct where read, but a dead export, a speculative 400-year shift, tuples for one identity, colliding names
- `src/memory.rs`: Drops done jobs at once, fixes retention at 7 days, holds no operation, wait, or event
- `src/task.rs`: One store call at a time, call order and poll pacing are decisions living outside `decisions`
- `src/postgres.rs`: Text-decided `ZW001`, one statement per renewal, a cause the operation knows passed in, `install` diverging from the engine's
- `src/postgres.sql`: Strongest file; stream reading diverges from `DESIGN.md` 10.9, seven copies of one budget walk, a redundant column
- `src/postgres.version`: One fact in one place, as `DESIGN.md` 10.3 states
- `tests/main.rs`: Sound shared helpers
- `tests/decisions.rs`: Tests a function no code calls; shutdown cases restate a three-arm `match`
- `tests/messages.rs`: Sound refusal cases; encodes compared with hand-kept JSON files the owner moved to `insta`
- `tests/messages/*.json`: Hand-kept fixtures read by no binding; become `insta` snapshots or the cross-language fixture set bindings read
- `tests/memory.rs`: Strong cases, run on one store alone; `Box<dyn Error>` results; `Seen` and `read` copied from `task.rs`
- `tests/task.rs`: Same defects as row [15]

Counts: keep 3 (rows [01], [10], [11]), rebuild 13, delete 0.

## [02]-[FINDINGS]

### [02.1]-[LIB]

- `src/lib.rs:13` and `src/lib.rs:16` re-export `croner::{CronError, Direction}` and `jiff::Timestamp`, which `CLAUDE.md` refuses (no re-export; a crate naming a package's types references it directly)
- `src/lib.rs:14` exports `renewals`, `shutdown`, `next`, `slot`, `Ending`, and `Next` for `tests/decisions.rs` alone; `renewals` (`src/decisions.rs:246`) has no caller in `src`, so it and its test (`tests/decisions.rs:33-42`) are dead code proving itself
- `src/lib.rs:19` exports eight mover functions (`transfer`, `retire`, `reopen`, `sweep`, `lift`, `append`, `trim`, `install`) taking `&sqlx::PgPool`, whose only callers are `live-tests/tests/postgres_store_keeps_its_work.rs` and `live-tests/tests/queue_share_sends_once.rs`; the mover program `DESIGN.md` 10.8 names does not exist

### [02.2]-[ERROR]

- `src/error.rs:31-34`: `Store(sqlx::Error)` and `Refused(sqlx::Error)` hold one field, which `STANDARD.md` refuses ("Error variants of the same fields -> one variant"); `transient` decides which at `src/error.rs:55`
- `src/error.rs:45-50`: `Unanswered`, `Task`, and `Ended` each state "the task serving this call ended" (gathering task, worker task, memory task), one relation in 3 variants
- `src/error.rs:63`: `transient` decides by SQLSTATE class text (`"08" | "40" | "53" | "57" | "58"`), and `src/postgres.rs:337` compares `"ZW001"`, text deciding behavior twice:
  - At `af2b683a30`, sqlx types five kinds alone (`sqlx-core/src/error.rs:197-210`, `ErrorKind`) and hands the code as `&str` (`sqlx-postgres/src/error.rs:26`)
  - Form is one typed decode of the code at the boundary, holding `ZW001` to `ZW005` and the transient classes as variants, read by both sites
- `src/error.rs:15-20`: cron refusals (`Fields`, `Element`, `Cron`) reach callers only as serde text through `DisplayFromStr` (`src/messages.rs:92`), so the operational error carries parse variants no operation returns

### [02.3]-[MESSAGES]

- `src/messages.rs:118-140`: the request a binding sends is `Polling` and the answer is `Poll`, where `DESIGN.md` 11.3 rows [02] to [05] name the request Poll and the answers Work, Cancel, and Shutdown
- `src/messages.rs:162`: `Message` names the Send message (`DESIGN.md` 11.3 row [07]), a broad word holding one kind
- `src/messages.rs:171-175`: `Shutdown` is the Stop request (`DESIGN.md` 11.3 row [08]), while `Poll::Shutdown` is the answer of that name, so one word names 2 messages
- `src/messages.rs:24-25`: `Time` names a length above zero, and `types::Duration` (`crates/types/src/measure.rs:19`) holds the same grammar under the field's word:
  - Both copies of one rule (`src/messages.rs:41-51`, `crates/types/src/measure.rs:76-81`) differ in sign type alone
  - Inferred: no crate edge lets them share, so the name is what must agree
- `src/messages.rs:138`: `Cancel { id, reason }` carries no delivery, so a later cancel by id cannot name which handler it means (inferred):
  - Timed-out handler keeps running (timeout is cooperative, `ARCHITECTURE.md` 05)
  - Its lease lapses at `end` (`src/decisions.rs:171`)
  - Same worker may lease the job again under a new delivery
- `src/messages.rs:83`: `Postgres { url: String, name: String }` holds unchecked text that `Database::opened` parses later (`src/postgres.rs:106`):
  - `CLAUDE.md` asks invalid states refused at construction
  - `PgConnectOptions` implements `FromStr` and decodes through `DisplayFromStr` under the feature
- `src/messages.rs:89-96`: `Source` holds `Queue` and `Schedule` and no `Stream`, which `DESIGN.md` 11.3 Opening and `ARCHITECTURE.md` 05 row [06] state
- No message of `DESIGN.md` 11.3 rows [09] to [13] (`step`, `sleep`, `wait`, `emit`, `key`) exists, though `src/postgres.sql:394-486` holds each function
- Messages derive no `schemars` schema, so every language's message types would be written by hand:
  - Engine generates every builder from one description (`ARCHITECTURE.md` 04.1)
  - Temporal's core and Restate's shared core each fix their binding protocol in protobuf generated per language:
    - Inferred from `peers-work.md` 02.2 rows [01] and [02]

### [02.4]-[DECISIONS]

- `src/decisions.rs:258-269`: `slot` shifts an instant by whole 400-year cycles so croner, which searches years 1 to 5000 (`croner-5.0.1/src/lib.rs:194-200`), meets every jiff timestamp:
  - No clock this core reads leaves those years
  - Shift and its `expect` serve the proptest range (`tests/decisions.rs:58`) alone, speculative code
- `src/decisions.rs:53-55`: the field count duplicates croner's `CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed)` (`croner-5.0.1/src/parser.rs:210-224`), which refuses six and seven fields:
  - Count still refuses `@daily`, which croner's nickname expansion accepts (`parser.rs:392-415`)
  - Swap changes that one input and needs the owner's word on nicknames
- `src/decisions.rs:53`: the empty-element check is needed: croner skips an empty list element in silence (`croner-5.0.1/src/component.rs:348-352`)
- `src/decisions.rs:64`, `src/decisions.rs:143`, `src/task.rs:63`, `src/task.rs:102`, `src/postgres.rs:159`: a lease's identity travels as `(String, String)` and `(String, String, u64)` tuples, beside `End`, `Completion`, and `Lease` holding the same 2 fields by name; one lease identity type replaces each
- `src/decisions.rs:41`: `Next::Removed` names a completion, which the PostgreSQL store keeps as `done` for its queue's retention (`src/postgres.sql:336`); the word is the memory store's behavior (`src/memory.rs:92`)
- `src/decisions.rs:62-66`: `Step { Release, End }` is a shutdown step, where `DESIGN.md` 11.7 and `src/postgres.sql:394` give "step" to a durable step; `Ending { Wait, Cancel, End }` (`src/decisions.rs:26-30`), `Stopping::Ended`, `Called::Ended`, and `End` (`src/task.rs:52`) give the root "end" five meanings
- `src/decisions.rs:107-229`: `Leases` is a pure state machine taking `now` as a value, the right form:
  - Decisions beside it in `src/task.rs:229-372` (call order, rest after a store error, idle wait, poll hand-off) are not in it
  - `ARCHITECTURE.md` 05's "decisions are one core module with no I/O, clock, or runtime" holds for half the decisions
- `src/decisions.rs:233-244` (`next`) matches `DESIGN.md` 11.5 on every row read, doubling from one second and capped, with no jitter

### [02.5]-[MEMORY]

- `src/memory.rs:92-104`: a completed job is removed from `jobs`, so `memory()` keeps no done work, where `DESIGN.md` 11.5 row [01] keeps it for retention "in every store"
- `src/memory.rs:121`: retention is a constant of 7 days, where `DESIGN.md` 10.7 makes it a queue's field
- `src/memory.rs:14-34`: no operation, suspension, wait, or event, which `DESIGN.md` 11.8 says `memory()` holds as the work schema does
- `src/memory.rs:45-47`: a keyed send returns the holding id and drops its payload, as `zirbana.enqueue` does (`src/postgres.sql:251-253`); "merges" in `DESIGN.md` 10.5 is that drop under another word

### [02.6]-[TASK]

- `src/task.rs:187`, `src/task.rs:280`, `src/task.rs:530`: the task holds one store call at a time, in the order end, renewal, fire, lease:
  - `ending` sends one completion per call (`src/task.rs:283-289`)
  - Completions of a worker are one round trip each, in series
  - River batches completions every 50 ms (`peers-work.md` 02.2 row [10], `internal/jobcompleter/job_completer.go`)
  - `DESIGN.md` 11.4 prescribes one call at a time, which batching keeps
- `src/task.rs:291-295` with `src/postgres.rs:159-166`: every renewal of a pass is one call joining separate statements, so the call lasts as long as its slowest statement:
  - `zirbana.hold` takes the job row `FOR UPDATE` (`src/postgres.sql:294`)
  - Handler's own transaction calling `zirbana.step` holds that row until it commits (`src/postgres.sql:396`)
  - Core's renewal of that job waits on it, holding every other lease's renewal, completion, and lease of the worker behind it
  - Handler transaction past 15 seconds can lapse every other lease the worker holds (inferred)
- `src/task.rs:306`: `wanted` is the count of open polls that lease, so a binding keeping the one poll `DESIGN.md` 11.4 describes leases one job per round trip:
  - Whether a binding holds one poll per free slot is stated nowhere
  - Temporal decouples polls from free slots with a poll buffer (`crates/sdk-core/src/pollers/poll_buffer.rs`)
- `src/task.rs:69-74`: `Reader` names the polling pace, where `zirbana.reader` (`src/postgres.sql:152`) is a stream group's reader; `Queued` (`src/task.rs:46`) and `Called` (`src/task.rs:61`) are participles naming a channel's asks and a call's answers
- `src/task.rs:183`, `src/decisions.rs:102`, `src/postgres.rs:334`: `held` names queued poll answers, the lease map, and whether a lease call kept its lease
- `src/task.rs:491-503`: `Reading`'s `Drop` hands an answer a dropped poll never read back to the task, a cancel-safe form worth keeping
- `src/task.rs:517-518`: the clock is one wall reading plus tokio's monotonic offset, which `STANDARD.md` 03 states and which lets paused-time tests run, worth keeping

### [02.7]-[POSTGRES]

- `src/postgres.rs:154` binds `Cause::Attempts.to_string()` into `zirbana.lease(…, cause, …)` on every lease, and `src/postgres.sql:306` takes it as `cause text`; the operation knows its own cause, which `CLAUDE.md` names a defect, and `DESIGN.md` 10.6 states the parameter
- `src/postgres.rs:168-179` and `src/postgres.sql:345`: `zirbana.fail(id, delivery, retry, dead)` takes 2 nullable arguments of which exactly one is meant, an invalid state the signature admits:
  - `dead text` holds one of 3 causes with no SQL enum, beside `zirbana.state` (`src/postgres.sql:5`), which is one
- `src/postgres.rs:113-121`: version and `work_mem` are read once per pool and kept for the life of the process
- `src/postgres.rs:106`: four connections is a literal in the call, where `DESIGN.md` 11.4 states it as the pool's bound
- `src/postgres.rs:218-236` against `crates/drivers/src/share/postgres.rs:338-346`: 2 installers of one script:
  - Engine's installer revokes `EXECUTE` of `PUBLIC` and `install` does not
  - `install` grants no role, where `DESIGN.md` 10.3 gives it "the roles it admits"
  - Revoke inside `postgres.sql` makes both installers one text
- `crates/drivers/src/share/postgres.rs:284-287` writes a queue homed elsewhere by a raw `INSERT INTO zirbana.queue`, since `zirbana.home` (`src/postgres.sql:165-169`) writes homes alone:
  - Schema lacks the function for `DESIGN.md` 10.3 step 7
  - `install` cannot write such a row
- `src/postgres.rs:222-228`: a database at another version is refused and never upgraded, with no migration path:
  - `migrate` feature of sqlx holds a `Migrator` (`sqlx-core/src/lib.rs:85-86`, `sqlx-core/src/migrate/`)
  - Absurd keeps `sql/migrations/` (`peers-work.md` 02.2 row [08])
- `src/postgres.rs:238-249`: `transfer` makes four round trips over 2 pools and calls no `lift`, where `DESIGN.md` 10.8 lifts once per pass; no loop or timer drives it
- `src/postgres.rs:281-291`: `trim` runs `DETACH … CONCURRENTLY` text the server built (`src/postgres.sql:689-690`) outside a transaction, which that statement requires; sound
- `src/postgres.rs:293-332`: gathered sends by one task per pool, split by payload bytes within `work_mem`, one statement through `unnest`, retried alone after a refusal:
  - Matches `DESIGN.md` 10.5 and is the form renewals and completions lack

### [02.8]-[SCHEMA]

- `src/postgres.sql:652-674`: stream reads are `zirbana.entries` and `zirbana.advance`, where `DESIGN.md` 10.9 states `zirbana.hand`, a stream `zirbana.renew`, and `zirbana.park`; `zirbana.reader` (`src/postgres.sql:152-159`) holds no `attempt` and no `reach`, and no parked entry exists
- `src/postgres.sql:762-777`: `zirbana.sweep` deletes log rows past retention row by row inside each stream's newest partition, beside `zirbana.doomed`'s partition drop:
  - `DESIGN.md` 10.8 states the drop alone, so the code holds a second retention form the design never stated
- `src/postgres.sql:504-513`, `575-582`, `625-629`, `733-738`, `742-749`, `753-758`, `766-771`: seven copies of one walk (`exit when spent > 0 and spent + size > budget`); one set-based form, a running `sum(size) over (order by …)` kept while it fits or at its first row, replaces each loop
- `src/postgres.sql:316` and `src/postgres.sql:342`: `lease_until` is written equal to `visible_at` whenever `delivery` is set and cleared with it, so it restates `visible_at` (inferred from every write)
- `src/postgres.sql:5`: `state` holds `waiting`, `done`, `dead`; a running job is `waiting` with a delivery, and `zirbana.emitted` finds suspended runs by `delivery is null` (`src/postgres.sql:467`); no `paused` or `cancelled` state exists for `peers-work.md` 02.4 row [03]
- `src/postgres.sql:39`, `64` against `111`, `121`, `140`: the sent value is `message` in jobs and the outbox and `payload` in events, intake, and the log, and `payload` in `Message` (`src/messages.rs:163`): one value under 2 names
- `src/postgres.sql:7`: `zirbana.disposition` holds 3 values and `zirbana.admit` answers five as text (`src/postgres.sql:536`), which `Disposition` (`src/postgres.rs:31-37`) reads
- `src/postgres.sql:576-577`: `r.id >= coalesce(after, nil uuid) and r.id is distinct from after` states `after is null or r.id > after`
- `src/postgres.sql:270`, `483`: digests are `md5` over `json` text, which keeps whitespace and key order:
  - One message written twice by a language whose encoder varies reads as `conflict` (inferred)
- Ahead of every peer read, and kept:
  - Delivery-token fence on every lease call (`src/postgres.sql:289-299`)
  - Floors with `lift` over `pg_locks` (`355-375`)
  - First emission kept for later waits under one advisory lock (`444`, `464`)
  - Schedule slots in one statement (`281-287`)
  - Operation-derived send ids (`214-225`)
  - Receipts with reopening after a restore (`517-600`)

### [02.9]-[TESTS]

- `tests/memory.rs:54` onward and `tests/task.rs:48` onward return `Result<(), Box<dyn Error>>`, and `tests/task.rs:113` and `134` return `Err("setup: no work".into())`, which `STANDARD.md` refuses in test helpers too
- `tests/memory.rs:22-26` and `tests/task.rs:21-25` each declare `Seen`, and `tests/memory.rs:30-38` and `tests/task.rs:41-43` each declare `read`
- `tests/decisions.rs:117-125`: five cases over a three-arm `match` of `shutdown` restate it; the behavior is held by `tests/memory.rs:178-190` and `tests/task.rs:108-144` through a whole worker
- `tests/messages.rs:163-181` compares encodes with `tests/messages/*.json`, the hand-kept form the owner moved to `insta` on 2026-11-27:
  - `DESIGN.md` 11.3 calls them each binding's fixtures, yet no binding exists to read them
- `tests/memory.rs` and `tests/task.rs` run on `memory()` alone:
  - PostgreSQL store's cases sit in `live-tests/tests/postgres_store_keeps_its_work.rs`, written apart and starting a container through `bollard` (lines 10-11), outside the gate
  - This settles `peers-work.md` section 08's open row: no one case list runs over both stores
- `tests/decisions.rs:46-83` checks `slot` against a model that walks days, a test that can fail for a real fault, worth keeping

## [03]-[PEERS]

Peer designs to take, each tied to its row in `docs/research/peers-work.md` and the file it changes:

| [INDEX] | [DESIGN]                                                                                                                 |
| :-----: | :----------------------------------------------------------------------------------------------------------------------- |
|  [01]   | Concurrency and rate limits by key: a key column, a per-key count in the lease's `FOR UPDATE SKIP LOCKED` pick           |
|  [02]   | Priority: a small integer leading the ready index and the lease's order                                                  |
|  [03]   | Pause, cancel, redrive: queue-level pause, a cancelled state, redrive of dead work, pause after retries in place of dead |
|  [04]   | Code versions: a version on each job filtering the lease, `patched` on steps                                             |
|  [05]   | Fan-out and fan-in: child jobs naming a parent, a join as a wait on their completions                                    |
|  [06]   | Batched completion and renewal: one statement over `unnest` per pass, as sends are                                       |
|  [07]   | Poll buffer: leases sized by free slots the binding reports, apart from how many polls it holds                          |
|  [08]   | Replay tests: recorded `zirbana.op` rows replayed against a handler, diverging at `ZW004`                                |
|  [09]   | One suite every store passes                                                                                             |
|  [10]   | Reindex and held horizon: scheduled `REINDEX CONCURRENTLY`, the `xmin` horizon as a metric                               |
|  [11]   | Migrations: one folder of ordered scripts, each version a step                                                           |
|  [12]   | Pure core state machine with the I/O as its host, testable with no runtime                                               |

Peer row each design comes from:

| [INDEX] | [PEER_ROW]                                                                        |
| :-----: | :-------------------------------------------------------------------------------- |
|  [01]   | 02.4 [01]; 02.2 [04] Hatchet `sql/schema/v1-core.sql`, [05] DBOS `dbos/_queue.py` |
|  [02]   | 02.4 [02]; River, Oban                                                            |
|  [03]   | 02.4 [03]; 02.2 [02] Restate, [05] DBOS fork from a step                          |
|  [04]   | 02.4 [04]; DBOS `app_version`, Temporal                                           |
|  [05]   | 02.4 [06]; 02.2 [14] duroxide `src/combinators.rs`                                |
|  [06]   | 02.2 [10] River `internal/jobcompleter/`                                          |
|  [07]   | 02.2 [01] Temporal `pollers/poll_buffer.rs`, `worker/slot_supplier.rs`            |
|  [08]   | 02.4 [08]; Temporal `replay/`                                                     |
|  [09]   | 02.4 [09]; duroxide `src/provider_validation/`                                    |
|  [10]   | 02.4 [07]; Oban, River reindexer, pg-boss                                         |
|  [11]   | 02.2 [08] Absurd `sql/migrations/`; Oban migrations                               |
|  [12]   | 02.3, 02.2 [02] Restate `src/vm/transitions/`                                     |

Files each design changes:
- Row [01]: `postgres.sql` job table and `zirbana.lease`, `memory.rs`, `messages.rs` Send; today's `key` is a dedup key and needs its field's name (DBOS `deduplication_id`, Graphile `job_key`) first
- Row [02]: `postgres.sql:784`, `zirbana.lease` order at `319`, `memory.rs` `visible` key
- Row [03]: `postgres.sql:5` state, `zirbana.queue`, new functions; `decisions.rs` `Next`; `messages.rs` `Reason`
- Row [04]: `postgres.sql` job and `zirbana.lease`, `zirbana.recorded` at `379-388`, `messages.rs` Open
- Row [05]: `postgres.sql` job, `zirbana.wait`, `zirbana.complete`; call messages of `messages.rs`
- Row [06]: `task.rs:283-295`, `postgres.rs:159-179`, `postgres.sql` new array forms of `complete`, `renew`, `fail`
- Row [07]: `task.rs:304-309`, `messages.rs` Poll
- Row [08]: `tests`, over `postgres.sql:379-458`
- Row [09]: `tests/memory.rs`, `tests/task.rs`, and the PostgreSQL cases, as one case list per store
- Row [10]: Mover passes over `postgres.rs:269-291`
- Row [11]: `postgres.sql`, `postgres.version`, `postgres.rs:218-236`, and the engine's installer
- Row [12]: `task.rs` `Tending` into `decisions.rs`; see below

Whether the core keeps doing its own I/O (`peers-work.md` section 07 row [01]): the I/O stays in the core, and the state machine leaves it.
- Restate's shared core is I/O-free because its I/O is one stream to one server, which each SDK already holds:
  - Zirbana's I/O is PostgreSQL sessions, TLS, one pool of four per runtime and URL, the version check, and gathered sends (`src/postgres.rs:86-121`, `293-332`)
  - I/O-free core would hand that I/O to node-postgres, psycopg, and Npgsql, each writing it over one schema
- Temporal's sdk-core does its own gRPC I/O and ships native per platform, the form `ARCHITECTURE.md` 05 chose and what the crate does
- Restate's gain is testability and one artifact, and the crate holds half of it:
  - `Leases` (`src/decisions.rs:99-229`) is pure
  - `Tending` (`src/task.rs:177-373`) mixes the call order, rests, and hand-off with the futures it builds
- So `Tending` becomes a machine in `decisions` that takes asks, answers, and `now` and gives the calls to make:
  - Calls to make: lease of n, renewals, completions, a slot
  - `task.rs` becomes the driver that runs them
  - Replay tests and a later WASM build of the machine for runtimes with no native module (`peers-work.md` 02.4 row [10]) both follow

## [04]-[GAPS]

What `ARCHITECTURE.md` section 05 and `DESIGN.md` sections 10 and 11 promise that the crate lacks:

| [INDEX] | [PROMISE]                                                                                                         |
| :-----: | :---------------------------------------------------------------------------------------------------------------- |
|  [01]   | Rust API: typed queues, closures, concurrency, and module `run` listening for `TERM` and `INT`                    |
|  [02]   | Serialized interface every binding uses alone                                                                     |
|  [03]   | Bindings and `worker-c`                                                                                           |
|  [04]   | Stream source: claim, windows sized by busy time, one read in flight, retry holding the position, parking         |
|  [05]   | Calls of a running handler: step, sleep, wait, emit, key                                                          |
|  [06]   | Mover program: transfers, lift per pass, retention once a minute, restore reopening, 2 replicas                   |
|  [07]   | `install` given each home's roles, and the receiver rows of queues homed elsewhere                                |
|  [08]   | `memory()` holding done work, operations, suspensions, waits, events, a queue's retention                         |
|  [09]   | Run's resolve and reject: resolves after every worker shut down, rejects with the first refusal naming its worker |
|  [10]   | Schema upgrade across versions                                                                                    |

Source of each promise:

| [INDEX] | [SOURCE]                                        |
| :-----: | :---------------------------------------------- |
|  [01]   | `ARCHITECTURE.md` 05 rows [02]                  |
|  [02]   | `ARCHITECTURE.md` 05                            |
|  [03]   | `ARCHITECTURE.md` 05 rows [03] to [05], 06.1    |
|  [04]   | `DESIGN.md` 10.9, 11.3                          |
|  [05]   | `ARCHITECTURE.md` 05 row [07], `DESIGN.md` 11.7 |
|  [06]   | `DESIGN.md` 10.8                                |
|  [07]   | `DESIGN.md` 10.3                                |
|  [08]   | `DESIGN.md` 11.5, 11.8                          |
|  [09]   | `DESIGN.md` 11.4                                |
|  [10]   | Implied by `DESIGN.md` 25.1, 25.2 (inferred)    |

State of each promise today:
- Row [01]: None: the crate is the core alone
- Row [02]: `Worker` takes typed values (`src/task.rs:407`, `434`, `445`, `454`); no entry takes or gives JSON, so each binding would hold its own decode
- Row [03]: No `crates/worker-c`, and `packages/javascript` and `packages/python` hold `zirbana` alone
- Row [04]: No `Stream` source in Rust; SQL holds `claim`, `entries`, `advance`, not `hand`, `renew`, `park`
- Row [05]: SQL functions exist; no message, no Rust call, no `memory()` form
- Row [06]: Free functions, no program, no loop
- Row [07]: Homes and senders alone (`src/postgres.rs:51-57`)
- Row [08]: Dead work alone for a fixed 7 days
- Row [09]: None: no `run`
- Row [10]: Refusal by version alone

## [05]-[JUDGMENT]

Rebuild in place. The work schema is the crate's value and is ahead of every peer `peers-work.md` read on fencing, receipts, floors, and first emissions; its relations and its lease, send, admit, and step functions stay, and its stream functions, budget walks, cause arguments, and upgrade path are rebuilt to the design and the peers. `decisions.rs` holds the right form, a pure machine over a value of `now`, and grows to hold the call order `task.rs` keeps today. `messages.rs`, `error.rs`, and `memory.rs` are small and are rebuilt to the names and completeness `DESIGN.md` 11.3 and 11.8 state. A rewrite whole would throw away a fenced, restore-safe SQL core and a cancel-safe task for no gain; the danger is the opposite, that the missing layers (Rust API, bindings, streams in Rust, durable calls, the mover) get built on today's one-call-at-a-time task and inverted names, so rebuilding both lands first.
