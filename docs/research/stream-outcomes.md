# [STREAM_OUTCOMES]

Facts behind one form of a stream worker's outcomes: what a handler's completion, retry, failure without retry, timeout, and crash do to its group's kept position, and what the message that opens a stream worker states, so the worker core polls a stream source under `SHAPE.md` section 05.3's promises with replicas. Specs and code were read at `BASE` `f63f0d1`, where `crates/worker/src/postgres.rs` holds no stream poll (`research/behind` report `rebuild-w2-postgres.md` returned it unbuilt for want of this). Peers were read on 2026-11-25 at their newest release from source or their own documentation: nats-server v2.15.3, Apache Kafka 4.4.0, Spring for Apache Kafka v4.1.3, AWS Lambda's event source mapping, Google Pub/Sub, Redpanda Connect v4.119.0, and PgQue v0.3.0-rc.2 through `research/queue-alternatives.md`. Trials ran on this Mac's Colima guest (4 CPUs, 6 GiB) in one container `zirbana-trial-research-stream-outcomes-pg` of the member's pinned image `ghcr.io/bsamiee/zirbana-postgres:19` (`5dc9978190a9`, PostgreSQL 19.0), removed after, with another agent's five containers running on the same guest; no image was pulled. Scripts and outputs sit under `<scratchpad>/agents/research-stream-outcomes/trials/`. Section 07 measured on 2026-11-25 at `BASE` `87590ca` how many entries one group reads at a round trip of 1 ms and 5 ms, in one container `zirbana-trial-research-stream-read-pg` of the same image with the guest's `tc` adding `netem` delay to that container's loopback, removed after with the `sch_netem` module it loaded; its scripts and outputs sit under `<scratchpad>/agents/research-stream-read/trials/`, and sections 04 to 06 and 08 carry its corrections. Drafted rows of section 08 use `[new-N]`, and this file decides nothing.

## [01]-[PEERS]

What each ordered consumer does with one failing entry, and where its delivery count lives:

| [INDEX] | [PEER]                           | [RETRY]                               | [PAST_ATTEMPTS_OR_TERMINAL]                                     | [COUNT_KEPT]                  |
| :-----: | :------------------------------- | :------------------------------------ | :-------------------------------------------------------------- | :---------------------------- |
|  [01]   | NATS JetStream, ordered consumer | Nak redelivers that message           | Advisory, message leaves pending, ack floor moves past it       | Server, per message           |
|  [02]   | Lambda over Kinesis or Kafka     | Whole batch again, shard blocked      | Discards and continues; on-failure destination keeps metadata   | Event source mapping          |
|  [03]   | Kafka Streams 4.4.0              | None of its own                       | `RESUME` skips, `FAIL` stops, DLQ records beside either         | None                          |
|  [04]   | Spring for Apache Kafka v4.1.3   | Seek back to the failed offset        | Recoverer (dead-letter topic), offset committed past it         | Memory of the consumer thread |
|  [05]   | Google Pub/Sub, ordering keys    | Redelivers it and every later message | Dead-letter topic, order not kept for what it forwards          | Server                        |
|  [06]   | Redpanda Connect v4.119.0        | `retry` processor                     | `reject_errored` nacks, `fallback` routes to a dead-letter path | Input's own                   |
|  [07]   | PgQ v3.5.2, PgQue v0.3.0-rc.2    | Event moved out of its batch, later   | `pgque.dead_letter` past its retries                            | Event row (`ev_retry`)        |

