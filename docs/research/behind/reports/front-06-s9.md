BASE: HEAD `35d1fac` at my start. `own.patch` is cut over HEAD `1cbcd32` with three patches stacked under it: `rebuild-daemons-machine`, `front-07-s10`, and `front-r-01` rebuilt with its own `assemble.py` against that base.

Slice S9 is built and every check passes on that tree. A queue now lives in its home database as a row of the work schema, a stream is a database of its own, and a send committed in one app's database arrives once in its receiver's through the mover's `transfer`, shown live. The code came before the tests here, so red was shown by breaks rather than by seeing each test fail first.

**1. What a consumer can state, run, or see**
- **Queue homes (559, 564):** each queue gets one home database:
  - A private or received queue goes to the request `database` names, else the app's one PostgreSQL request, else a database of the queue's own (`<app>.<key>`).
  - Every PostgreSQL database of an app holds one row per queue and stream the app names: homed there with its retention, or an outbox row of its home (560).
  - A stream is a database of its own holding its home row (572).
  - Test: `homes::each_queue_commits_in_its_home_and_each_stream_in_a_database_of_its_own`.
- **Sender roles (283):** only a sender holding no PostgreSQL request gets a login role, in the home database, limited to 63 bytes. A receiver or sender holding a database gets none, which closes the limit-63 fact you sent. A stream's own database and a queue's own database keep the database limit of 57.
  - Test: `homes::name_past_the_limit_of_its_database_or_its_role_is_refused` (8 rows).
- **`serves` naming a queue (153):** refused by the new `By::Homed`. A queue sits wherever its home database lands.
  - Tests: `placement::instance_serving_a_named_queue_is_refused`, `placement::named_queue_sits_in_its_home_database_wherever_that_lands`.
- **Planner (560, 562, 283):**
  - Each database holding rows gets a mover role `<db>_mover`, then `Install`, `Queue` per row it lacks, `Use` for its runtime role, and `Send` per sender.
  - A second plan takes nothing; each piece edited by hand takes its one step back; a stray mover or an unasked sender is retired.
  - Tests: `work::*` (10).
- **Driver:**
  - The mover is granted `CONNECT, CREATE`, runs the worker's SQL under `install`'s lock, and so owns the schema; `PUBLIC` loses `EXECUTE` on its functions.
  - Observation reads the version, the rows, the runtime role's use, and the senders. Schema `zirbana` no longer counts as a related relation under 462.
- **Live case:** `queue_share_sends_once` passes:
  - the work schema is planned whole and a second plan takes nothing;
  - `api`'s send and its upload row commit together, and a rolled-back send never arrives;
  - `notify`'s role can call `send`, and gets 42501 on a table and on a pure function;
  - the send moves once, and a row taken again answers `duplicate`;
  - the stream's entry reaches its log.
- **Builders print `database` by value (559):** `receive(invoices, { database: ledger })` prints `"database": "ledger"`; a value no key holds prints as passed, and the document then refuses it.
  - The key role now walks through a map (`null`/`None` steps) to a single field, in both kernels.
  - Tests: `builders::builder_prints_the_key_of_the_one_value_of_its_map_a_field_below_another_value_of_it_holds` (red before the change with `Unkeyed`), and a new golden `tests/fixtures/queue-homes`.
- **`up`:** builds the rows and asks for each mover's and sender's login. `EngineError::Unshared` stays only for identity projects.

**2. Capabilities before → after**

| Capability | Before | After |
|---|---|---|
| Queue home resolved | absent | whole |
| Stream database | absent (a share kind with no database) | whole |
| Work schema installed | absent | whole |
| Sender roles | wrong: a role for every named-queue request | whole |
| Mover roles | absent | whole |
| `database` by value | absent | whole |
| `serves` naming a queue | placed the queue | refused |
| A queue's or stream's record values (`planner/variables.rs`) | absent | still absent: the next slice's |
| A queue's home move (575) | absent | still absent |

