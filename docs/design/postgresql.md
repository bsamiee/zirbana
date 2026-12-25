# [POSTGRESQL]

PostgreSQL requests provide an isolated database and roles, with selectable server, publication, pooling and recovery policies. Archive, restore and transfer operations follow [backup and movement](backup-and-movement.md).

[Definition model](../../crates/definition/project/resource/postgres.rs) accepts `structure` as a folder or an object with `folder`, `allow` and `lockTimeout`. The lock timeout defaults to 3 seconds. On machine-hosted servers, reconciliation compares the folder with the live catalog. DigitalOcean deployments exclude `structure`, queues, streams and moves. Only existing clusters can supply evidence of available extensions. Explicit renames, backfills, disk estimates, hosted schema changes, replication and failover below specify the target. The PostgreSQL package owns the server, its pooler, reconciliation, archives and disposable databases on Docker. The [engine](../../crates/infrastructure/deployment/services/postgres.rs) maps a definition to that API and adds queue access. [PostgreSQL package](../../crates/databases/postgres/README.md) · [Managed database package](../../crates/databases/managed-databases/README.md)

## [01]-[SERVER_AND_CONNECTIONS]

Unassigned requests get their own pinned server. Named services can serve databases with separate roles, settings and resource accounting. Self-hosted instances own storage and PgBouncer. The [deployment engine](../../crates/infrastructure/deployment/hosted.rs) manages DigitalOcean PostgreSQL within those deployment limits. The [managed database library](../../crates/databases/managed-databases/README.md) also creates, resizes, restores and removes servers on RDS, Cloud SQL and Azure Flexible Server. Deployments cannot select those yet. Neon and Supabase remain planned. Select version and settings from the installed catalog and observed support. Resolve required extensions and workload compatibility independently.