- JetStream at its delivery limit calls `notifyDeliveryExceeded`, deletes the message from `pending`, and calls `moveAckFloor` (`server/consumer.go:2449-2475`), and `Term` is an acknowledgment with an advisory (`:3432-3466`): a dead message stays in the stream, named by its sequence
- Lambda states that with default settings "a bad record can block processing on the affected shard for up to one week", splits a failed batch under `BisectBatchOnFunctionError` without spending retries, and with `ReportBatchItemFailures` checkpoints before the lowest failed sequence number (`docs.aws.amazon.com/lambda/latest/dg/kinesis-on-failure-destination.html`, `services-kinesis-batchfailurereporting.html`)
- Kafka Streams names `errors.dead.letter.queue.topic.name` (`StreamsConfig.java:615`) and `ProcessingExceptionHandler.Result` `RESUME` or `FAIL` (`errors/ProcessingExceptionHandler.java:95-97`)
- Spring counts attempts in `Map<Thread, Map<TopicPartition, FailedRecord>>` (`listener/FailedRecordTracker.java:41`), so a process that dies on an entry starts its count again
- Pub/Sub states that a redelivery of one message redelivers every later message of its key, acknowledged ones too, and that order may not hold for messages written to a dead-letter topic (`cloud.google.com/pubsub/docs/ordering`)
- Every peer that keeps order retries in place, then records the entry somewhere and moves on; where the count lives outside the consumer's process, a crash counts as an attempt, and where it lives inside, a crash loops

## [02]-[BASE]

What the work schema and core hold for a stream at `BASE`:

| [INDEX] | [FACT]                                                                         | [SOURCE]                             |
| :-----: | :----------------------------------------------------------------------------- | :----------------------------------- |
|  [01]   | `zirbana.reader` holds `position`, `token`, and `until`, and no delivery count | `crates/worker/src/postgres.sql:102` |
|  [02]   | `claim` takes a group only where no token holds it, so a holder cannot renew   | `postgres.sql:517-529`               |
|  [03]   | `entries` renews the group, and `advance` moves the position and renews none   | `postgres.sql:532-554`               |
|  [04]   | `moved` writes position, time, payload, and headers, dropping the send's id    | `postgres.sql:476-479`               |
|  [05]   | Positions are dense: `head.next` plus a row number, under the head row's lock  | `postgres.sql:475-481`               |
|  [06]   | `dropped` counts entries at or past the slowest group, not entries none read   | `postgres.sql:505-510`               |
|  [07]   | `step`, `sleep`, and `wait` hold a `zirbana.job` row, which no entry has       | `postgres.sql:224-230`               |
|  [08]   | `Open` holds `source`, `timeout`, and `retry`, and no worker name              | `crates/worker/src/decisions.rs:27`  |
|  [09]   | `Source` holds `Memory` and `Postgres { url, name }`, and no group or `from`   | `decisions.rs:44-49`                 |
|  [10]   | `Leases` keys a lease by id with its delivery, renewal, timeout, and shutdown  | `decisions.rs:188-300`               |

- Row [04] leaves a handler no identity that survives a restore of the stream's database: the restore rolls positions back with the group rows, and entries its sources reopen by the high-water take new positions in a new order (`research/work-model.md` section 03.1 row [09]), so a handler deduplicating by position skips an entry that took a reused position
- Row [07] fails every `ctx.step` of a stream handler as `ZW001`, since `zirbana.hold` finds no job by that id

## [03]-[TRIALS]

`setup.sql` installs the schema of `BASE`, homes stream `activity`, and gives 400,000 entries of about 220 bytes their positions through `zirbana.append`; `hand.sql` adds `trial.hand`, the form of section 04; each run is `pgbench -c 1` over the container's Unix socket on a fresh group from `'start'` (`rates.out`, `lapse.out`, `gap.out`):

| [INDEX] | [RUN]                                                         | [ENTRIES_PER_S]           | [WAL_FSYNCS]     |
| :-----: | :------------------------------------------------------------ | :------------------------ | :--------------- |
|  [01]   | `zirbana.advance` per entry                                   | 4,317; 4,776; 6,123       | One per entry    |
|  [02]   | `trial.hand` per entry, `synchronous_commit` on               | 1,876; 3,738; 4,363       | One per entry    |
|  [03]   | `trial.hand` per entry, `set_config('synchronous_commit', …)` | 11,146; 7,751; 10,527     | 76 to 79 in 15 s |
|  [04]   | `entries` of 100 and one `advance` per read                   | 390,487; 289,803; 467,108 | One per read     |