**3. Types, variants, and public items added, with their readers**
- `resolver::{Work, Home}`, and `ShareKind::Database { work, senders }` with defaulted fields. `ShareKind::Queue` and `ShareKind::Stream` are removed. Read by `planner::share::worked`, `up.rs`, the live case, and the tests.
- `planner::share::{Row, Home, Work, mover, worked}`, `Wanted { work, senders }`, `Database.work`, and `Step::{Install, Queue, Use, Send}`. Read by the drivers, `up.rs`, and the tests.
- `catalog::{WORK, WORK_VERSION}`, read by the driver.
- `ShareError::Version`, read by the CLI's exit mapping.
- `By::Homed`, read by `landed`.
- `types::Duration` now derives `Ord`, which `Work` needs.

**4. Choices the decisions did not state**
- A queue of an app holding no database gets a database per queue need, not one per app. Adding a key then moves no home, which matters because a home move is a full state move (575).
- The mover owns the work schema, since a partition attach needs ownership of the log table. The runtime role gets explicit grants.
- The engine holds the version as `WORK_VERSION = 1`, and the live case reads it back.
- A row a request no longer names is kept, as data is.
- PostgreSQL evaluated `has_sequence_privilege` on non-sequences; the live run hit 42809, so the check is wrapped in `CASE`.

**5. What later slices read from this one**
- **The mover (work-model slice [14]):** each row homed elsewhere is a source→home edge. It logs in to each database as `<db>_mover` and calls `zirbana_worker::{transfer, retire, log, trim, sweep}`.
- **S11/S10 records:** `planner/variables.rs` still returns `None` for a queue and a stream. Which database a sender holding several databases names in its `URL` is undecided (a gap for 564).
- **Reshape:** the `environment-production` golden still has `serves` naming a queue. `emit.rs:783` still names database `queue`.

**6. New `[FRONT]` text, to append**
"…; slice S9: each queue resolved to its home database and each stream to a database of its own, the work schema installed by each database's mover with a row per queue and stream its app names, its runtime role's use and each sender's `send` and `emit`, `up` making them, and `database` printed by value; its live case passed on 2026-11-25."

**What changed with its readers:** `ShareKind` was reshaped, so I updated:
- `tests/src/{catalog,placement,spellings,shares}.rs`;
- the S7 and S8 live cases;
- `up.rs`;
- in `main.rs`, the `ShareError::Version` arm. Those hunks were taken against HEAD's text, because the checkout's copy had lost S11's lines.

The test `key_below_a_map` asserted a refusal that is now a capability, so I removed it.

**Breaks:** 23 recorded in `breaks.tsv`, all red: 8 in the resolver, 8 in the planner, 7 live.

**Decisions to amend:** sent to `main` as text for 559, 283, 560, and 153; 564 and 287 need no change.

**Spec lines the code contradicts**
- `phase-06-plan.md:211`: S9's file list lacks `planner/src/share.rs`, codegen, both kernels, and `cli/src/commands/up.rs`.
- The `catalog::interface` doc says a stream's name is cut by nothing. That holds for its row, but its database keeps 57.

**Things in `own.patch` that are not mine:**
- A `Cargo.lock` row adding `tracing` to the executor, which the stacked patches need to build.
- The removal of the orphaned `github.ts` and `github.py`, which `xtask write` does after slice [01]'s document change.

**On this computer:** Colima, `~/.lima`, `~/.docker`, Docker's contexts, and launchd's jobs are as I found them. I pulled and removed no image; the member image was already local. No `front-06-s9` container or volume is left. The count of anonymous volumes rose from 26 to 29 while other agents also ran.

Unverified: ty's check of the Python half of the new codegen test on the final tree. That machine's Python environment could not build while S11's work was in flight, though the case passed in an earlier tree and pytest passes on the final one. Settle with `cargo nextest run -p zirbana-codegen -E 'test(builder_prints_the_key_of_the_one_value)'` on the stacked tree.

Files are in /private/tmp/claude-501/-Users-bardiasamiee-Developer-zirbana/886614f8-167d-45a6-86c0-14852d122e40/scratchpad/agents/front-06-s9:
- own.patch
- breaks.tsv
- main-rs.patch
- r01/r01.patch
