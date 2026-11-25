BASE: `adeefd3031e0514c148ea3ae861a7e28ebe17efd`  
TARGET: [docs/research/work-model.md](/Users/bardiasamiee/Developer/zirbana/docs/research/work-model.md), uncommitted revision of 2026-11-25  
MODE: `draft`, adversary

## 1. Verdict — `overturn`

Keep PostgreSQL as the default store for transactional background work, separate application databases, declared receiving ownership, and transactional outboxes. The revised draft establishes the right local transaction boundaries.

Overturn three parts of the design before landing its decisions:

- The lifetime of transfer receipts and acknowledgments. The revised protocol admits duplicates even without a restore.
- The durable execution contract. The draft names operations without establishing their replay identities, transitions, or atomicity.
- The stream's connection and ownership model. The proposed resource record cannot express the topology its implementation needs.

I inspected the previous round's SQL, shell scripts, and available outputs, and executed independent state models. The previous round demonstrated narrower properties than the new decisions claim.

## 2. Findings, ranked by harm

### F1 — fault · wrong-fact · `work-model.md:107–119`, [new-4], [new-13]

A receipt's lifetime cannot begin at destination acceptance and be derived from the source's restore window alone.

Consider a seven-day source restore window:

1. The home accepts message M on day zero.
2. The source acknowledgment fails to commit.
3. The home expires its receipt after eight days.
4. The source retries on day nine.
5. The home accepts M again.

No restore occurred. An acknowledgment that eventually commits on day 7.5 also permits a subsequent source restore to day seven, reviving M after its receipt expires.

There is a second failure when windows differ. With a six-hour source window and 30-day home window, the destination can expire the receipt while the source retains the acknowledged message. Restoring the home to a point *after* its original effect and receipt expiration causes the reset to reopen a message that was already processed.

Trials T1–T3 independently confirm these counterexamples.

**Replacement for [new-4]:**

> Receipt retirement is conditional on durable source acknowledgment and the expiration of every supported source recovery point and in-flight attempt capable of reviving that message. Source payload retirement is conditional on the expiration of every supported home recovery point requiring its replay. The two endpoints reconcile retirement state before removing evidence; absence of a receipt alone does not establish that acceptance was lost.

Indefinite retention is the simplest correct baseline while this protocol is established. Bounded retention requires a retirement checkpoint protocol, not another duration added to the existing calculation.

Neon's history window also does not bound every recoverable snapshot. Its plans separately support manual snapshots and scheduled backups. [Neon plans, updated November 24](https://neon.com/docs/introduction/plans).

### F2 — fault · self-contradiction · `work-model.md:7,63–65,115–119,267,415`

Independent restoration does not preserve causal consistency, and the worked media example contradicts the proposed guarantee against accepting downstream sends twice.

The media handler completes its job and sends `transcoded` in one transaction. Restoring media before that transaction reruns the handler and generates a fresh send ID. The API's receipt of the original send cannot deduplicate the new UUID.

Conversely, restoring the API to before an upload was committed does not remove its already accepted media job or rendered output. Direct sends into a home by applications without PostgreSQL have no separate source record from which lost jobs can be reconstructed.

**Replacement:**

> Crash recovery preserves committed transfers within the supported durability contract. Point-in-time restoration deliberately rolls back a recovery domain. The restore reports downstream work retained outside that domain, work it can replay, and effects requiring reconciliation. It fences affected delivery endpoints until reconciliation finishes. Independent restoration does not promise causal consistency across databases or external systems.

The stronger alternative is a coordinated recovery domain containing application state and its consequential work. That reduces cross-domain ambiguity but sacrifices independent restoration. Neither pgBackRest's selective recovery nor a larger receipt window resolves this tradeoff. [pgBackRest command reference](https://pgbackrest.org/command.html).

### F3 — fault · missing-join · `work-model.md:75,267`, [new-2], [new-3], [new-7]

The proposed step-derived send identity conflicts with the UUID identity contract and cannot identify several operations within one step.

