# [TIME_SERIES]

Time series category: what a device fleet's readings and every other series of an app take, the member serving them, and why no store apart serves them.

## [01]-[CATEGORY]

Time series is a category ClickHouse fills inside the requesting app's analytical database:
- `clickhouse({ structure, streams })` holds it, and its share is a table of that database, ordered by series and time
- Its properties are its database's, since queries and inserts reach the table through that database's `ENDPOINT`
- Readings that arrive on long-lived connections, as a device fleet's, enter a `stream()` of their app
- Mover moves each entry of that stream into the table once, by position
- Readings an app writes itself enter by its own inserts over HTTP

Its interface is SQL of ClickHouse over a `MergeTree` table its structure folder states:
- `ORDER BY (<series key>, <time>)` keeps each series' readings together, so a range read of one series reads its own parts
- `CODEC(DoubleDelta)` on times and counters and `CODEC(Gorilla)` on gauges compress readings by ClickHouse's own time-series codecs
- `TTL <time> + INTERVAL <n> DAY` deletes readings past their retention, at each merge with no job of the engine
- `PARTITION BY toYYYYMM(<time>)` keeps a month's readings in parts of their own, so a retention drop deletes whole parts
- Rollups are materialized views of the app's own folder into `AggregatingMergeTree` tables, each with a `TTL` of its own

## [02]-[MEMBER]

ClickHouse is the category's default and sole member, its server, shares, forms, backup, restore, and upgrade the analytical database's.

Products the category refuses as members, each by what it does:

| [INDEX] | [PRODUCT]                  | [REASON]                                                                                      |
| :-----: | :------------------------- | :-------------------------------------------------------------------------------------------- |
|  [01]   | TimescaleDB                | Release 2.32.1 supports PostgreSQL 16 to 18 alone, and its compression is Timescale License   |
|  [02]   | VictoriaMetrics            | Holds numeric samples alone, and serves every environment's telemetry, which apps never share |
|  [03]   | PostgreSQL with pg_partman | Partitions by time and no columnar compression, so a fleet's readings fill its disk first     |
|  [04]   | GreptimeDB, QuestDB        | Server of its own beside ClickHouse, which the analytical category already runs               |

## [03]-[FORMS]

- Every form of the analytical database serves the category, ClickHouse Cloud among them
- Moves of its analytical instance carry every table, so a series keeps its rows and its retention through it
- Backups of its database hold its tables, and `TTL` deletes nothing a backup already holds