Set `idle_in_transaction_session_timeout` in database `settings` (or in server `postgres` settings on self-hosted instances) to change the one-minute idle transaction limit. [PostgreSQL](https://www.postgresql.org/docs/current/runtime-config-client.html#GUC-IDLE-IN-TRANSACTION-SESSION-TIMEOUT) accepts a duration such as `5min` or `0` to disable it. `limits.reservedConnections` defaults to one extra direct connection per database. `limits.tempFilePercent` assigns that database a percentage of free disk for temporary files. By default the databases share half the free space.

On named machines, `shared_buffers`, `effective_cache_size` and `maintenance_work_mem` derive from the memory left on the machine after the `memory` its processes and daemons state and the limits of its caches and key-value stores. PostgreSQL servers on one machine share what is left equally. A stated setting takes precedence. Adding a server or stating more `memory` beside it changes each share, and the plan names the restart. Placement reserves 512 MiB for each server and refuses a new one where that is not free. A server that already runs beside workloads that leave less stays, with the settings of 512 MiB.

| [INDEX] | [CONNECTION]          | [USE]                                                     |
| :-----: | :-------------------- | :-------------------------------------------------------- |
|  [01]   | `ZIRBANA_DB_URL`      | Session state, schema, direct clients and listen sessions |
|  [02]   | `ZIRBANA_DB_POOL_URL` | Short transactions under declared pooler semantics        |
|  [03]   | `ZIRBANA_DB_READ_URL` | Read-only requests accepting the declared replica lag     |

Apps verify the managed server they reach. The container of an app holds the authority of the server's certificate as `/etc/ssl/<instance>.pem`, and each URL ends in `sslmode=verify-full&sslrootcert=` with that path. libpq, sqlx, pgx, asyncpg, `pg`, Postgres.js, Bun and the generated C# reader take both from the URL. A driver that reads neither, such as `tokio-postgres`, needs the file in its own TLS settings.

Poolers can be self-hosted or supplied by the provider. Use a compatible pool where supported and report any difference in prepared statements, session features, authentication or connection budgets. The read endpoint can resolve to the primary when the policy allows it. Role budgets include direct sessions, pooled backends, administrative slots, pooler file descriptors, waiters and workload replicas. Connections and queueing capacity are separate.

Observe cluster identity alongside volume identity and server configuration before changing startup settings. Reuse initialized storage after failed first boot. Refuse a foreign or missing cluster under an existing address. PostgreSQL catalog context determines reload or restart. Compare the accepted settings and reconnect affected pooled sessions where database defaults change. Reconciliation waits up to 30 seconds for pooled connections to drain. Remaining connections close when their transactions end, and the next reconciliation confirms the drain. An invalid change retains the previous working configuration.

## [02]-[ROLES_AND_EXTENSIONS]

- Apply structure as schema owner. Grant runtime, reader, relay and replication roles only the privileges each needs
- Let the app role refresh materialized views. Let the reader call functions that neither write nor run with their owner's rights
- Reconcile each database's login, grants and defaults. Retiring access disables login and drains sessions before reclaiming the role
- Resolve extensions from the server's availability, dependency and upgrade catalogs. Preloads and native libraries belong to the server
- Extensions needing a designated database (`pg_cron`, `pg_net`) report conflicting requests on a shared server
- Preserve extension-owned objects during schema comparison. Removing a declaration leaves installed extensions and retained data
- Rebuild text indexes concurrently when a server update changes the sort order they were built with
- Retain a volume's native library requirements, including spatial extensions, through image changes and restores

Set `queries` relative to the app folder. Zirbana accepts this field only for Node and Python apps. Put one statement per `<name>.sql` file using `$1`, `$2` for parameters. Under `db`, `recordSale.sql` gives Node `queries.db.recordSale` and Python `queries.db.record_sale`, and Python names must remain distinct after conversion. During [generation](../SHAPE.md#02-app_access), PostgreSQL parses and describes each statement as the app role in an isolated database. A parse error identifies the query and, when PostgreSQL supplies a position, the line and column. A successful description leaves execution privileges, runtime values and result conversion to the real connection.

Pass a Postgres.js client or transaction to the generated Node operation. It disables transforms and preserves SQL column labels. Give each result column a distinct alias. Rows omit `null` for a column declared `NOT NULL` when the statement cannot add nulls. `citext`, enums, ranges and other types a driver returns as text are `string`. JSON and arrays of your own types are `unknown`. So is every column of a client with custom codecs. Postgres.js returns the number `Infinity` for a date of `infinity`, which the type `Date` leaves out. Statements are prepared once for each connection. Pass `prepare: false` to the client where a hosted pooler keeps no prepared statements.

Psycopg's `RawCursor` and `AsyncRawCursor` accept the statement and arguments without rewriting placeholders. Each query that returns columns also has a row type. State it as `row_factory=class_row(queries.db.SearchRow)`, with `class_row` from `psycopg.rows`, and a type checker knows each column.

New DigitalOcean orders with extension requests stop before purchase because the offer supplies no matching extension catalog. Existing clusters expose their own catalog. Dispatched orders still follow their recorded requests through recovery. The [roadmap](../ROADMAP.md) covers supplier evidence and additional query targets.

## [03]-[DECLARATIVE_SCHEMA]

SQL files under `structure.folder` describe the desired objects. `structure.allow` permits kinds of change such as `drop-column` across that database. `expose-rows` permits a table to lose row security or `FORCE`, a view to lose `security_invoker`, a restrictive policy to be dropped or changed, and a permissive one to be added or changed. A policy changes with each function it calls. A value without a time zone takes the one the database has after the same plan. Evaluate the definition in a scratch database with matching engine, extensions, encoding, collation and relevant settings. Compare native catalogs with the live database. Model dependent views, functions, roles, grants and extension members before ordering DDL. For a hosted target, verify the API and SQL role support the same required features.

Reconciliation compares every object kind it applies, with options, comments and security labels, and refuses the rest by name. A statement that writes rows, moves a sequence or changes privileges or settings leaves no trace in that comparison, so the plan refuses it by file and names what to use instead. A new database has no server to ask yet, so its first apply refuses. Apply ends by comparing the catalogs again. [Declared schemas](../../crates/databases/postgres/README.md#05-declared_schemas)

Plans list the statements PostgreSQL would run against each database, the hazards among them and the tables they lock. Planning starts a temporary server in memory beside each database with a declared schema and removes it afterwards. That server gets the live schema, replays the change and shows the locks PostgreSQL took. Each lock blocks writes, or reads and writes, and holds briefly, while rows are read or while the table is rewritten. The interruption follows from the locks.

| [INDEX] | [INTERRUPTION] | [CONDITION]                                                            |
| :-----: | :------------- | :--------------------------------------------------------------------- |
|  [01]   | `none`         | No table is locked                                                     |
|  [02]   | `queries`      | Reads wait for a brief lock at most, or writes alone wait              |
|  [03]   | `service`      | Table is rewritten or read through under a lock that stops reads       |
|  [04]   | `unknown`      | Database cannot be read, or the script of an updated extension decides |

Plans leave databases on managed servers unread, so a change to one keeps its interruption `unknown`. New databases list the files of their first schema. A difference that nobody declared, such as an index added by hand, is a change too. Its reason says that it changed outside the recorded requests.

| [INDEX] | [CHANGE]             | [PLAN]                                                 |
| :-----: | :------------------- | :----------------------------------------------------- |
|  [01]   | Compatible addition  | Apply before deploying consumers                       |
|  [02]   | Long index build     | Use concurrent build on eligible indexes               |
|  [03]   | Constraint on rows   | Add and validate separately where SQL allows           |
|  [04]   | Rename or data fill  | Explicit mapping or expression with a resumable order  |
|  [05]   | Lock or rewrite      | Name lock, work under it, disk and maintenance need    |
|  [06]   | Drop or lossy change | Refuse loss without a retained copy and explicit scope |

Planned rename mappings preserve object identity when native SQL permits. Consumers of an old name need a transition period or a declared interruption. Backfills resume from committed key ranges. Scope destructive changes to individual objects and wait until active and retained releases no longer use them. Rollback must account for the resulting schema and data.

`structure.lockTimeout` bounds each wait for a lock that blocks the app. Concurrent index builds and validations block neither reads nor writes, so they wait for open transactions without that limit, up to the command deadline. Apply reads the live catalog under the operation's database claim. Changes that need no scan share one transaction. Index builds and validations follow it one by one. A non-transactional statement uses the catalog to establish whether it finished. Each apply records what its comparison depended on, so the plan of an unchanged database reads its catalog alone. A retry recomputes the pending difference from native observations. A cancelled concurrent build can leave an invalid index, which is reported and retired or rebuilt as its own operation. The same definition can reconcile a database after a retained partial apply. [PostgreSQL ALTER TABLE](https://www.postgresql.org/docs/current/sql-altertable.html) · [CREATE INDEX](https://www.postgresql.org/docs/current/sql-createindex.html) · [Lock timeout](https://www.postgresql.org/docs/current/runtime-config-client.html#GUC-LOCK-TIMEOUT)

## [04]-[REPLICATION_AND_FAILOVER]

Physical standbys preserve a base backup and stream WAL with named slot and timeline ownership. Placement states failure domains, synchronous policy and promotion candidates. An asynchronous policy accepts loss up to the observable replication position. Synchronous acknowledgement depends on actual commit settings and which surviving standby can prove it holds the commit. A promotion needs a current authority and a fenced old primary. A disconnected controller or expired claim alone establishes neither.

- Freeze acknowledgements or refuse a no-loss switch when surviving positions and fencing cannot provide the stated durability
- Route readers by replay position and locality
- For read-your-writes, use the primary or wait for a compatible replica to replay the source WAL position on the matching timeline
- Rejoin a former primary through `pg_rewind` when eligible, otherwise take a new base copy
- Bound WAL retained by a failed slot and report when restoring continuity will require reseeding or resnapshotting
- Hosted failover uses the provider's own mechanism and records observed endpoint, lag, durability and required client reconnect behavior

Planned change streams read declared tables from a consistent snapshot followed by committed changes. Use `pgoutput` and a logical slot with source identity, replica identity, offsets and known schema. Acknowledge a commit only after its durable consumer receipt. Slot loss requires a resumable resnapshot or a new stream generation. A failover slot is useful only once the eligible standby has synchronized it.

Use [standby servers](https://www.postgresql.org/docs/19/warm-standby.html) and [logical replication failover](https://www.postgresql.org/docs/19/logical-replication-failover.html) for native acknowledgement and slot rules.

## [05]-[MAINTENANCE_AND_UPGRADE]

Maintenance applies the declared write-pause window. `REPACK (CONCURRENTLY)` rewrites a table online through the PostgreSQL package. It needs a primary key or an index-based replica identity. Concurrent index, vacuum and `REPACK` decisions follow the live object's version support, keys, available disk, locks and blocked work. Report progress and the affected targets. A major upgrade records extension builds, data format changes, replica rebuilds and index compatibility. Use the provider's native upgrade, `pg_upgrade` with a recoverable source, or a logical transfer. Reversal after writes at the new major needs a supported reverse transfer or restore. [PostgreSQL REPACK](https://www.postgresql.org/docs/19/sql-repack.html) and [pg_upgrade](https://www.postgresql.org/docs/current/pgupgrade.html)
