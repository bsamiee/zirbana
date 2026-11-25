BASE: `34246785b3b96904872c7e835ec899b0538793d2`

# [SECOND_ROUND]-[WORK_TOOLS]

**Verdict: `fix`.** The inventory is useful, particularly its transactional-enqueue comparisons and PostgreSQL measurements. Its arrangement comparison is not yet sufficient to select a work engine. It treats capabilities that coexist in a product's catalog as capabilities that coexist in one configuration, and measures a destructive queue as a replayable stream.

The PostgreSQL-native arrangement remains the strongest candidate for transactional work. Neither its complete implementation nor its superiority over an existing SQL workflow engine has been established.

## [01]-[FINDINGS]

### F1 — `fault`, `missing-join` — A transactional send does not imply transactional delivery

`work-tools.md:328-334`; `work-model.md:133-140,333-339`

The statement that every PostgreSQL arrangement keeps sends in the sender's transaction contradicts the preceding Hatchet and Temporal rows, and conceals DBOS's restriction to its system database.

DBOS 3.7.0's [`enqueue_in_transaction`](https://github.com/dbos-inc/dbos-transact-py/blob/3.7.0/dbos/_client.py) requires a connection to that database. Sharing a PostgreSQL server does not suffice.

The companion work model's receiver-drained outbox improves this arrangement but leaves two independent commits:

- Deleting at the sender before inserting at the receiver loses the message if the receiver fails.
- Inserting first leaves two copies if deletion fails.
- Restoring the receiver to before the transfer loses the message even though the sender's original business transaction remains committed.

The proposed one-day origin-deduplication period also permits duplication when an older sender backup is restored.

**Replacement for line 334:**

> Transactional enqueue holds only when the work record is written through the transaction that changes the application data. A transfer to another database or broker is a durable outbox operation: destination persistence precedes source removal, transfers have stable origin identities, and independently restorable databases require a defined reconciliation contract.

The SQL arrangement is preferable to making every consumer maintain an outbox. It does not remove the outbox's distributed correctness obligations.

### F2 — `fault`, `self-contradiction` — The measured stream cannot replay its history

`work-tools.md:311-319`; `SHAPE.md:225,536,545`; decisions [313], [470]

The Valkey trial's 1.36 MB working dataset measures entries that disappear after the sole consumer acknowledges them. It cannot demonstrate the memory requirements of a seven-day replayable log.

Valkey 9.2.0's [`XACKDEL`](https://valkey.io/commands/xackdel/) removes an acknowledged entry when no existing group needs it. A subsequently created group starting at the beginning cannot retrieve that entry.

At the trial's sustained rates:

| Rate | Entries over seven days | Payload alone at 30 bytes |
|---:|---:|---:|
| 2,000/s | 1.21 billion | 36.29 GB |
| 5,000/s | 3.02 billion | 90.72 GB |

Neither fits the tested 1 GB memory limit. Actual requirements include headers, indexes, and allocation overhead.

**Change:** Rename section 12.4's test to *Destructive stream-backed queue*. Repeat it with retained entries, two existing groups operating at different rates, and a third group created after acknowledged history has accumulated.

The easier correction is ordinary `XACK` with retention-based trimming. The stronger alternative is a disk-backed broker whose log retention and consumer positions are independent.

### F3 — `fault`, `wrong-fact` — NATS does not supply the required lease fence

`work-tools.md:119-121,336`; decision [129]

NATS 2.15.3's [`processAckMsgLocked`](https://github.com/nats-io/nats-server/blob/v2.15.3/server/consumer.go) removes pending state by stream sequence without requiring that the acknowledging delivery is the current attempt. Its progress update similarly identifies the pending message by stream sequence.

That differs from [129], under which an obsolete attempt must change nothing.

NATS's priority groups also distribute deliveries among clients; they do not establish ordered business-key groups. Its [priority-group documentation](https://docs.nats.io/learn/jetstream/priority-groups) expressly describes pinned clients and prioritized requests.

**Replacement for line 336:**

> JetStream supplies durable delivery, acknowledgement, delayed retry, and consumer positions. Attempt fencing, dead-message transfer, message-key ordering, and transactional enqueue require separate examination. WorkQueue retention and replayable-log retention are different configurations.

The broker remains a candidate for streams and nontransactional work, not a verified replacement for the current queue contract.

### F4 — `fault`, `missing-join` — Webhook verification is not durable acceptance

`work-tools.md:148-168,327-328`; BRIEF decision [72]

The webhook table measures verification and a deduplication window but omits the transaction boundary between HTTP acceptance and durable work.

