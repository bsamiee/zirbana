# [ANALYTICAL_MOVEMENT]

Facts behind one form for moving a stream's entries into the analytical store at the analytics company's 10,000 a second (`research/coverage.md` section 01.7), with no entry lost and none stored twice past what ClickHouse's insert deduplication drops. The file answers finding F4 of `research/stream-outcomes.md`'s second run, which worked a handler's rate out from settings and ran nothing. Specs were read at `BASE` `a2fe3f0` on 2026-11-25. ClickHouse v26.11.1.2942-stable, newest on that day (`v26.10.13.11` followed it as a patch of an older line), was read in source at its tag and run as image `clickhouse/clickhouse-server:26.11.1.2942` (`sha256:2b0d0d5d…`, Docker Hub alone, since GHCR answered `NAME_UNKNOWN` and Quay refused). Peers were read in source at their newest release: Langfuse v4.86.0, PostHog `master` at `23d454c`, and ClickHouse Kafka Connect v1.7.0. Trials ran on this Mac's Colima guest (4 CPUs, 6 GiB) with other agents' containers beside it and a Mac load average of 16 to 38. One ClickHouse container `zirbana-trial-research-analytical-movement-ch` and one container `zirbana-trial-research-analytical-movement-pg` of the member's image `ghcr.io/bsamiee/zirbana-postgres:19` (`5dc9978190a9`, PostgreSQL 19.0) ran, both removed after. Clients ran on the Mac through Colima's forwarded ports, at a `SELECT 1` round trip of 2.8 ms p50 and 11 ms p99. Scripts and outputs sit under `<scratchpad>/agents/research-analytical-movement/trials/`. Rows of section 06 use `[new-N]`, and this file decides nothing.

## [01]-[CLICKHOUSE]

Settings of v26.11.1.2942 that decide an awaited insert, each a default of the server and read at `src/Core/Settings.cpp` or `src/Storages/MergeTree/MergeTreeSettings.cpp`:

| [INDEX] | [SETTING]                                            | [DEFAULT]             | [SOURCE]                 |
| :-----: | :--------------------------------------------------- | :-------------------- | :----------------------- |
|  [01]   | `async_insert`                                       | On since 26.2         | `Settings.cpp:8808`      |
|  [02]   | `wait_for_async_insert`                              | On                    | `Settings.cpp:8816`      |
|  [03]   | `async_insert_busy_timeout_min_ms`, `_max_ms`        | 50, 200, adaptive     | `Settings.cpp:8836-8845` |
|  [04]   | `deduplicate_insert`                                 | `enable` since 26.2   | `Settings.cpp:2870`      |
|  [05]   | `insert_deduplication_token`                         | Empty, per partition  | `Settings.cpp:9439`      |
|  [06]   | `deduplicate_blocks_in_dependent_materialized_views` | On since 26.2         | `Settings.cpp:6347`      |
|  [07]   | `non_replicated_deduplication_window`                | 0, no deduplication   | `MergeTreeSettings:806`  |
|  [08]   | `replicated_deduplication_window`, `_seconds`        | 10,000 blocks, 1 hour | `MergeTreeSettings:1608` |
|  [09]   | `fsync_after_insert`                                 | Off                   | `MergeTreeSettings:782`  |
|  [10]   | `parts_to_delay_insert`, `parts_to_throw_insert`     | 1,000, 3,000          | `MergeTreeSettings:1216` |

- Row [07] means a table of the `machine` form, one server with no Keeper, keeps every retried block unless its table or the server's `merge_tree` configuration sets a window
- Row [08]'s hour runs from the newest record, not the clock (`MergeTreeSettings.cpp:1629-1643`), so a replay that follows its lost insert is inside it
- Row [09] acknowledges a synchronous insert before its part reaches the disk, so a host crash, though no process kill, can lose an acknowledged block
- `MaterializedPostgreSQL`, table and database, stays `EXPERIMENTAL` (`Settings.cpp:11066`, `:11308`)
- Engines that read a queue are Kafka, NATS, RabbitMQ, and the object storage queues (`src/Storages` at the tag), and none reads a PostgreSQL log; the `PostgreSQL` engine reads a table at query time and keeps no position
- Kafka's engine commits after it writes a whole block unless `kafka_commit_every_batch` (`KafkaSettings.cpp:33`), at least once

Bounds between two requests on one ClickHouse server:
- Memory per user is a firm cap, and a reservation per workload is experimental and leaves merges out
- `max_table_size_bytes_compressed`, new in 26.9, refuses an `INSERT` past a table's cap, and nothing bounds a database's disk
- System logs grow without limit unless each takes a TTL, and every system log's `<ttl>` in the shipped `config.xml` is commented out
- `max_server_memory_usage_to_ram_ratio` defaults to 0.9 of the host's memory, so the server's limit shrinks as other processes grow
- ClickHouse's low-memory guide puts a server at 8 GB at least, a mark cache of about 500 MB, and turns off `asynchronous_metric_log`
- The same guide turns off `metric_log`, `text_log`, and `trace_log`

## [02]-[AWAITED_INSERTS]

