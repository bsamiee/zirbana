BASE: `59572a0dfd4d872cb9b70f406063a4936b8a82ef`

# Second round — queue model

**Verdict: `overturn`.**

The draft correctly establishes that transactional sends and completions must sit in their respective applications' databases. Its recommended transport, however, makes committed work disposable when a replication slot is invalidated. The later `work-model.md` independently measures that loss.

The durable, receiver-drained outbox is the stronger direction. It still needs a precise transfer, deduplication, and recovery contract before its decision rows land.

## 1. Findings ranked by harm

### F1 — fault · self-contradiction

`docs/research/queue-model.md:244–248`

The draft deletes the only durable application-level record of a send before its destination acknowledges receipt, then recommends settings that can discard the remaining record in WAL.

`work-model.md:219` records the decisive counterexample:

- Replication subscription stopped.
- WAL retention limited to 1 MB.
- 20,000 sends committed.
- Slot invalidated with `wal_removed`.
- **Zero messages arrived.**

PostgreSQL 19 also applies its WAL retention limit at checkpoint time, so this setting is not a strict disk quota. [Replication configuration](https://www.postgresql.org/docs/19/runtime-config-replication.html)

**Replacement:** A cross-database send writes a durable outbox entry in the originating transaction. Its originating database retains that entry until the receiving database commits acceptance. Neither WAL retention nor replication-slot continuity constitutes acknowledgment.

Remove `[new-4]` and `[new-6]` as drafted. Logical replication may accelerate delivery, but cannot hold the only outstanding copy.

### F2 — fault · missing-join

`docs/research/queue-model.md:244`, decision [131]

Deduplication at replication apply time is not deduplication at send time.

I ran an independent in-memory state model of the proposed pending-key index:

| Event | Pending work at receiver | Completed effects |
|---|---:|---:|
| Two sends commit with the same key | 0 | 0 |
| First send arrives | 1 | 0 |
| First job completes | 0 | 1 |
| Second send arrives | 1 | 1 |
| Second job completes | 0 | 2 |

Both sends committed before either job completed. A queue-local unique index would have accepted one; applying the index during forwarding accepted both.

Removing the returned `msg_id` does not solve this difference. Neither does the move-time second key check in `work-model.md:337`.

**Replacement:** Distinguish the identity of an individual send from its business deduplication key. Define the scope and lifetime of a key across database boundaries, then prove that behavior under delayed transfer, simultaneous sends, completion, and replay. A remote receiver's numeric message ID is not the sender's identity.

A queue-wide, immediately resolved key cannot be decided asynchronously without changing its contract or coordinating with the receiver.

### F3 — fault · missing-join

`docs/research/queue-model.md:238–244`

A receiver's database is not uniquely determined by its application identity.

The proposed one-database-per-app-per-instance rule still permits an app to have database requests on distinct instances. Meanwhile, decision [371] permits placing a named queue independently through `serves`.

The resolver at `crates/resolver/src/parts.rs:143–171` implements precisely this independent placement, including precedence for a shared name.

Consider an app with an accounts database and a reporting database on different instances. A reporting handler cannot complete a message leased from the accounts database in its reporting transaction.

`work-model.md:335` improves the send side but selects the first database in key order for the queue URL. That is likewise not evidence of where a handler's transaction runs.

**Replacement:** Derive transport copies from the application's actual database shares. Define the receiving transaction's database explicitly in the worker's runtime contract where it cannot be inferred. Never choose a transactional destination by lexical key order.

PostgreSQL provides no connection spanning databases, even within one cluster. [PostgreSQL 19 database management](https://www.postgresql.org/docs/19/manage-ag-overview.html)

### F4 — fault · self-contradiction

`docs/research/queue-model.md:246`, decisions [129], [303]

A fenced completion that changes nothing does not necessarily prevent the handler's other database effects from committing.

A handler operating on attempt 1 can write an effect after attempt 2 acquires the message. Its completion affects zero rows, but the surrounding transaction can still commit.

The draft proves the successful completion and rollback cases, not this failure.

**Replacement:** Transactional handler completion must report whether it acquired the completion, or abort the transaction when the supplied lease is stale. The core's separate acknowledgment remains idempotent.

Test both attempts against the same effect table. The replaced attempt must not commit its effect using the transactional-completion interface.

External effects retain at-least-once semantics; a local transaction cannot make an external payment or HTTP request atomic.

### F5 — fault · coupling

`docs/research/queue-model.md:238–240`

Converting independent database requests into schemas silently changes consumers' database contracts.

Two requests whose migration SQL each creates `public.orders` can no longer coexist unchanged. One shared runtime role and one ordered `search_path` cannot make both requests' unqualified `orders` resolve differently.

PostgreSQL resolves an unqualified object against the first matching schema. [PostgreSQL 19 schemas](https://www.postgresql.org/docs/19/ddl-schemas.html)

The independently recorded ORM results in `work-model.md:200–209` strengthen the finding: Prisma and Drizzle required database-level schema creation, while Prisma's marker also collided between applications in the same database.

**Replacement:** Preserve database-per-share and its existing migration contract. Install transactional work support beside each actual database where the app can send.

Separate schemas remain suitable where the consumer's data model already uses them, not as an implicit translation of independent database requests.

### F6 — fault · wrong-fact

`docs/research/queue-model.md:182–188,196,252`

`MAXLEN ~` is not a byte quota, and `work_mem` is not a session-wide memory quota.

Valkey counts stream entries. Its command syntax also makes `MAXLEN` and `MINID` alternatives. [Valkey XADD](https://valkey.io/commands/xadd/)

The later work-model trial at lines 275–283 filled a server at 15,497 entries even though the proposed limit was 20,000.

PostgreSQL applies `work_mem` to individual query operations and workers; multiple operations can consume it simultaneously. [PostgreSQL 19 resource consumption](https://www.postgresql.org/docs/19/runtime-config-resource.html)

**Replacement:** A derived stream or kept-key-value instance has its own resource allocation. Intentionally shared instances expose their shared capacity and failure domain. Do not translate age retention into an entry-count limit or present a query-operation setting as memory isolation.

### F7 — fault · omitted-caveat

`docs/research/queue-model.md:248`

The proposed replication configuration omits PostgreSQL 19's `max_active_replication_origins` and the underlying `max_worker_processes` budget.

For a fully connected directed graph of applications:

| Applications | Publisher–subscriber pairs |
|---:|---:|
| 2 | 2 |
| 5 | 20 |
| 10 | 90 |
| 50 | 2,450 |

These are calculated topology requirements, not throughput measurements. The actual number depends on the application's queue graph.

PostgreSQL requires origin capacity, leader apply workers, synchronization capacity, parallel apply workers, and capacity for competing background workers. [PostgreSQL 19 logical replication configuration](https://www.postgresql.org/docs/19/logical-replication-config.html)

Failover also requires synchronized logical slots on the promoted standby, which is not the default subscription behavior. [Logical replication failover](https://www.postgresql.org/docs/19/logical-replication-failover.html)

**Replacement:** Reject replication-per-pair as the mandatory transport. If retained as an optimization, its plan derives the complete graph and capacity requirements and accounts for failover, upgrade, and subscription recreation.

### F8 — decision · self-contradiction

`docs/research/queue-model.md:252–257`

The isolation rule forbids the draft's own default deployment: separate application databases still share unbounded WAL, disk, and instance-wide availability.

The alternatives are not equivalent:

- One instance per application provides better isolation but increases the minimum deployment's resources.
- A shared instance provides economical operation but deliberately shares failure and capacity.
- Separate databases alone do not provide the first alternative's guarantees.

`pgBackRest` 2.60.1 `doc/xml/reference.xml:1775` confirms that selected-database restore is still cluster recovery with other databases made inaccessible.

**Replacement decision:** Applications may share a physical instance as a documented placement outcome. Database placement, capacity, failure domain, and recovery scope must remain explicit in the resolved plan. Independent placement changes no application code.

This replaces the absolute rule in `[new-8]`, not merely its Valkey example.

### F9 — reduction · coupling

`docs/research/queue-model.md:242`

`receive(queue)` duplicates the receiver relationship already present in `worker(source: queue)` and makes that duplication the consumer's responsibility.

The draft correctly identifies a genuine missing join: deployment cannot infer worker sources from the existing declaration. But adding another consumer word does not verify that the corresponding worker actually exists or runs.

**Replacement:** Derive participation from `needs` and receiving behavior from runtime worker registration, as `work-model.md:67–68` proposes. A receiver's claim must be durable, shared by replicas, and transferable during an intentional deployment change. Runtime discovery does not, by itself, prove that claim protocol.

Keep the existing declaration shape.

## 2. Strongest alternative

A receiver-drained durable outbox removes the central replication failure:

```mermaid
flowchart LR
    ST["Sender transaction"] --> O["Durable outbox"]
    O --> T["Retryable transfer"]
    T --> RT["Receiver transaction: inbox and receipt"]
    RT --> A["Acknowledge originating entry"]
    RT --> W["Worker leases locally"]
    W --> C["Handler effect and completion"]
```

Merely moving rows between databases is insufficient. An independent state-model trial produced these outcomes:

| Transfer order | Crash between commits | After retry |
|---|---|---|
| Delete source, insert destination | Source gone | Zero messages |
| Insert destination, delete source | Both copies remain | Two messages without receipt deduplication |

The destination must therefore commit a durable receipt and accepted message together. The source deletes only after confirming that receipt.

`work-model.md:333` proposes retaining origin IDs for one day. That does not prove correctness for a sender unavailable for two days, or restored from a much older backup. Receipt retention must follow the actual replay and recovery contract, independently of the queue's finished-work retention.

The competing designs fail for distinct reasons:

- **Separate central queue:** cannot join the sender's PostgreSQL transaction.
- **One shared database:** cannot survive independent database placement without changing its transactional behavior.
- **Foreign tables:** `postgres_fdw` has no remote two-phase commit, as PostgreSQL `REL_19_0`, `postgres-fdw.sgml:1166–1167` confirms.
- **Transient WAL-only outbox:** loses accepted work when replay continuity disappears.
- **Durable outbox and local receiving queue:** preserves the necessary transaction boundaries, but its transfer and recovery invariants still require proof.

## 3. Coverage against the ten companies

| Company | Remaining failure or required join |
|---|---|
| Marketplace | A committed payment cannot lose its payout job during receiver downtime. F1 and F2 are decisive. |
| Tenant SaaS | Per-tenant databases, regional residency, and independent restores require F3 and F5. |
| AI product | Long-running GPU work requires durable checkpoints beyond one message lease. |
| Ledger | Posting and completion must be fenced together; a PostgreSQL transaction cannot cover a separate TigerBeetle transaction. |
| Device fleet | Count-based trimming fails to isolate variable-sized telemetry. |
| Media pipeline | Each pipeline hop needs durable acceptance; object storage cannot join the database transaction. |
| Analytics | Shared disk, WAL, and snapshots must not silently undermine ingestion or app queues. |
| Mobile backend | Push delivery remains externally at least once. Queue deduplication does not guarantee one notification. |
| Shop | Moving from combined server/worker execution to separate deployments must preserve queue identity and receiving ownership. |
| API platform | Durable per-endpoint retries, redrive, and external delivery identifiers are not established by placement alone. |

The marketplace is sufficient to disprove the recommended transport. The ledger is sufficient to disprove the broader assumption that every required transactional effect necessarily lives in PostgreSQL.

The draft's statement at line 228 that today’s placement serves the mobile and device companies as written is correspondingly too strong: their actual delivery and replay needs go beyond the cases drawn.

## 4. Evidence and what stands

Fresh source reads confirmed:

- pgmq `v1.13.2`, commit `51468f6`: `pgmq.sql:392–404` reads from the lowest visible message ID and increments attempts; lines 725–745 implement sending as one insert.
- PgBouncer `1.26.1`, `doc/usage.md:419`: pools are keyed by database and user.
- River `v0.51.2`, `client.go:1946`: `InsertTx` accepts the caller's transaction.
- pgschema `v2.0.0`, `cmd/plan/plan.go:61`: one schema is selected by the plan command.
- PostgreSQL 19.0, `procarray.c:1778–1803`: ordinary relation vacuum horizons distinguish databases.
- PostgreSQL 19's current logical replication and resource-management documentation.

The archived transaction, pooling, and vacuum measurements in the draft remain valuable. The **0.209 ms versus 4.877 ms** vacuum-horizon result supports keeping independent applications in independent databases.

I did not rerun those database benchmarks. The sandbox is read-only; fresh container trials require writable runtime state. The in-memory traces and topology calculations above were executed independently but are not PostgreSQL integration tests. The full peer release catalog and every hosted vendor claim were not independently revalidated.

## 5. Decisions and open row

Do not land `[new-1]` through `[new-8]` as a batch.

Preserve their established premises: sender-local transactions, receiver-local transactional completion, database-level vacuum horizons, and transaction-compatible pooling.

Amend decisions [19], [129], [131], [282], [287], [301], [303], [313], and [371] only with the resolved transport and placement contracts. Decisions [277] and [329] should retain database-per-share.

**Replace STANDARD.md [182] with:**

> Transactional sends reside in the originating PostgreSQL database and transactional completions in the handler's PostgreSQL database. Establish durable cross-database acceptance, acknowledgment, deduplication, receiving ownership, and replay across recovery before deriving queue links. Logical replication alone does not preserve pending work after slot loss.

The row remains open.

**Contradicted or incomplete specification lines:** `SHAPE.md:519,524,540,551,570`; `DESIGN.md:367,429–435,1513,1518,1532,1602`.

**Breaks:** No production code edited; no mutation tests applicable.

**Unverified:**

- Run a two-database transfer with receiver commit, immediate receiver crash, completed work, and sender replay after receipt expiry.
- Run concurrent keyed sends across two originating databases with delayed transfer and completion between deliveries.
- Run handler attempt replacement and transactional completion against a separately verified effect table.
- Exercise two database shares in one receiving app, each on its own instance.
- Restore sender and receiver independently across different recovery times; verify every accepted send's disposition.
- Exercise multi-application fixture scopes and verify that generated links target only their scope.

No repository files or generated artifacts changed. 