`<job>:<step>` is not a UUIDv7. Two distinct sends inside one step acquire the same proposed identity. The SQL signature also carries no job, step, or operation context, so its implementation cannot derive that identity from the transaction as drawn.

**Replacement:**

> Every durable external operation has a stable identity scoped to its logical run, step, and operation. A persisted operation record supplies its UUID and request identity. Retrying the same operation returns its recorded disposition; distinct operations receive distinct identities. An operation repeated with different input is reported as a conflict.

Apply this to completed-handler sends, locally accepted sends, events, child work, and relay fan-out—not only calls inside `ctx.step`.

The ledger example at line 310 is additionally incorrect. TigerBeetle takes a constrained unsigned 128-bit identifier, not the proposed textual step key. Its operation ID must survive replay, and the existing transfer's disposition must be interpreted correctly. [TigerBeetle transfer reference](https://docs.tigerbeetle.com/reference/transfer/).

### F4 — fault · missing-join · `work-model.md:104–105,207,220`, [new-4]

Holding a source transaction open across the destination commit treats contention in the experimental receiver as a necessary property of the transfer protocol.

The archived implementation checks for an existing receipt, inserts a job, and then inserts the receipt. Concurrent movers can enter the insertion path together. The previous trial's uniqueness failures establish that this implementation races; they do not establish that a network-spanning source lock is required.

The second reader's `locked.sql` also stores `coalesce(j.id, f.id)` as a receipt's job ID. When a business-key conflict suppresses the job insertion, this does not identify the existing holder.

**Replacement:**

> Destination acceptance starts by atomically admitting the message's immutable identity against its receipt uniqueness constraint. Only newly admitted identities produce jobs, events, or log entries. The receipt records the actual resulting disposition and commits with it. A source acknowledges confirmed acceptance in a separate short transaction.