`rates.py` inserts 10 s per cell over HTTP keep-alive from one client, as a stream group's one holder would, into a `MergeTree` table (`rates.out`):

| [INDEX] | [ROWS_PER_INSERT] | [DEFAULT_ASYNC_WAIT] | [ASYNC_NO_WAIT] | [SYNC]  | [SYNC_PARTS_PER_S] |
| :-----: | :---------------: | :------------------- | :-------------- | :------ | :----------------- |
|  [01]   |         1         | 17                   | 575             | 77      | 77                 |
|  [02]   |        10         | 160                  | 3,573           | 765     | 77                 |
|  [03]   |        100        | 1,117                | 34,870          | 27,540  | 275                |
|  [04]   |        500        | 7,971                | 315,733         | 120,330 | 241                |

- Values are entries a second; one awaited insert under the default took about one flush, 50 to 100 ms, whatever its size, each becoming a part of its own
- Row [01] confirms F4: a handler awaiting one entry's insert holds 17 a second, a six-hundredth of 10,000
- Row [04] shows a window of 500, `stream-outcomes` decision [new-1]'s `size`, holds 8,000 a second under the default, below the rate, and under `async_insert=0` makes one part per window, 150 to 200 parts a second at the head's windows of 50 to 70 (`stream-outcomes.md` section 07), past ClickHouse's own guidance of large and infrequent inserts
- `lossy.out`: 18,750 rows acknowledged under `wait_for_async_insert=0` in 1 s, then the server killed by `SIGKILL`, kept 16,170, so the one fast awaited form loses up to a flush window of acknowledged rows

## [03]-[DEDUPLICATION]

`dedup.sh` and `dedup-view.sh` insert one block twice (`dedup.out`, `dedup-view.out`):

| [INDEX] | [TABLE]                       | [INSERT]                          | [KEPT]                   |
| :-----: | :---------------------------- | :-------------------------------- | :----------------------- |
|  [01]   | `MergeTree`, default window 0 | Same block, with or without token | Both                     |
|  [02]   | Window 1,000                  | Same block, sync, no token        | One                      |
|  [03]   | Window 1,000                  | Same token, changed content       | First alone              |
|  [04]   | Window 1,000                  | Same token, async with wait       | One                      |
|  [05]   | Window 1,000                  | Same block, async with wait       | One                      |
|  [06]   | View target, window 0         | Source dropped two retries        | Three blocks in the view |
|  [07]   | View target, window 1,000     | Source dropped two retries        | One                      |

- Row [03] makes the token the block's identity: a replay that names the same positions drops whatever its content
- Rows [06] and [07] show each dependent view's target deduplicates by its own window, so every table of the member, view targets included, needs one

## [04]-[PEERS]

How each reads a log into ClickHouse:

| [INDEX] | [PEER]                          | [FORM]                                                                        | [DUPLICATES_OR_LOSS]                      |
| :-----: | :------------------------------ | :---------------------------------------------------------------------------- | :---------------------------------------- |
|  [01]   | PostHog                         | Kafka engine table and a view into `ReplacingMergeTree`, `ver` `_timestamp`   | Duplicates kept until a merge or `FINAL`  |
|  [02]   | Langfuse v4.86.0                | In-process buffer, 1,000 rows or 1 s, `addToQueue` not awaited                | Lost on a crash; dropped after 3 attempts |
|  [03]   | ClickHouse Kafka Connect v1.7.0 | Batch's offsets marked before and after insert in KeeperMap, same batch again | None, by the server's window              |
|  [04]   | ClickHouse Kafka engine         | Block written, then the offset committed                                      | Duplicates after a crash between both     |

- Row [01]: `posthog/clickhouse/kafka_engine.py:76`, `posthog/models/event/sql.py:211-216`, columns `_offset` and `_partition`
- Row [02]: `worker/src/services/ClickhouseWriter/index.ts:543-569` and `:481-497` ("TODO - Add to a dead letter queue in Redis rather than dropping"), defaults at `worker/src/env.ts:204-215`
- Row [03]: `docs/DESIGN.md:54-153` states that identical blocks inside `replicated_deduplication_window` give exactly once, with state `BEFORE` and `AFTER` and `minOffset` and `maxOffset` per partition
- No peer hands a per-entry handler the movement: each is a batch the system forms, and the one with no duplicates fixes each batch's range before its insert

## [05]-[MOVEMENT]

`sink.py` is the movement as the product would run it, in one group of the stream's database: `trial.sink` (`setup.sql`) completes below `want`, reads every entry since the kept position up to 200,000, bounded by `reach` where the position lies at or below it, and commits `reach` durably before the insert is sent; the sink inserts each window as one block with `async_insert=0` and token `events/<group>/<first>-<last>`, at a cadence of 1 s. `paced.sh` sends 10,000 entries a second from four senders of 10 per commit with the mover beside the database, into a table of window 1,000 (`paced.out`, `sink-faults.log`):