- Row [03] confirms that `set_config('synchronous_commit', 'off', true)` inside a `plpgsql` body holds for its transaction's commit, and its rate passes the log's durable send rate of 6,911 a second (`research/work-model.md` section 05.4 row [01]) where row [02]'s does not
- Row [04] reads with no handler and no delivery count, the ceiling of a batch form
- Every rate is one guest's loopback with another agent's containers beside it; a reader at round trip `r` from its database takes at most one entry per `r` plus about 0.1 ms under rows [01] to [03]
- `lapse.out`: a group claimed for 2 s, read, and advanced at 1 s kept 1 s, the holder's second `claim` answered none, a second claim at 2.5 s took the group while the first holder ran, and the first holder's `advance` then raised `ZW001`; a handler running past one lease (30 s, decision [97]) under a `timeout` of `'2m'` therefore loses its group to a second replica, which reads from the kept position beside it
- `gap.out`: with rows 11 to 19 deleted, `trial.hand` asked for 11 returned 20 with `skipped` 9, and 399,980 positions spanned 399,980, so the first position a read returns past the kept one counts exactly what retention or allocation dropped before the group read it

## [04]-[FORM]

Entries read in windows and handled one at a time, each delivery counted in the group's row before its handler starts, retried in place, and set aside to a dead place by name. The group's row gains `attempt`, deliveries of the entry at `position`, and `reach`, the last position a read returned. `zirbana.hand(stream, group, token, want, lease, size)` completes every entry below `want`, returns up to `size` entries from the first at or past it with the positions skipped below it, and commits with `synchronous_commit` off; its first entry counts from the row (raised where it is the kept entry again, 2 where it lies at or below `reach`, else 1), and every later entry counts 1, since no handler saw it. A holder whose claim finds `position` at or below `reach` asks for one entry at a time until past that `reach`, so a crash is charged to the entry that caused it. `zirbana.renew(stream, group, token, lease, want)` renews and completes below `want`, or with no lease releases; `zirbana.park(stream, group, token, position, cause)` writes the entry dead and moves past it, durably. `size` is the core's constant of 500, Kafka's `max.poll.records` default, and no consumer field:

| [INDEX] | [EVENT]                     | [POSITION]                                   | [ENTRY]                                                       |
| :-----: | :-------------------------- | :------------------------------------------- | :------------------------------------------------------------ |
|  [01]   | Completed                   | Past it at the next `hand`                   | Gone from this group                                          |
|  [02]   | Retry, attempts left        | Held                                         | A window read again from it after the delay, `attempt` raised |
|  [03]   | Retry past `attempts`       | Past it                                      | Dead, cause `attempts`                                        |
|  [04]   | Failed without retry        | Past it                                      | Dead, cause `failed`                                          |
|  [05]   | Timeout                     | Held; renewal stops, group lapses in a lease | Handed alone by the next holder, `attempt` raised             |
|  [06]   | Crash                       | Held; group lapses within a lease            | Same, every entry to `reach` handed alone                     |
|  [07]   | Shutdown past grace         | Held; group released at once                 | Same                                                          |
|  [08]   | Entries dropped before read | Moves to the first kept entry                | Counted for the group by `skipped`, its `dropped` metric      |

- Order holds for the one holder: no handler starts an entry while an earlier one waits, and a retry's delay, bounded by `cap` where the handler states none, holds the group for its length, which the group's lag shows
- Dead entries are `zirbana.job` rows of the stream's `zirbana.queue` row in the stream's database, `state` `dead`, its message and headers the entry's with `dead`, `group`, and `position` added, kept for the stream's `retention` by `zirbana.sweep` as it keeps any queue's dead work; `zirbana.lease` refuses a stream (`postgres.sql:202`), so no queue worker takes it, and redrive stays planned (`SHAPE.md:541`)
- `attempt` counts deliveries the group's row recorded, so an entry that kills its process reaches its dead place after `attempts` crashes, where Spring's count in memory loops (section 01); section 07's outcome trial ran that path under windows
- A crash inside a window replays every entry from `position` to `reach` alone, at most `size` round trips, and entries completed since the last `renew` run again, as delivery at least once allows
- Host crashes of the stream's instance can lose up to three `wal_writer_delay` of `hand` commits (600 ms, `research/work-model.md` section 05.4 row [03]), which replays completed entries and never skips one; `park` commits durably, since its loss would hand a dead entry again
- Core tasks per worker (decision [639]) renew the group while a handler runs, and stop at its `timeout` as it does a queue lease, so a timed-out handler can still run for one lease, fenced: its completion's `hand` raises `ZW001` and changes nothing
- Stream envelopes hold `id` as `md5("<send id>/<group>")` read as a uuid, the send's id kept in the log, `delivery` the group's token, `attempt`, `enqueued` the entry's time, its headers, and its payload; `ctx.key(name)` is then `md5(<id>/key:<name>)` as for a job, distinct per group, so idempotent effects of separate groups of one entry never meet
- Stream handler contexts hold `id`, `delivery`, `attempt`, and `key`, and no `step`, `sleep`, or `wait`: a suspension would hold the group for its length, and durable work a stream starts is a `send` to a queue
- Effects reach the handler's own database outside the position's transaction, since the log sits in a database of its own (decision [572]): delivery is at least once, and a handler deduplicates by `ctx.id` in its own transaction

