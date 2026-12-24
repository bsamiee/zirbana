# [ANALYTICS_AND_SEARCH]

Analytical databases own their tables and ingestion. Search indexes can live beside the source rows or follow them into a dedicated service.

PostgreSQL deployments can install text and vector extensions when available on the target. ClickHouse, time-series management and external indexes follow the target contract below. [PostgreSQL service](postgresql.md)

## [01]-[ANALYTICS]

Apps get their own ClickHouse database. The owner applies the named schema. Runtime access supplies the endpoint, database and credentials as separate values. Each source stream has a named destination table and an independent ingestion position. BigQuery, Redshift and Snowflake remain native provider resources with their own query interfaces.

| [INDEX] | [SUPPLIER]       | [DATA_AND_METADATA]                                        |
| :-----: | :--------------- | :--------------------------------------------------------- |
|  [01]   | Self-hosted      | Local or replicated tables with a declared Keeper topology |
|  [02]   | ClickHouse Cloud | Shared storage and provider-managed replicas               |
|  [03]   | Aiven            | Storage, replicas and recovery according to the plan       |

Replication keeps copies of one shard. Sharding divides data and makes a query or export account for every assigned shard. A plan states the copy count, write acknowledgement and read freshness separately. Self-hosted replication uses the declared table engine and observed Keeper quorum. ClickHouse Cloud uses its native shared engines and consistency settings. A server becomes eligible when it can serve the required table state. Size queries and ingestion by available memory, concurrency, disk and replication backlog. [Replicated MergeTree](https://clickhouse.com/docs/reference/engines/table-engines/mergetree-family/replication) · [SharedMergeTree](https://clickhouse.com/docs/products/cloud/features/infrastructure/shared-merge-tree)

## [02]-[SCHEMA_AND_RETENTION]

Compare the declared schema with native tables, columns, projections, indexes and views. Apply compatible changes in place where the engine supports them. A partition or sorting key change may require a staged copy. Record mutation progress and the object identity of each completed change. A materialized view query change affects later inserts. Historical results need a separate backfill. The plan lists affected rows, required space, incompatible consumers and any explicit retirement of data.

Time-series definitions specify event time, series identity, retention and rollup windows. Use ClickHouse ordering and partitioning suited to queries, or PostgreSQL range partitions for data kept with the app. TimescaleDB can supply PostgreSQL-compatible time-series operations where the extension and required features are available, including Tiger Cloud. Bundled PostgreSQL images omit its library. Apply late events to their event-time window. A late event outside retention is counted and follows the declared discard or archive policy. Rollups and raw rows have independent retention. A retried input must leave the same visible measurement and rollup contribution for its declared identity.

## [03]-[INGESTION_AND_EXPORT]

- Record source generation, partition and position for each input. Numeric positions can repeat across partitions
- Acknowledge source positions only after the target confirms a durable result. Retry an identical batch within its native deduplication window
- Resolve older replays and ambiguous receipts against durable position records before inserting gaps
- Suppress duplicate contributions where the table or query promises to count each input once
- Distinguish rejected inputs from transient failures. Keep each source identity and provider error for replay
- Report lag and surface a retention gap before advancing past it
- Publish an immutable export manifest after every object is available. Record each object, checksum and source cutoff per shard or partition

ClickHouse insert tokens deduplicate a batch within the native retention window. MergeTree sorting keys allow duplicate inputs. [ClickHouse deduplication](https://clickhouse.com/docs/concepts/features/operations/insert/deduplication)

## [04]-[SEARCH]

Search indexes declare source tables, text columns and language, vector dimensions and distance, and filter fields. Runtime access identifies the selected query interface. Moves within an interface preserve app calls. A change of query language or unsupported filtering, ranking or dimensions is reported before a move.

| [INDEX] | [INTERFACE] | [SELF_HOSTED] | [HOSTED]                                       |
| :-----: | :---------- | :------------ | :--------------------------------------------- |
|  [01]   | SQL         | PostgreSQL    | PostgreSQL with the required extensions        |
|  [02]   | OpenSearch  | OpenSearch    | Amazon OpenSearch Service, Aiven, DigitalOcean |
|  [03]   | Meilisearch | Meilisearch   | Meilisearch Cloud                              |
|  [04]   | Qdrant      | Qdrant        | Qdrant Cloud                                   |

For SQL, native full-text indexes or `pg_textsearch` supply text ranking, and pgvector supplies vector operators and eligible index types. Index changes commit under PostgreSQL's own concurrency and visibility rules. Model limits come from the target's enabled extensions and operator classes.

External indexes consume a consistent snapshot and then committed changes, including deletes. Each index version records source position and document identities. Build a replacement alongside the active index. Match position, document identities and contents before switching the alias or collection. For SQL, build compatible indexes in parallel and let the catalog choose among them. Deploy query-interface changes with their release. [OpenSearch aliases](https://docs.opensearch.org/latest/im-plugin/index-alias/)

## [05]-[RECOVERY_AND_RETIREMENT]

Analytical backups record table and shard snapshot boundaries. Aiven restores daily backups into a new service. Online moves follow inserts and mutations before fencing writers and comparing final positions. Switch connections after the target catches up. If the target cannot follow writes, plan a copy under a write pause. [Aiven backup restoration](https://aiven.io/docs/products/clickhouse/howto/restore-backup)

Derived indexes can rebuild from their recorded source and replay position. Source stores need their own recoverable copy. Budget space for both copies or index versions. Retire superseded artifacts after their recovery window. Removing the database request ends access and retains its data.
