BASE: `59572a0dfd4d872cb9b70f406063a4936b8a82ef`  
TARGET: `docs/research/work-model.md`  
MODE: `draft`, adversary

## 1. Verdict — `overturn`

Keep transactional work in the sender's database and lease work in the receiver's database. Overturn the protocol connecting them.

The draft finds the correct transactional boundaries but does not establish a reliable transfer protocol across them. It replaces a PostgreSQL placement problem with an underspecified distributed system, then treats receiver exclusivity, deduplication, completion, and independent restoration as settled properties.

The strongest alternative is a durable transactional outbox with an explicitly resolved destination, a durable receiver inbox, and acknowledgment of committed acceptance. It needs neither logical replication slots nor a separate broker.

## 2. Findings, ranked by harm

### F1 — fault · missing-join · `work-model.md:333`, [new-2]

The receiver's insertion and sender's deletion cannot form one transaction across independent PostgreSQL databases.

Deleting before destination commit loses work on failure. Committing the destination first permits redelivery after failure. The latter is recoverable, but only with a durable receipt that survives completion, retries, and ambiguous commit results.

**Replacement:**

> Every cross-database send commits an immutable message identity and payload in the sender's transaction. The destination atomically records acceptance and inserts the work. The source acknowledges delivery only after confirmed destination acceptance. Repeated transfers return the original acceptance without inserting another message.

The one-day deduplication window needs an independent retention decision. It cannot be inferred from ordinary queue retention.

### F2 — fault · self-contradiction · `work-model.md:67–68`, [new-2]

A worker's startup cannot establish that its app is the sole receiving app when the candidate receivers hold different databases and the declaration establishes no authoritative destination.

Two apps starting concurrently can each observe no receiver. A partition prevents either from establishing the absence of the other. A rolling release can also change the receiving app while work remains at its old destination.

`DESIGN.md:1250`, decision [19], expressly keeps worker sources out of deployment.

**Replacement:** Restore the directional distinction from `queue-model.md` [new-3]: `receive(queue)` establishes the destination of a named queue; passing the queue elsewhere declares a sender. Refuse conflicting destinations at planning. Replicas of the destination remain interchangeable.

`receive` is not a redundant consumer word: the missing direction cannot be derived from the existing definition. The strongest no-word alternative needs an authoritative, fenced runtime registry and introduces a coordination dependency into otherwise independent databases.

### F3 — fault · wrong-fact · `work-model.md:138,265,351`, [new-11]

Restoring one database alongside its instance and copying it back does not preserve the consistency of transfers between databases.

Consider a payment recorded in A, forwarded into B, and acknowledged at A. Restoring B to a point before acceptance removes its work without restoring the acknowledged source message. Conversely, restoring A can replay completed work after B's one-day receipt expires.

A restored sequence can also reuse a numeric identifier previously accepted by B for a different message.

**Replacement:**

> A restore names its affected recovery domain. Cross-database delivery records are retained for the supported recovery horizon; restored destinations reconcile acceptance against retained source records. Message identities remain unique across restore histories. Independent restoration does not promise consistency with external effects.

