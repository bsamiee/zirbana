# [ANALYTICS_AND_SEARCH]

Columnar tables, time series, text search and vector search.

## [01]-[ANALYTICS]

```ts
const clicks = stream({ retention: '7d' });

const api = app('api', node('./apps/api'), {
    resources: { clicks, reports: clickhouse({ schema: './clickhouse', from: { clicks } }) },
});

environment('production', {
    services: { clickhouse: selfHosted.clickhouse({ on: [box1, box2, box3], memory: '16GiB' }) },
});
```

| [INDEX] | [VALUE]                     | [CREATES]                            | [COPIES]                     | [LIMIT]                           |
| :-----: | :-------------------------- | :----------------------------------- | :--------------------------- | :-------------------------------- |
|  [01]   | `selfHosted.clickhouse()`   | Server per machine, or a StatefulSet | Whole tables on every server | Pairs stop inserts when one fails |
|  [02]   | `clickhouseCloud.service()` | Service, databases by SQL on 8443    | Shared storage               | Restores into a new service       |
|  [03]   | `aiven.clickhouse()`        | Service, databases by SQL            | By plan                      | Provider backups each 24 hours    |

BigQuery, Redshift and Snowflake speak their own SQL. Teams declare them as provider resources, and `clickhouse` requests do not move to them.

Apps read `REPORTS_URL` for HTTPS, `REPORTS_DATABASE`, `REPORTS_USER` and `REPORTS_PASSWORD`. Credentials stay outside the URL, since the official JavaScript client reads them separately:
- Runtime users read and write rows, and an owner applies `schema`
- `max_memory_usage_for_user` divides server memory by the replicas that reach each request, which fails one app's query alone
- Containers take `nofile` 262144, and readiness is `/ping` on 8123
- Databases use the `Replicated` engine and embedded Keeper from the first server, and adding a server changes no statement
- `MergeTree` is refused in favor of `ReplicatedMergeTree`, which ClickHouse Cloud accepts as its shared engine
- Inserts wait for `insert_quorum = 'auto'`, a majority of servers

### [01.1]-[SCHEMA]

Plans compare the folder with `system.tables`, `system.columns`, `system.data_skipping_indices` and `system.projections`:

| [INDEX] | [CHANGE]                                 | [ENGINE]                                                         |
| :-----: | :--------------------------------------- | :--------------------------------------------------------------- |
|  [01]   | Column, codec, `TTL`, index, projection  | `ALTER TABLE` in place                                           |
|  [02]   | Materialized view query, equal columns   | `MODIFY QUERY`, for later rows alone                             |
|  [03]   | Table engine, partition key, sorting key | Copy into a new table, then `EXCHANGE TABLES`, listed in `allow` |
|  [04]   | Dropped table or column                  | Refused unless `allow` names it                                  |

### [01.2]-[INGESTION]

Each stream under `from` fills the table of its key with one row per entry:
- Generated tables hold `position UInt64`, `at DateTime64(6, 'UTC')` and `payload JSON`, as must a table of that name in `schema`
- Relays insert windows of up to 200,000 entries each second, with a deduplication token made of stream and positions
- Replays first read which positions the table holds, since ClickHouse keeps tokens for a limited window
- Refused windows are halved until each bad entry stands alone, then kept as a dead letter with ClickHouse's error
- `bucket` requests take `from` too and receive `<first>-<last>.jsonl.zst` objects, each created once

## [02]-[TIME_SERIES]

| [INDEX] | [HOLDS]             | [FORM]                                                                                         |
| :-----: | :------------------ | :--------------------------------------------------------------------------------------------- |
|  [01]   | Readings of a fleet | ClickHouse table, `ORDER BY (series, at)`, `CODEC(DoubleDelta)` times, `CODEC(Gorilla)` gauges |
|  [02]   | Readings of one app | PostgreSQL table partitioned by range of `at`                                                  |
|  [03]   | TimescaleDB         | `tigerCloud.postgres()`, whose license reserves hosted compression to its vendor               |

ClickHouse deletes old readings by `TTL at + INTERVAL <n> DAY` with a monthly partition key, and rollups are materialized views into `AggregatingMergeTree` tables with their own `TTL`. PostgreSQL partitions are created ahead and dropped by `DETACH PARTITION CONCURRENTLY`. Late readings enter the partition of their own `at`, and readings older than retention are counted and dropped.

## [03]-[SEARCH]

```ts
const catalog = search({
    indexes: {
        products: {
            from: db,
            table: 'public.product',
            text: { columns: ['title', 'body'], language: 'english' },
            vectors: { embedding: { dimensions: 1024, distance: 'cosine' } },
            filters: ['tenant_id', 'price'],
        },
    },
});
```

| [INDEX] | [QUERY_INTERFACE] | [SELF_HOSTED]                    | [HOSTED]                                                              |
| :-----: | :---------------- | :------------------------------- | :-------------------------------------------------------------------- |
|  [01]   | SQL               | `selfHosted.postgres()`, default | Hosted PostgreSQL that offers `pg_textsearch` or `vector`             |
|  [02]   | OpenSearch        | `selfHosted.opensearch()`        | `aws.openSearch()`, `digitalocean.opensearch()`, `aiven.opensearch()` |
|  [03]   | Meilisearch       | `selfHosted.meilisearch()`       | `meilisearch.cloud()`                                                 |
|  [04]   | Qdrant            | `selfHosted.qdrant()`            | `qdrant.cloud()`                                                      |

`CATALOG_URL` speaks the supplier's interface. Moves inside a row change no app line, and plans name a change of row as a change to query code. SQL serves both kinds in the app's own database:
- Text takes a `bm25` index of `pg_textsearch`, ranked by `ORDER BY body <@> 'query' LIMIT 10`. `language` is a text search configuration
- Vectors take an `hnsw` index of `vector`, at most 2,000 dimensions for `vector` and 4,000 for `halfvec`
- `hnsw.iterative_scan` continues a filtered scan until enough rows match
- Rows and index commit together, share one backup and never disagree

Other suppliers are filled from `changes(db)`: one snapshot, then each commit by its position. Deletes are applied as deletes, and lag is a metric with an alert.

### [03.1]-[REBUILDS]

Changed columns, language, dimensions or distance need a new index:
1. Build `<index>_<hash>` beside the serving one, with `CREATE INDEX CONCURRENTLY` or a second collection
2. Follow changes until lag is below one second
3. Compare document counts
4. Switch the alias in one request, or rename both PostgreSQL indexes in one transaction
5. Delete the former index after the release's recovery window

Plans print disk for both copies and build memory. Queries reach one complete index throughout, and a failed build is deleted with no effect on the serving one.

## [04]-[OPERATIONS]

| [INDEX] | [EVENT]               | [ENGINE]                                                                                          |
| :-----: | :-------------------- | :------------------------------------------------------------------------------------------------ |
|  [01]   | Added server          | `CREATE DATABASE` replays the DDL log, and queries reach it once `system.replicas` shows no queue |
|  [02]   | Removed server        | `SYSTEM DROP REPLICA` after it stops, volume kept                                                 |
|  [03]   | Raised major          | New image over the same volume after a backup, one server at a time. No return to an older year   |
|  [04]   | Move between clusters | `INSERT … SELECT` through `remoteSecure` table by table, views last, count and hash compared      |
|  [05]   | Lost search store     | Rebuilt from PostgreSQL, since an index holds no source data                                      |
|  [06]   | Removed request       | Users lose access, tables stay. Search indexes are deleted                                        |