## [05]-[OPENING]

Opening message of a stream worker, each field the core reads, an absent `from` taking decision [315]'s `'start'` as decision [535] takes every absent field:

```json
{ "name": "feed", "source": { "stream": { "store": "postgres", "url": "<url>", "name": "activity", "app": "api", "from": "start" } }, "timeout": "2m", "retry": { "attempts": 5, "cap": "5m" } }
```

- `name` is the worker's own (`worker('feed', …)`), which every binding holds, and the group is `<app>/<name>`, the form the live case already writes (`live-tests/tests/postgres_store_keeps_its_work.rs:708`)
- `source` takes the form `crates/worker/src/decisions.rs:1-4` states for every message: `"memory"`, `{ "queue": <link> }`, and `{ "stream": <link with from> }`, so a stream is told from a queue by its form and a schedule takes `{ "schedule": … }` beside them
- `app` enters a stream's link and its record as `APP`, the reading app's name the engine writes, and a program with no backend states it in its link; the group then needs nothing the process environment holds
- No batch enters the message or a consumer word: the window's `size` is the core's, and a handler takes one entry at a time

## [06]-[ALTERNATIVES]

| [INDEX] | [FORM]                                                 | [LOSES]                                                                                     |
| :-----: | :----------------------------------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | Batch read, position committed per batch               | A crash charges the batch's first entry, so a poison entry hides until a split mode bisects |
|  [02]   | Delivery count in the core's memory                    | A process that dies on an entry repeats it forever, the group stalled                       |
|  [03]   | Retry later out of order (PgQ, PgQue)                  | Order for the one reader, which decision [312]'s reason keeps                               |
|  [04]   | Halt the group at a failure, no dead place             | Every later entry until a person acts                                                       |
|  [05]   | Position in the handler's database, in its transaction | One lease and log across two databases; no home for an app with no PostgreSQL               |
|  [06]   | `hand` with synchronous commit                         | Rate: 1,876 to 4,363 a second, below the log's durable send rate                            |
|  [07]   | Group's app as `session_user` of the stream's database | A new role (a move by `import`, a rotation) restarts every group at `from`                  |
|  [08]   | Group's app from `OTEL_SERVICE_NAME`                   | A container's `env` replaces it (decision [580]), and a program with no backend has none    |
|  [09]   | One `hand` per entry                                   | Rate: 150 to 610 a second at a round trip of 1 to 5 ms (section 07)                         |
|  [10]   | Window read, then each entry's count pipelined         | Rate bound by the server's commits; a count still unsent when its handler starts            |
|  [11]   | Window `size` stated by a consumer                     | Second mode, where reads at the head size themselves (section 07)                           |

- Row [01] loses its fault to `reach`: section 04's window replays alone to the `reach` a lapsed holder left, Lambda's bisection done by the core with no mode
- Row [10] measured 5,205 to 15,189 a second across both round trips, and `sqlx-postgres` 0.9.1, the core's client (decision [639]), holds no pipeline mode in its source
- Row [05] gives effects exactly once in the handler's database and moves the log's unread count across databases the mover reads, an amendment of decision [572] no company of `research/coverage.md` section 01 needs in its first year

## [07]-[READ_AT_DISTANCE]