| [INDEX] | [RUN]             | [SENT]    | [STORED_ONCE] | [PARTS] | [LAG_P50_P99] | [FAULTS]                                                    |
| :-----: | :---------------- | :-------- | :------------ | :------ | :------------ | :---------------------------------------------------------- |
|  [01]   | 120 s with faults | 1,208,760 | All           | 63      | 1.5 s, 6.8 s  | 12 deaths after insert, 5 `SIGKILL`, ClickHouse killed once |
|  [02]   | 60 s, none        | 600,360   | All           | 57      | 0.64 s, 1.8 s | None                                                        |

- Row [01]'s group read from `'start'` and also took a 20 s run's 201,490 kept entries: 1,410,250 rows held 1,410,250 distinct positions, contiguous, and the server counted 14 dropped blocks since its restart
- Lag is from an entry's send to its row's insert time; row [01]'s p99 holds the trial's lease of 5 s, which a replay waits out
- Each part held about 10,000 rows, one insert a second

## [06]-[RECOMMENDATION]

Moving a stream into the analytical store is a form of the product, run by the mover (`SHAPE.md:584`, decision [562]), and no handler of a consumer writes it. A stream handler keeps `stream-outcomes` section 04's one entry: the only reader that needs batches at this rate is the movement, which section 05 holds at 1 part a second with every entry stored once. A consumer's transforms are ClickHouse views over the moved table, in the app's ClickHouse structure, as PostHog's views over its Kafka table are.

Caveats:
- Exactly once holds by token inside the dedup window: a replay after more than 1,000 newer blocks on a `machine` table (about 16 minutes at one insert a second), or more than an hour of newer records on a replicated one, stores its window again
- Retention dropping entries between a lost insert and its replay changes the window's first position and token, storing the kept rest twice; this happens only to a group already lagging a full `retention`, which `dropped` counts
- Host crashes lose acknowledged blocks unless the member sets `fsync_after_insert`, whose cost at one insert a second was not run
- A replay waits out the group's lease, decision [97]'s 30 s, so lag peaks at a lease after a crash
- The movement's window is the mover's own bound and cadence, a second constant beside `stream-outcomes` decision [new-1]'s `size` of 500, which binds worker reads alone
- Where the request names the moved table changes what a consumer writes, a choice for the owner

Alternatives:

| [INDEX] | [FORM]                                             | [LOSES]                                                                |
| :-----: | :------------------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | Handler of one entry, awaited insert               | Rate: 17 a second                                                      |
|  [02]   | Handler of a window of 500                         | Rate under the default, 8,000; parts under sync, 150 to 200 a second   |
|  [03]   | Handler not waiting (`wait_for_async_insert=0`)    | Acknowledged rows on a server crash: 2,580 of 18,750                   |
|  [04]   | Every handler receives a list                      | A second paradigm in every language for one reader                     |
|  [05]   | `ReplacingMergeTree` and at least once             | Counts exact only under `FINAL` or after a merge                       |
|  [06]   | `MaterializedPostgreSQL` of the log                | Experimental at 26.11, and a replication slot on the stream's database |
|  [07]   | Refreshable view over `postgresql()` with `APPEND` | No group row, so `dropped` and lag are blind; untried                  |

## [07]-[DRAFTED_ROWS]

| [INDEX] | [DECISION]                                                                                                                                                                                                                                                                                                                                                                                                                                         | [AMENDS]                          |
| :-----: | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------- |
| [new-1] | A stream moved into an analytical request is moved by the mover as group `<stream>/<request>`: once a second it reads every entry past the kept position up to 200,000, or exactly to `reach` where the position lies at or below it, commits `reach` durably, inserts the window as one synchronous block with `insert_deduplication_token` `<stream>/<group>/<first>-<last>`, and completes it at its next read; no worker handler moves entries | Decisions [562], [571], [572]     |
| [new-2] | The ClickHouse member sets `non_replicated_deduplication_window` on its server's `merge_tree` configuration, so every table and view target deduplicates a retried block, and leaves `replicated_deduplication_window` at its default under a cluster                                                                                                                                                                                              | `DESIGN.md` section 06.1 row [04] |
| [new-3] | Where an app's `clickhouse()` request or a stream request names the moved table is the owner's, and the table's columns follow the entry's JSON with views in the app's ClickHouse structure                                                                                                                                                                                                                                                       | `coverage.md` 04.1 row [23]       |

## [08]-[UNVERIFIED]

- Unverified: the movement's rate and lag from a machine to a ClickHouse and PostgreSQL in its region over a real network, settled by `trials/paced.sh 120 1 1` run there
- Unverified: `fsync_after_insert`'s cost at one block a second, settled by `paced.sh` with the table setting added
- Unverified: dedup under `ReplicatedMergeTree` with Keeper, read here from source alone, settled by `dedup.sh` against a one-replica Keeper server
- Unverified: how Plausible, Sentry's Snuba, Vector's `clickhouse` sink, the Collector's `clickhouse` exporter, and Cloudflare Queues and Pipelines form their batches, settled by reading each at its newest tag
- Unverified: a refreshable view over `postgresql()` at a period of 1 s, settled by one such view against `setup.sql`'s log under `paced.sh`'s senders
- Unverified: the movement as Rust in the mover through the `clickhouse` crate 0.15.3 of 2026-10-13, settled by the movement's live case