[Stripe](https://docs.stripe.com/webhooks) retries live deliveries for three days and permits manual redelivery for up to thirty days. Trigger.dev's reported six-hour deduplication is therefore not sufficient to identify every repeated Stripe delivery. Stripe also does not guarantee event ordering.

The draft mentions seven companies needing outbound webhooks but stops at saying which products send them. [Svix's delivery documentation](https://docs.svix.com/retries) establishes endpoint-specific retries, failure handling, endpoint disabling, and replay as separate capabilities.

**Change:** Add comparison rows for:

- Provider endpoint registration, verification, event identity, and durable acceptance before an HTTP success response.
- Outbound destination subscriptions, signing, stable delivery identity, independent retries, recovery, and replay.

Use a dedicated integration process with a durable inbox or outbox rather than making each application's ordinary worker process independently listen for external HTTP requests.

### F5 — `depth`, `naive-scope` — Own durable execution is priced as a schema rather than an execution model

`work-tools.md:84-108,328`; `work-model.md:345,382`

The own-core arrangement counts checkpoints, waits, and events, but leaves the semantics that make those records useful undecided.

Absurd 0.5.1's [`await_event` and `emit_event`](https://github.com/earendil-works/absurd/blob/0.5.1/sql/absurd.sql) implement a durable first-emission-wins event keyed within a queue and coordinate already registered and future waiters. That is deeper than merely storing a message named `signed`.

Two simultaneous uploads must not resume each other's signature wait.

Temporal additionally supplies [deployment versioning and history management](https://docs.temporal.io/best-practices/worker). Its [activity contract](https://docs.temporal.io/activity-definition) distinguishes replay of recorded results from retrying an effect that succeeded before its completion was recorded.

**Change:** Compare the SQL arrangement and existing engines on correlated waits, early events, timeouts, child execution, cancellation, external-effect idempotency, deployment compatibility, history retention, and operator intervention.

Absurd is the strongest existing SQL alternative. Extend or integrate its schema only where a demonstrated difference from the required contract prevents direct use; its existence does not justify rebuilding every primitive.

### F6 — `fault`, `omitted-caveat` — Hosted capabilities are not necessarily composable

`work-tools.md:97-101,140,331`

Two concrete counterexamples:

- Amazon SQS provides FIFO deduplication but [does not allow individual message delays on FIFO queues](https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/sqs-message-timers.html).
- DBOS 3.7.0's [`register_queue`](https://github.com/dbos-inc/dbos-transact-py/blob/3.7.0/dbos/_client.py) documents that partitioned queues do not support deduplication. Its transactional enqueue also refuses the `return-existing` duplication policy.

A consumer using both `key` and `delay`, or combining deduplication with per-customer concurrency, cannot select these native mechanisms merely by changing its environment.

**Change:** Replace independent yes/no capability cells with combinations that a single configured request can actually honor. Mark each missing combination with the exact additional mechanism required of the core.

This changes the hosted-form comparison against BRIEF decision [70].

### F7 — `fault`, `wrong-fact` — Cron scheduling and unique slot delivery are different promises

`work-tools.md:48,62,98,115`; `SHAPE.md:537`

Leadership demonstrates that one process schedules work; it does not establish resilience against a crash between recording a slot and creating its message.

NATS 2.15.3's [`parseMsgSchedule`](https://github.com/nats-io/nats-server/blob/v2.15.3/server/scheduler.go) explicitly skips ahead when several occurrences elapsed during downtime.

**Change:** Separate cron parsing, deduplication of a nominal slot, atomic slot-and-message creation, and recovery of missed slots.

Retain the core's atomic slot-row arrangement if the intended contract is durable unique slots. A native scheduler only substitutes for it where its documented recovery behavior matches.

### F8 — `fault`, `omitted-caveat` — The benchmarks support narrower conclusions than the comparison states

`work-tools.md:206,262-307,319`

The paced `own` row reports 4,506 sends per second, 279,096 completions, and a 60-second duration. That duration implies 270,360 sends, fewer than the completions. Different measurement windows or initial contents could explain the difference, but neither is stated.

Further:

- A 50 ms idle sleep is not an upper bound on queue waiting time. Section 12.3 reports p99 waits above thirty seconds.
- PostgreSQL's synchronous commit and Valkey's asynchronous AOF are not equivalent durability configurations.
- Valkey 9.2.0's [`flushAppendOnlyFile`](https://github.com/valkey-io/valkey/blob/9.2.0/src/aof.c) permits postponing an AOF write while an earlier synchronization remains outstanding. One second is not an unconditional crash-loss bound.
- PostgreSQL's [`TRUNCATE`](https://www.postgresql.org/docs/19/sql-truncate.html) takes an exclusive table lock. Rotation avoids vacuuming the discarded rows but does not establish uninterrupted operation under held transactions.

**Change:** Record exact elapsed times, initial and final counts, unsuccessful sends, persistence settings, and peak memory during each run. Measure equal durability classes separately from maximum-throughput configurations.

## [02]-[COMPANIES]

The arrangement must survive each company's distinctive use of work, not merely the existence of a queue.

| Company | Case that distinguishes the arrangements |
|---|---|
| Marketplace | Payment acceptance, payout scheduling, account-scoped limits |
| Tenant SaaS | Regional isolation and independent database restores |
| AI product | Long-running steps, checkpoint storage, deployment changes |
| Ledger | Atomic enqueue and external-effect reconciliation |
| Device fleet | Sustained retained-log throughput and disconnected consumers |
| Media pipeline | Correlated waits, GPU workers, delayed retry |
| Analytics product | Independent group positions and historical replay |
| Mobile backend | Push fan-out and per-provider throttling |
| Shop | Inventory transactions, payment events, flash-sale backlog |
| Developer platform | Destination-specific webhook signing, delivery, and recovery |

**Worked company.** The media example in `work-model.md` can keep an upload and its initiation of background work in one application transaction. The media receiver moves the work into its own database and resumes the appropriate processing run. Moving that receiver to another machine or hosted PostgreSQL need not change the upload application's code, provided the transfer and event-correlation contracts hold.

**Counterexample.** The device fleet does not start from predominantly transactional jobs. Its retained event history may exceed a small machine's available memory while multiple downstream groups lag independently. The measured destructive Valkey arrangement cannot substitute for that log. A disk-backed stream form is needed without requiring applications to change their worker interface.

No new consumer word is required for an outbox, forwarder, or generated connection address. A workflow's business correlation identity is not redundant with infrastructure identity and cannot generally be derived from the definition.

## [03]-[TRIALS]

Fresh read-only calculations and state-model checks ran with `python3 -c`, exit status 0.

- Paced benchmark reconciliation found a difference of 8,736 messages in the `own` 4,506/s row.
- Seven-day retention calculation produced 36.29 GB and 90.72 GB of payload at the two tested stream rates.
- The transfer model produced zero copies when the source is deleted first and two copies when the destination is committed first.
- Restoring the receiver to its pre-transfer state produced neither a remaining message nor its database effect, while restoring the sender after origin-deduplication expiry admitted the original message again.

These are arithmetic and state-transition checks, not live measurements of PostgreSQL, Valkey, or NATS.

## [04]-[STANDING]

What stands:

- Work recorded within the application's own database is the strongest starting point for transactional enqueue.
- The held-snapshot results warrant investigating floor-based reads and separated delayed work.
- Existing durable engines offer meaningful capabilities beyond a job queue.
- A single cross-language worker surface remains preferable to exposing a different vendor programming model per language.

Alternatives rejected as complete solutions:

- Temporal alone requires a separate durable service and cannot join the sender's ordinary PostgreSQL transaction directly.
- DBOS alone has system-database and capability-combination constraints.
- A broker alone requires transactional forwarding and additional contract work.
- One shared PostgreSQL database simplifies transactions but imposes shared failure, migration, and restore boundaries.

No files, generated surfaces, or code were changed. No images were pulled or removed. Breaks before and after are inapplicable to this draft review.

## [05]-[DECISIONS_AND_OPEN_ROWS]

Amendments for the directing session:

- **Decisions [313], [470]:** Stream acknowledgement advances the consumer's kept position without deleting entries that remain inside the declared retention period.
- **Decision [129]:** Preserve attempt fencing when assessing every alternative store.
- **Open row [193]:** Keep open. Add transactional transfer and recovery, durable workflow execution and deployment compatibility, and inbound/outbound integration lifecycle to the background-work phase's required inventory and trials.

The conflicting spec lines are `SHAPE.md:225,536,545,550-551`. The last two also conflict with BRIEF's decisions [69] and [72], as the draft correctly identifies.

## [06]-[UNVERIFIED]

- Original benchmark scripts and complete output were unavailable at the cited scratch path. Re-run section 12 with its original pinned images and record exact durations, counts, and memory.
- Run the two-database move with process failure at each commit boundary, followed by independent sender and receiver restores.
- Run the Valkey retention comparison using `XACK`, existing and newly created consumer groups, and the same offered workloads.
- Run the NATS expiry and renewal contract against 2.15.3.
- Verify the remaining release, licensing, hosted pricing, and SDK inventory rows individually. The primary-source checks in this report do not constitute revalidation of every catalog cell.

The workspace was read-only, so the report is delivered here in full rather than written to the scratch directory.