`trials/setup.sql` installs the schema of `BASE` with 1,000,000 entries, `trial.hand` per entry and `trial.take` as section 04's `hand` with `size`; `run.sh` reads each form for 10 s, or 400,000 entries, over TCP to the container's loopback at MTU 1500, a fresh group from `'start'` returning every payload, two rounds per delay (`rates-net.out`). This Mac ran other agents' builds at a load average of 46 to 61 throughout, so the measured `select 1` round trip spread around each target:

| [INDEX] | [FORM]                       | [RTT_0_7_TO_1_6_MS] | [RTT_5_0_TO_8_2_MS] |
| :-----: | :--------------------------- | :------------------ | :------------------ |
|  [01]   | `hand` per entry             | 320; 610            | 153; 181            |
|  [02]   | Window of 10                 | 2,928; 6,280        | 1,561; 1,708        |
|  [03]   | Window of 100                | 37,205; 60,146      | 11,120; 16,078      |
|  [04]   | Window of 500                | 225,040; 439,735    | 55,211; 66,417      |
|  [05]   | Window of 1,000              | 135,235; 647,089    | 95,921; 133,153     |
|  [06]   | Pipeline of 100 `hand` calls | 12,422; 15,189      | 5,205; 7,706        |

- Values are entries a second; one read takes one round trip and about 2.5 µs an entry at the server, so a group reads at most `size / (rtt + server time)`
- One entry per round trip holds at most 1,000 a second at 1 ms and 200 at 5 ms, a hundredth and a fiftieth of the analytics company's 10,000 (`research/coverage.md` section 01.7)
- Windows of 500 hold 22 to 44 times that rate at 1 ms and 5.5 to 6.6 times it at 5 ms, the catch-up a group needs after a stop

`paced.sh` sends 10,000 entries a second from four senders of 10 per commit and runs the mover beside the database over its Unix socket, while one group from `'end'` reads windows of at most 500 over the delayed loopback for 30 s (`paced.out`):

| [INDEX] | [RTT]  | [SENT_PER_S] | [READ]      | [PER_READ_P50_P99] | [LAG_P50_P99_MAX]     |
| :-----: | :----- | :----------- | :---------- | :----------------- | :-------------------- |
|  [01]   | 5.1 ms | 9,533        | All 286,100 | 70, 340            | 12 ms, 100 ms, 450 ms |
|  [02]   | 0.8 ms | 10,052       | All 301,760 | 50, 378            | 9 ms, 75 ms, 339 ms   |

- Lag is from an entry's send to the read that returned it, the mover's batches included
- At the head a window holds what arrived during one read, 10,000 times the cycle, so `size` binds only in catch-up and no consumer states it

`outcomes.sql` ran each outcome under windows with leases of 1 s (`outcomes.out`):

| [INDEX] | [CASE]                                          | [RESULT]                                                         |
| :-----: | :---------------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Window of 100 from 0                            | Entries 0 to 99, each counted 1, `reach` 99                      |
|  [02]   | Crash on entry 5, lease lapsed                  | Next holder found `position` 0, `reach` 99; 0 to 5 alone, each 2 |
|  [03]   | Entry 5 crashing on each delivery               | Counted 3, 4, 5, then 6, past `attempts` 5, for the core to park |
|  [04]   | Past 5, still at or below `reach`               | 6 to 99 alone, then a window of 100 from 100, first counted 1    |
|  [05]   | Retry of 103 inside that window, then once more | Window from 103, 103 counted 2 then 3, later entries 1           |
|  [06]   | Positions 210 to 219 dropped before the read    | First entry 220, `skipped` 10                                    |

Peers at their newest release read in windows, and the ones that keep a count apart from the reader keep it per range or per redelivery:

| [INDEX] | [PEER]                         | [READ]                                     | [COUNT]                                                     |
| :-----: | :----------------------------- | :----------------------------------------- | :---------------------------------------------------------- |
|  [01]   | Kafka consumer 4.4.0           | `max.poll.records` 500                     | None (`ConsumerConfig.java:100`)                            |
|  [02]   | Kafka share groups 4.4.0       | Records acquired by offset range           | One per range (`PersisterStateBatch.java:28-34`), limit 5   |
|  [03]   | NATS JetStream v2.15.3         | `max_ack_pending` 1000 by default          | `rdc`, per redelivered sequence (`server/consumer.go:494`)  |
|  [04]   | Lambda over Kinesis            | `BatchSize` 100 by default, 10,000 at most | Per batch, split by `BisectBatchOnFunctionError`            |
|  [05]   | Spring for Apache Kafka v4.1.3 | Poll's records                             | Memory; `SeekUtils.doSeeks` reads again from the failed one |

