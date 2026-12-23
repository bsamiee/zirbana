# [JOBS_AND_STREAMS]

Queues lease jobs to workers. Streams retain records for independent consumer groups. Schedules create identifiable occurrences. Workers and stores own work state independently of process supervisors.

[Jobs package](../../crates/messaging/jobs/README.md) operations cover the Rust worker, memory and PostgreSQL stores, transactional steps, streams, schedules and outbox relay. Current deployment groups an outbox relay's databases on one machine. Cross-machine relays, hosted and device brokers, and other workflow libraries follow the target contract below.

## [01]-[OWNERSHIP]

Unnamed queues belong to their app. A named queue has one app declaring `receive(queue)` and any number of sending apps. If the receiver declares more than one PostgreSQL request, it sets `database`. Senders in that case set `from` independently. When the receiver has no database, PostgreSQL work gets its own. A stream owns its history and can specify a publishing database. Senders, receivers and relays use distinct roles.

Send in the same transaction as the app writes. If the destination has another store, the same transaction records an outbox entry and a relay delivers it later. A send without an app transaction uses the selected store's own acceptance semantics. Native brokers cannot participate in the app database commit. The relay records a scope-qualified source and delivery identity that remains stable across retries. The receiving side keeps the receipt until a source restore can no longer replay it. The same identity with different content requires reconciliation.

## [02]-[DELIVERY]

Leases name job, attempt, token and a deadline measured by the lease owner. Workers lease against free slots, renew outstanding work and report settlement per delivery. Only the active token can settle an attempt. Retry, failure and dead lettering retain the cause and identity for inspection or replay.

- Apply job priority and `perGroup` concurrency and rate limits while keeping unrelated groups eligible
- Define when deduplication stops suppressing a pending job's duplicates
- Commit effects with completion when the handler and job share one transactional store
- Give external calls stable per-step idempotency keys and keep native receipts. Lost replies without a repeat guarantee remain unresolved
- Stop leasing on shutdown, renew held work within the grace period and cancel or release unfinished attempts for redelivery
- Wake PostgreSQL workers and relays through direct notifications. Pooled workers poll at the declared interval and report next due time and lag

| [INDEX] | [QUEUE_SUPPLIER]  | [NATIVE_BOUNDARY]                                              |
| :-----: | :---------------- | :------------------------------------------------------------- |
|  [01]   | PostgreSQL        | Transaction at the home database                               |
|  [02]   | NATS JetStream    | Durable consumer, acknowledgement and redelivery               |
|  [03]   | Amazon SQS        | Visibility timeout and mode-specific ordering or deduplication |
|  [04]   | Google Pub/Sub    | Subscription, acknowledgement deadline and ordering choice     |
|  [05]   | Azure Service Bus | Queue or subscription locks, sessions and tier limits          |
|  [06]   | Cloudflare Queues | Queue, consumer and provider retry and delay limits            |

Drivers report effective payload, delay, retention, visibility, ordering and concurrency. Use the outbox for delays beyond broker support and a durable inbox for deduplication beyond the native window. Broker receipts record acceptance. Workers settle handler completion separately. [Amazon SQS outage recovery](https://docs.aws.amazon.com/AWSSimpleQueueService/latest/SQSDeveloperGuide/designing-for-outage-recovery-scenarios.html)

## [03]-[WORKFLOWS_AND_SCHEDULES]

Workflows store steps, results and signals durably even when a broker delivers their messages. Replay returns completed results and reports divergent steps. Transactional steps commit app writes with results. Sleep or signal waits record when and how to resume and release the worker slot. Child workflows take stable identities from the parent call. Retain compatible workers for unfinished runs or explicitly move them to a version compatible with recorded steps.

Scheduled tasks start app workloads. Queue schedules enqueue jobs. Both use schedule and due time to identify an occurrence across schedulers. Five-field cron expressions use UTC unless they name an IANA time zone. State daylight-saving, overlap and missed-run policy. Missed jobs default to the newest occurrence, with options to skip or send every missed occurrence.

## [04]-[STREAMS]

PostgreSQL, NATS JetStream, Kafka and its hosted suppliers, Kinesis and Event Hubs provide different partition, retention and ordering controls. A stream declares ordering by key, retention and any byte limit. A consumer position includes source generation and partition or native cursor. A new consumer group starts at the oldest retained position unless it requests the end or a position. Same-key work preserves order across replicas. A stalled record holds back the appropriate ordering scope through retries, then follows its failure policy.

PostgreSQL partitions can age or size out as units. Durable consumer positions, dead letters and source retention are independent. If retention outruns a consumer, report the missing span. Resume at an explicitly chosen available position or rebuild from an authoritative source. `changes(db)` inherits the snapshot, commit and replication-slot semantics of [PostgreSQL](postgresql.md).

## [05]-[DEVICE_BROKERS]

`mqtt()` declares topic patterns and permissions and can feed a stream from a subscriber. Mosquitto and clustered self-hosted brokers, AWS IoT Core, Azure Event Grid and HiveMQ Cloud expose different limits for QoS, sessions, retained messages, TLS identity and topic filters. Bind each device's topic rights to its authenticated identity. Confirm the application's durable stream append under its subscriber policy. MQTT delivery acknowledgements alone describe the broker link. [AWS IoT MQTT](https://docs.aws.amazon.com/iot/latest/developerguide/mqtt.html)

## [06]-[MOVEMENT_AND_RETIREMENT]

Creating a queue supplies sender and receiver access and the selected store policy. Limit changes affect subsequent leases. Operators can pause, inspect, cancel, replay dead letters or seek eligible stream groups. A move pauses leasing, settles or records held attempts, fences writers and carries outbox entries, receipts, delays, workflow steps, dead letters and stream positions to the target. Resume after the target can account for the final position. Keep source generations through their recovery windows. A restored sender or receiver can replay committed work, so reconcile both sides' receipts before dispatch. Removal stops new sends and drains or retains work according to its policy.