PostgreSQL 19 offers conflict-handling operations for atomic admission and retrieval. [PostgreSQL INSERT](https://www.postgresql.org/docs/19/sql-insert.html).

A short source claim may suppress redundant transfers, but correctness belongs to destination admission. The draft's alternative holds connections and locks during network failures and conflicts with its own one-minute idle transaction timeout. Cleanup tied solely to successful `ack` calls also leaves acknowledged rows in an idle source indefinitely.

### F5 — fault · missing-join · `work-model.md:203,208,268`, [new-5], [new-7]

Splitting `delivery` from `attempt` does not establish the lease lifecycle.

The archived `complete` predicate checks ID, attempt and `state = 'waiting'`. It does not distinguish an active lease from an expired, released, or suspended one. C3 tests replacement by a second lease, not expiration without replacement.

Suspending a job through `wait` or `sleep` likewise needs to invalidate its current execution authority immediately, rather than when another worker next leases it.

**Replacement for [new-5]:**

> Every lease has an execution token and deadline. Completion, renewal, failure, checkpoint and suspension lock and validate the active execution before changing its state. Expiration, cancellation and suspension relinquish execution authority. Transactional completion by a holder without that authority aborts its transaction.

Lease validation must use the intended database clock after the relevant lock is obtained. PostgreSQL's `now()` remains fixed at transaction start. [PostgreSQL date/time functions](https://www.postgresql.org/docs/19/functions-datetime.html).

Required tests include expiration before replacement, concurrent completion and renewal, suspension followed by stale completion, and an old execution surviving a restore or home move.

### F6 — depth · missing-join · `work-model.md:257–273`, [new-7]

The durable execution design lists operations but leaves out the state transitions that make those operations durable.

A wait can read no event while an emitter reads no registered wait. Both commit, leaving the event stored and the job asleep. A relative sleep recomputed during replay can postpone execution indefinitely. An event arriving after a timeout can change the result of an earlier wait unless the timeout outcome is itself checkpointed.

Absurd is a particularly strong contrary form. Its tagged SQL establishes a lock order between event and run rows and associates waits with checkpoints. Those are substantive mechanisms not present in the proposed table inventory. [Absurd 0.5.1 SQL, `await_event` and `emit_event`](https://raw.githubusercontent.com/earendil-works/absurd/0.5.1/sql/absurd.sql).

**Replacement:**

> Sleeps, waits and steps are checkpointed operations of a logical run. Suspension persists its original deadline and invalidates its execution token atomically. Event acceptance, wait registration, timeout and cancellation serialize their competing transitions. A completed operation's recorded outcome is immutable under replay. Active runs retain their referenced checkpoints and events regardless of finished-work retention.

Also specify deployment compatibility. Renaming a completed payment step is not merely a documentation caveat when its new name creates a new external operation.

### F7 — fault · coupling · `work-model.md:73,101–104,126`, [new-1]

`queues: true` places every receiving queue of an application in one database, even when its handlers write different databases.

An analytics application with independent billing and event-processing PostgreSQL requests cannot atomically finish both kinds of work under this shape.

**Replacement:**

> A receiving queue resolves its transactional home to a database request. Where there is exactly one eligible request, the engine derives it; where there are several, the receiver names the existing database value. Different receiving queues may resolve to different databases of one application.

For example, `receive(billing, { in: billingDb })` states a necessary relation rather than marking an entire database as the home of unrelated queues.

`receive` itself stands: neither the queue's identity nor the deployment identifies its receiver under decision [19].

### F8 — fault · missing-join · `work-model.md:68,74,102–106,326,342`

The stream's generated record cannot serve both sides of its proposed topology.

A PostgreSQL-backed application's `URL` identifies its local database, while the stream log and consumer position reside in the stream database. `SENDERS` lists source databases, not the missing log endpoint.

Two independent applications also commonly name their workers `index`. Under [new-14] and `SHAPE.md:544`, those names collapse into one group and divide work rather than independently consuming it.

**Replacement for [new-6] and [new-14]:**

> A stream resource resolves its sending endpoint, log endpoint and stable logical identity separately. Its consumer group is identified by the application identity and worker name within that stream; replicas share the group. The engine owns transfer and retention independently of whether a consumer is currently running.

The sender and log endpoints may resolve to the same database without changing the consumer's code. The engine derives the distinction; the consumer supplies no new address or role word.

### F9 — fault · naive-scope · `work-model.md:251–253,303–305`, [new-14]

The PostgreSQL stream trial establishes an ordering mechanism, not a stream implementation suitable for the covered companies.

`log.sh` uses an unpartitioned table, one position primary key, a local inbox, and readers writing observed positions into `seen`. It exercises neither independent database transfer nor fenced group advancement, receipt expiry, failover, or partition retirement.

PostgreSQL requires partitioned uniqueness constraints to include partition keys. Dropping a partition directly also takes an exclusive lock on its parent. [PostgreSQL CREATE TABLE](https://www.postgresql.org/docs/19/sql-createtable.html), [Partition maintenance](https://www.postgresql.org/docs/19/ddl-partitioning.html).

**Change:** Specify the log's admission identity, position allocator and recovery high-water mark; fenced consumer acknowledgments; partition boundaries and creation; lagging-group disposition; and bounded retention maintenance before adopting [new-14].

At 10,000 messages/s and 200 bytes each, seven days is **1.21 TB of payload alone**, before indexes, receipts, replication, WAL or backups.

JetStream is the strongest measured contrary form: it already owns disk-backed streams, positions, independent consumers and retention. [NATS JetStream](https://docs.nats.io/concepts/jetstream). Its outbox integration would still need reliable acceptance.

The crate exclusion is real: local `async-nats-0.53.0/Cargo.toml:99–104` requires `time`; enabling `chrono` adds that dependency rather than removing `time`. This rules out the current crate under the repository's rules, not the architecture of a separate disk-backed log.

### F10 — fault · missing-join · `work-model.md:133`, [new-1], [new-11]

Copying waiting jobs, events and runs is insufficient to move a queue home.

The old home also holds receipts, completed jobs, scheduled slots, checkpoints, execution generations and acknowledgments. A previously accepted message can retry after cutover and be accepted again if its receipt stays behind.

**Replacement:**

> Moving a logical queue or stream transfers its complete live and recovery state, preserves its identity, fences old senders and execution holders, verifies the target, updates connection records and resumes from the recorded move phase. The old home cannot acknowledge new work after cutover.

Join this directly to `shape-whole.md` [new-5]. Do not create a second move mechanism for work.

### F11 — cost · omitted-caveat · `work-model.md:149,156,290–292`, [new-8], [new-9], [new-10]

The resource calculations expose some costs but conceal others.

- Neon bills compute, not each PostgreSQL database independently. Several databases on a compute do not multiply its baseline by their count.
- Polling prevents five-minute suspension; 180 CU-hours/month at 0.25 CU is correctly above the free allowance. Free storage is also only 1 GB per project. [Neon pricing](https://neon.com/docs/introduction/plans).
- Source connections multiply by receiving process replicas and source endpoints. Fifty applications with many-to-many subscriptions cannot be priced from one local worker pool.
- A container limit above Valkey `maxmemory` does not establish that a full server can survive persistence or replication overhead. [Valkey eviction documentation](https://valkey.io/topics/lru-cache/).

**Change:** Derive connection budgets from resolved transfer ownership, report pending and retained bytes separately, account for actual compute boundaries, and surface aggregate host reservations.

Prefer an engine-owned transfer owner per destination over giving every application process a potential transfer connection to every source.

### F12 — reduction · tame-landing · `work-model.md:224–229`, [new-2]

Removing pgmq is reasonable, but its strongest contrary form has not been defeated by the stated argument.

The tagged PGMQ installation documentation supports versioned SQL installation. Its underlying send is an ordinary table insertion. Neither requires linking its Rust crate into the worker. [PGMQ installation](https://raw.githubusercontent.com/pgmq/pgmq/v1.13.2/INSTALLATION.md), [PGMQ SQL](https://raw.githubusercontent.com/pgmq/pgmq/v1.13.2/pgmq-extension/sql/pgmq.sql).

The reported 120,000 sends/s against 55,600 is a producer ceiling with backlogs of 2,044,500 and 865,500 respectively, not sustainable completed-job throughput. Both forms degraded behind a held snapshot.

**Change:** Keep own SQL as the leading candidate because the new identity, fence, checkpoint and receipt contracts need control over its schema. Compare complete implementations with equivalent durability and retention, including schema upgrades, before calling the replacement proven.

Also correct [new-2]'s wording: `one zirbana.job table for every queue homed there` should be **one job table per database, containing its homed queues**.

## 3. The ten-company test

| Company | Remaining counterexample |
|---|---|
| Marketplace | Payout receipt expires during a prolonged acknowledgment outage. |
| Tenant SaaS | Independent regional restoration leaves downstream orphaned work. |
| AI product | Durable waits and model operations need stable replay identities across deployments. |
| Ledger | A repeated handler operation must retain its original external transaction identity. |
| Device fleet | A 1.21 TB retained payload requires demonstrated partition maintenance and sustainable intake. |
| Media pipeline | Restored completion emits a fresh downstream message ID. |
| Analytics | Separate transactional destinations and consumer-group identities are required. |
| Mobile backend | Fan-out needs per-recipient operation identities, throughput and retry dispositions. |
| Shop | Reservation expiration must survive restored schedules and replayed waits. |
| Developer platform | Webhook effects need independent delivery identities, replay controls and per-customer limits. |

The media pipeline works through ordinary transactional enqueue, durable admission, fenced completion and a stable downstream operation identity. Its restore case breaks the current draft.

The ledger demonstrates the stronger limit: transactionally completing PostgreSQL work cannot atomically commit a posting in TigerBeetle. The application can reconcile a stable external operation, but the worker cannot manufacture a cross-store transaction.

## 4. Independent trials

Executed using in-memory Python models. These establish logical counterexamples; they are not new PostgreSQL load measurements.

| Trial | Result |
|---|---|
| T1 — acknowledgment absent beyond receipt TTL | Two acceptances |
| T2 — delayed acknowledgment followed by valid source restore | Two acceptances |
| T3 — unequal recovery windows and missing-receipt reset | Two effects |
| T4 — source restored before send | One orphaned destination acceptance |
| T5 — two sends within one step | One distinct operation identity |
| T6 — restored completion sends a fresh UUID | Two downstream admissions |
| T7 — expired, unreplaced lease under archived predicate | Completion accepted |
| T8 — two apps use the same stream worker name | One group |
| T9 — all six ordered two-mover interleavings | Check-then-insert conflicts in four; atomic admission produces one job in all six |
| T10 — event emitted between wait lookup and registration | One stored event, one sleeping wait, zero wakeups |

All assertions passed.

The draft's disk arithmetic also reproduces correctly at 100 sends/s over eight days: 32.694 GB for 473-byte source records and 7.465 GB for 108-byte receipts. This excludes indexes, backups, WAL and potentially indefinite pending records.

I inspected the available `run.out`, `fanout.out`, load outputs, `work.sql`, `locked.sql` and `log.sh` under the previous investigators' scratch folders. They substantiate C1's narrow crash case and C3's replaced-lease case. C4 uses a timestamp-based reset, not the new receipt-absence algorithm. The replacement algorithm has not inherited that trial's proof.

## 5. What stands

- PostgreSQL provides the correct transaction boundary for application effects and work held in the same database.
- Durable outboxes avoid coupling message survival to logical replication-slot retention.
- Separate databases avoid the cross-application transaction-horizon coupling of schemas in one database.
- Explicit `receive` ownership eliminates an otherwise necessary distributed receiver registry.
- Ordinary indexed ready-state reads are preferable to the unproved sequence-floor mechanism.
- Separating kept Valkey requests from mutually evictable caches is appropriate.
- Serialized destination admission is a sound basis for assigning log positions, provided its retention, concurrency and recovery invariants are established.

## 6. Decisions and remaining work

Do not close `STANDARD.md` section 08, row **[182]**. Replace its open text with:

> Establish the work schema's transactional destinations, durable admission and acknowledgment retirement, recovery-domain contract, execution authority, durable operation identities, checkpoint transitions, and stream endpoint and consumer-group model. Hold each across independent restoration and home movement.

Revise drafted decisions [new-1]–[new-9], [new-11], [new-13] and [new-14] with the replacement text above before landing. In particular, the amended decision set must include existing [303], [310], [312] and [333], which still specify pgmq lease operations and Valkey stream behavior.

Decision [19] can remain: worker implementation and scheduling logic need not reach deployment. The engine must nevertheless resolve resource ownership and maintain transfer independently of handler availability.

Spec lines requiring reconciliation include `SHAPE.md:519,523–527,540–551,562–567` and `DESIGN.md:1531–1544,1564,1701`.

No repository or generated files changed. No containers or images were created or removed. Production-code breaks do not apply to this draft review.

**Unverified:**

- Live PostgreSQL 19 receipt retirement, simultaneous admission, lease transitions and recovery-domain cases. Extend the archived `run.sh` and `race.sh` with T1–T10.
- Partitioned stream retention, fenced group advancement and sustainable 10,000-entry/s intake. Extend `log.sh` to use actual cross-database outboxes and group state.
- Hosted role settings, schema upgrades and per-instance cutover through Neon, Supabase, RDS and other supported forms.
- Complete peer performance comparisons against Absurd and versioned SQL-only pgmq.
- Full independent revalidation of every secondary company and vendor claim in the research corpus.

The Docker API refused access, and the filesystem sandbox was read-only. The live trials and scratch report could not be written or executed in this session; the verdict rests on the inspected evidence, primary-source verification and independently executed counterexamples.