- Kafka's share limit is `group.share.delivery.count.limit` 5 (`ShareGroupConfig.java:49`), and share groups keep no order
- JetStream hands redeliveries before new messages (`server/consumer.go:5142-5143`), but every message within `max_ack_pending` went out already, so a retry in place with order needs a `max_ack_pending` of 1, one message per round trip
- Section 04's window is Kafka's poll with Spring's seek on retry, with JetStream's count kept in the server and only where an entry diverges

Analytics company's handler meets a limit no read form lifts: ClickHouse v26.11.1.2942-stable sets `async_insert` and `wait_for_async_insert` on (`src/Core/Settings.cpp:8808`, `:8816`) with an adaptive flush of 50 to 200 ms (`:8836-8844`), so a handler that inserts its one entry and waits for that insert completes at most 20 entries a second.

## [08]-[DRAFTED_ROWS]

| [INDEX] | [DECISION]                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | [AMENDS]                                    |
| :-----: | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------ |
| [new-1] | A stream worker reads windows and handles one entry at a time: `zirbana.hand(stream, group, token, want, lease, size)` completes every entry below `want`, returns up to `size` entries from the first at or past it, counts that first entry's delivery in the group's `attempt` and every later one as 1, keeps the last position returned as `reach`, renews the group, and commits with `synchronous_commit` off; a holder whose claim finds `position` at or below `reach` reads one entry at a time until past it; `size` is the core's 500; `zirbana.renew(stream, group, token, lease, want)` renews and completes below `want`, or releases; `entries` and `advance` leave | Decisions [572], [305] for a stream         |
| [new-2] | A stream entry's retry holds the group's position and reads a window from that entry again after the stated delay or decision [96]'s backoff; a failure without retry, or a retry past `attempts`, writes it by `zirbana.park` as a dead job of the stream in the stream's database, naming its group, position, and cause, kept for the stream's `retention`, and moves past it; a timeout, a crash, and a shutdown past grace count one attempt, and the next holder hands each entry to `reach` alone once the group's lease lapses or is released                                                                                                                               | Decisions [95], [96], [128]                 |
| [new-3] | A stream envelope's id is `md5("<send id>/<group>")` as a uuid, the log keeping each send's id, its delivery the group's token, and its time the entry's; a stream handler's context holds `id`, `delivery`, `attempt`, and `key`, and no `step`, `sleep`, or `wait`                                                                                                                                                                                                                                                                                                                                                                                                                | Replaces decision [314]; amends [640]       |
| [new-4] | A stream worker opens with `name` and `source` `{ "stream": { "store", "url", "name", "app", "from" } }`, its group `<app>/<name>`; `source` is `"memory"`, `{ "queue": <link> }`, or `{ "stream": … }`; a stream's record and link add `APP`, the reading app's name                                                                                                                                                                                                                                                                                                                                                                                                               | Decisions [535], [564], [333], [499], [498] |
| [new-5] | Positions a group's read skips, dropped by retention or allocation before it read them, count in that group's `dropped` metric at the read that meets the gap                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | Decision [574]                              |

## [09]-[UNVERIFIED]

- Unverified: `hand`'s rate from a machine to a hosted PostgreSQL in its region over a real network, where section 07 delayed one loaded guest's loopback, settled by `trials/run.sh 0` run there against that server
- Unverified: `hand` and `park` as Rust in the core beside a handler, rather than `pgbench`, settled by the stream poll's live case
- Unverified: the per-group gap count against decision [574]'s drop under reading, settled by `live-tests` case `stream-trim` read through `hand`
- Unverified: the binding's poll per entry at 10,000 a second in each language, settled by the stream poll's live case under `paced.sh`'s senders
- Unverified: a ClickHouse handler's rate of one entry per awaited insert, settled by a handler inserting through `clickhouse` with `wait_for_async_insert` on