pgBackRest 2.60.1 supports selective recovery through `--db-include`, but this changes which database files are recovered, not cross-database causal consistency. [Command reference](https://pgbackrest.org/command.html).

### F4 — fault · self-contradiction · `work-model.md:339`, decisions [129], [303]

A fenced completion that changes nothing cannot guarantee atomic completion of a handler's effect.

`SHAPE.md:525` allows an old handler to continue after its lease expires. If that handler writes its effect, calls a completion operation that silently affects no row, and commits, the effect survives despite loss of ownership. The replacement handler can then commit the same effect again.

**Replacement:**

> Transactional completion verifies that the handler owns the current lease and either completes it or fails the transaction. Automatic completion after an already successful transactional completion remains idempotent.

Separate the result-bearing transactional operation from the core's idempotent cleanup. This does not promise exactly-once external side effects.

### F5 — fault · omitted-caveat · `work-model.md:337`, decision [301]

Two senders can each successfully claim the same key and return different local identities before the receiver resolves their conflict.

Receiver-side deduplication cannot retrospectively make both responses identify the same accepted message. Arrival order determines which payload wins.

**Replacement:**

> A send returns its durable source receipt. Queue-wide key acceptance occurs at the destination. A source receipt and a destination's accepted message identity are distinct; conflicting keyed payloads have a defined disposition rather than being silently discarded.

Immediate, globally authoritative keyed acceptance and an independently committing sender transaction cannot both remain available during a network partition.

### F6 — fault · missing-join · `work-model.md:54,69–70,331–335`

A receiving app with two PostgreSQL requests has no defined database in which its handler completes atomically. The first database in key order is not evidence of where the handler writes.

Moreover, [new-2] moves rows from other naming *apps*, whereas [new-1] creates tables in every database of the same app. A send through its second database has no specified transfer path.

**Replacement:** Resolve one destination database for each receiving queue. Derive it when the receiver has exactly one database; otherwise state the existing database reference as its transactional destination. All other databases, including those of the receiving app, are sources.

The relation is necessary only where the existing definition is ambiguous. No design can join a transaction spanning arbitrary independent PostgreSQL connections without changing the transaction contract.

### F7 — fault · tame-landing · `work-model.md:187–192,240,343`

The floor benchmark does not establish the floor algorithm's correctness.

The claimed ticker waits for every transaction older than its tick. The benchmark holds a transaction for 140 seconds, yet reports continuously advancing efficient reads. Either the specification omits an exception, or the benchmark measures a different algorithm.

PostgreSQL sequence allocation does not establish transaction commit order; cached allocations can additionally produce identifiers out of allocation order. See PostgreSQL 19's [CREATE SEQUENCE](https://www.postgresql.org/docs/19/sql-createsequence.html) and [sequence functions](https://www.postgresql.org/docs/19/functions-sequence.html).

Delayed and retrying messages are not the only obstacle: leased work, late commits, aborted allocations, promotion from delays, and concurrent floor advancement also need a defined invariant.

**Replacement:** Do not land [new-7] until a live trial establishes that every committed message remains reachable under those interleavings. Give ready entries an ordering separate from durable message identity. Compare against an indexed ready-state table and an insert-only outbox before introducing a global floor.

### F8 — fault · wrong-fact · `work-model.md:256–267,341,351`

The draft's PostgreSQL resource bounds do not establish request isolation.

- `temp_file_limit` is per PostgreSQL process, not an aggregate role quota. Twelve connections at one-tenth of volume capacity permit an aggregate temporary-file allowance of 120% of capacity. Explicit temporary tables are excluded. [PostgreSQL 19 resource settings](https://www.postgresql.org/docs/19/runtime-config-resource.html).
- Role and database connection limits are approximate, and the instance still has a shared connection ceiling. [CREATE ROLE](https://www.postgresql.org/docs/19/sql-createrole.html), [CREATE DATABASE](https://www.postgresql.org/docs/19/sql-createdatabase.html).
- `transaction_timeout` does not cover prepared transactions, and it first appeared in PostgreSQL 17, so the proposed universal setting cannot apply to the draft's Supabase 15 form. [Client settings](https://www.postgresql.org/docs/19/runtime-config-client.html), [PostgreSQL 17 release notes](https://www.postgresql.org/docs/17/release-17.html).
- Shared WAL exhaustion, disk exhaustion, and instance recovery reach the availability of another database's commits.

**Replacement:** Declare shared PostgreSQL failure domains explicitly. Allocate aggregate connection and storage budgets per instance, accounting for application clients, worker pools, relay connections, migrations, and maintenance. Split instances where independent capacity or availability is required.

The one-machine default can remain shared as an economical placement, not as an isolation guarantee.

### F9 — cost · self-contradiction · `work-model.md:104,234,347`, [new-9]

The proposed one-minute idle polling ceiling does not allow Neon Free to suspend.

Neon's fixed inactivity interval on Free is five minutes. A database queried every minute remains active. At 0.25 CU for a 30-day month it consumes 180 CU-hours, exceeding the 100 CU-hour allowance after about 16.7 days. [Scale to Zero](https://neon.com/docs/introduction/scale-to-zero), [Free plan announcement](https://neon.com/blog/neon-free-plan-1-gb-per-project).

**Replacement:** Treat sustained polling and scale-to-zero compatibility as separate placement constraints. Report their cost and latency at planning; do not recommend a one-minute backoff as a solution.

### F10 — fault · missing-join · `work-model.md:36–46,335`

The growth example does not express hosting only `media`'s PostgreSQL instance.

`SHAPE.md:136` gives `forms` category-level meaning. Decision [450] still refuses hosted PostgreSQL, and `crates/resolver/src/lib.rs:58–61` recognizes only object-storage vendor forms at BASE.

Moved databases also need a cutover protocol for in-flight transfers, receipts, and old generated connection records.

**Replacement:** The instance's resolved form belongs to that instance. A move changes placement and connection records without changing logical queue or message identity. Fence transfer activity during cutover and reconcile pending delivery before retiring the source.

Join this decision to `research/growth.md:251–255` and its [new-13], [new-14], rather than defining a separate move mechanism.

### F11 — reduction · wrong-fact · `work-model.md:315–325,343`

The case for dropping pgmq omits its strongest reusable installation form.

The latest release is indeed `v1.13.2`. Its installation guide explicitly supports a versioned SQL-only installation through the Rust client, including upgrades without extension installation. Its ordinary send functions are independent of pg_partman's partition maintenance. [PGMQ installation at v1.13.2](https://github.com/pgmq/pgmq/blob/v1.13.2/INSTALLATION.md), [SQL source](https://raw.githubusercontent.com/pgmq/pgmq/v1.13.2/pgmq-extension/sql/pgmq.sql).

**Replacement:** Compare versioned SQL-only pgmq with an unpartitioned queue, product-owned transfer receipts, and archive maintenance against the complete replacement schema. Remove pgmq only when measured missing capabilities justify owning its remaining behavior.

Neither the failed partition-maintenance script nor absence of a floor argument alone settles that decision.

### F12 — fault · naive-scope · `work-model.md:271–302,345,349`

Store isolation and events remain narrower than the product's companies require.

- An instance per app/category still couples two independent kept-key requests of the same app.
- Valkey `maxmemory` does not bound all process memory, including replication and persistence overhead. [Valkey eviction documentation](https://valkey.io/topics/lru-cache/).
- `XACKDEL … ACKED` can remove a message after current groups finish, contradicting `SHAPE.md:225` and `:536` for a later consumer replaying retained history. [Valkey XACKDEL](https://valkey.io/commands/xackdel/).
- Matching durable events by name alone cannot distinguish two concurrent workflows or tenants waiting for the same kind of event.
- SeaweedFS's reported maintenance-based quotas are not strict capacity bounds. An app can exceed them before maintenance.

**Replacement:** Derive isolated instances by logical durable request, not merely app/category. A replayable stream retains acknowledged records for its declared retention period and must support a disk-backed form as capacity grows. Durable waits use a correlation identity and explicitly defined event delivery and checkpoint semantics.

## 3. The ten-company test

| Company | Counterexample against the draft |
|---|---|
| Marketplace | Independent restoration can remove an acknowledged payout request. |
| Tenant SaaS | Event-name-only matching omits tenant and workflow identity. |
| AI product | Long-running work and several databases invalidate an inferred completion destination. |
| Ledger | A stale lease can leave a committed posting despite failed completion. |
| Device fleet | At 10,000 entries/s, 200-byte entries require 1.21 TB for seven days before overhead. |
| Media pipeline | The worked example needs a crash-consistent handoff at each processing stage. |
| Analytics | Long snapshots and multiple consumers require distinct readiness and replay contracts. |
| Mobile backend | Push fan-out exceeds a single undifferentiated receiver's capacity and needs defined per-recipient deduplication. |
| Shop | Delayed reservations and retries must survive floor advancement. |
| Developer platform | Webhook destinations require correlation, persistent delivery identity, replay, and tenant-specific limits. |

The media company still works with an outbox/inbox transfer: the API commits its upload record and message, the media destination accepts it durably, and the handler commits its result with completion. The ledger company overturns the draft's stronger claims because acceptance, restoration, and lease fencing must remain consistent even when repeated effects have monetary consequences.

## 4. Independent trials

I executed finite in-memory state models of the proposed protocol. These are logical counterexamples, not PostgreSQL performance measurements.

| Case | Result |
|---|---|
| Receiver commit, crash before source acknowledgment, retry | One accepted message and effect while receipt survives |
| Sender restored after receipt expiry | One original send produces two effects |
| Receiver restored before acceptance after source acknowledgment | No remaining work or effect |
| Restored source reuses numeric identity | Two distinct sends, only the first accepted |
| Two origins submit one key | Two successful local responses, one destination acceptance |
| Expired handler commits after lease replacement | Two committed effects despite fenced completion |
| Eight receivers, three source databases | 24 transfer connections plus up to 32 local pool connections |
| 10,000 stream entries/s at 200 bytes | 1 GiB holds approximately 537 seconds before overhead |

The original research's performance figures remain archival. Its named scratch evidence directory was unavailable at the supplied path.

## 5. What stands

- Sender-transaction enqueue and receiver-transaction completion are the correct local boundaries.
- Separate app databases avoid the shared-schema ORM problems documented in the draft.
- Durable source tables avoid making message survival depend on replication-slot retention. Cloud SQL explicitly deletes logical slots during in-place major upgrades. [Cloud SQL documentation](https://docs.cloud.google.com/sql/docs/postgres/upgrade-major-db-version-inplace).
- Per-request isolation of non-evictable Valkey data is preferable to attempting to derive isolation from an age or entry-count limit.
- Shared caches are reasonable where mutual eviction and shared availability are acceptable.
- Two-phase commit is not the simpler alternative: it needs an external transaction manager, introduces prepared-transaction recovery, and can obstruct vacuum. [PostgreSQL 19 PREPARE TRANSACTION](https://www.postgresql.org/docs/19/sql-prepare-transaction.html).

## 6. Decisions and remaining work

**Do not close open row [182].** Replace its text:

> Resolve the database of transactional enqueue and transactional completion for private and named queues, including multiple database requests in one app, durable cross-database acceptance, keyed-send responses, receiver identity, and restoration of either endpoint.

Amend decisions [19], [109], [122], [129], [153], [277], [282], [283], [287], [291], [301], [303], [306], [313], [326], [371], [376], [450], [484], [498], and [511] only after their corresponding findings are settled.

The integration draft also needs reconciliation: `research/integrations.md:360` still depends on the superseded logical-replication proposal of `queue-model.md` [new-4].

No repository files, generated files, containers, images, or machine settings changed. No production-code breaks apply to this draft review.

**Unverified:**

- PostgreSQL 19 live transfer with process termination between destination commit and source acknowledgment, followed by separate recovery of each database.
- Floor correctness under delayed messages, concurrent sends, leased rows, and late commits, using the draft's section 05.3 benchmark extended with reachability assertions.
- Hosted installation and role settings through `SHOW transaction_timeout`, `SHOW temp_file_limit`, and migration runs against each actual supported vendor form.
- Exact CloudNativePG and SeaweedFS source claims at the cited releases; those tagged source retrievals failed.
- The complete vendor and ORM release matrix was not independently reproduced. The verdict does not depend on it.

