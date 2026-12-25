# [POSTGRESQL]

`postgres()` gives an app a database with its own logins, a connection pool and a server to run on. Each apply changes its schema, extensions, settings and grants to what the definition states. [Backup and movement](backup-and-movement.md) covers archives and restores, and the [PostgreSQL library](../../crates/databases/postgres/README.md) works without a project.

## [01]-[DATABASE_AND_CONNECTIONS]

Each request gets its own server: a container of PostgreSQL 19 with a volume, and PgBouncer beside it. `instance('postgres', 'main', { serves: [shop, blog] })` puts the databases of both apps on one server. They keep separate logins, settings and data, and share memory, connections and restarts.

Resource `db` supplies these URLs:

| [INDEX] | [VARIABLE]            | [REACHES]            | [USE]                                                                     |
| :-----: | :-------------------- | :------------------- | :------------------------------------------------------------------------ |
|  [01]   | `ZIRBANA_DB_POOL_URL` | PgBouncer            | Queries and short transactions, the default for an app                    |
|  [02]   | `ZIRBANA_DB_URL`      | Server               | `LISTEN`, `SET`, advisory locks, temporary tables and other session state |
|  [03]   | `ZIRBANA_DB_READ_URL` | Server, as read-only | Code that must not write                                                  |

PgBouncer lends a server connection for one transaction, so session state is gone in the next one. Statements a driver prepares through the protocol keep working. Read URLs reach the same server as the others. They see every committed write and take no load off that server.

Apply divides the connections of a server among its databases. Both logins of a database get one direct connection for each running copy of the app's processes, one for each copy a release starts beside them, and `limits.reservedConnections` more, which is 1 unless stated. Pools share the rest by number of copies. Apps that open more direct sessions take them from their own pool, and PostgreSQL refuses a session past the login's total. When a database has no pooled connection left, apply refuses it. Raise `max_connections` or give the database another server.

Servers on machines speak no TLS, and their URLs say `sslmode=disable`. Between machines, traffic is as protected as the [private network](networks.md) it uses.

## [02]-[LOGINS]

App `shop` with resource `db` gets the database `shop_db` and these logins:

| [INDEX] | [LOGIN]         | [EXISTS]               | [RIGHTS]                                                                       |
| :-----: | :-------------- | :--------------------- | :----------------------------------------------------------------------------- |
|  [01]   | `shop_db`       | Always                 | Read and write rows, use sequences, call functions, refresh materialized views |
|  [02]   | `shop_db_read`  | Always                 | Read tables and sequences, call functions marked `STABLE` or `IMMUTABLE`       |
|  [03]   | `shop_db_owner` | With `structure`       | Own the database and its objects, for apply alone                              |
|  [04]   | `shop_db_mover` | With queues or streams | Deliver [messages](jobs-and-streams.md) from the schema `jobs`                 |

Without `structure`, `shop_db` owns the database. Apps can then create their own tables, and a migration tool can run as a [`release` task](processes.md). With `structure`, the app can neither create a table nor `TRUNCATE` one. Row security policies then bind it, while an owner bypasses its own policies by default.

PostgreSQL treats a function without a mark as `VOLATILE`, which the reader cannot call. It cannot call `SECURITY DEFINER` functions either.

Each apply restores the grants and passwords of these logins, so grants added to them by hand are gone afterwards. When the definition no longer names a database on a machine, an apply of the whole environment disables its logins and ends their sessions. Its data stays, and naming the database again enables them. [Definition](definition.md) covers `existing`, `adopt` and deletion.

## [03]-[DECLARATIVE_SCHEMA]

`structure` names a folder of SQL files that describe the whole schema. To change the schema, edit the files. Plans show the statements that lead there, and apply runs them.

```ts
import { app, backend, node, postgres } from 'zirbana';

const shop = app('shop', node('./shop'), {
    resources: { db: postgres({ structure: { folder: './sql', allow: ['drop-column'], lockTimeout: '10s' } }) },
});

export default backend('store', shop);
```

Without options, write `structure: './sql'`. Choose `structure` before the database holds objects. Apply refuses to add it once the app created tables, and to remove it from a database that has it. `adopt` applies it to a database that Zirbana did not create.

### [03.1]-[FOLDER]

Files run in the order of their names, one statement after the other, on a temporary server with the same settings, collation and extensions. Zirbana compares the resulting objects with the live database. When neither the files nor the database changed since the last apply, no such server starts.

- Files end in `.sql` and stand at the top of the folder. Apply refuses one in a subfolder
- Statements that write rows, or change grants or settings, are refused by file. On a server that does not exist yet, the first apply refuses them
- Fill a new database with a [`seed` task](processes.md), and change the rows of a live one with a `release` task
- `CREATE EXTENSION` is refused. State the extension under `extensions`
- [Some kinds](../../crates/databases/postgres/README.md#05-declared_schemas), such as publications, are refused. Ones created by hand stay
- Indexes, views and functions created by hand are dropped. Plans say that the schema `changed outside the recorded requests`

### [03.2]-[PLAN]

Plans list the statements, the losses among them and the tables they lock. To find the locks, Zirbana runs the change on the temporary server against a copy of the live schema:

| [INDEX] | [INTERRUPTION] | [CONDITION]                                                                  |
| :-----: | :------------- | :--------------------------------------------------------------------------- |
|  [01]   | `none`         | No statement blocks reads or writes                                          |
|  [02]   | `queries`      | Reads wait for a brief lock at most, or writes alone wait                    |
|  [03]   | `service`      | Table is rewritten or read through under a lock that stops reads             |
|  [04]   | `unknown`      | Server does not run, replay failed, or an updated extension's script decides |

That copy has no rows, so some failures show only in the apply: a `NOT NULL` column without a default on a table with rows, a value the new type cannot hold, or duplicates under a new unique index. For a new database, the plan lists the files and does not run them.

### [03.3]-[EXECUTION]

1. New enum values are added and unusable indexes dropped, one by one
2. Everything else that needs no scan runs in one transaction
3. Indexes build and constraints validate one by one, while reads and writes continue

Some work cannot run beside writes and stays in the transaction: exclusion constraints, indexes on partitioned tables, column types that rewrite the table, and materialized views, which are built again when their query changes.

`lockTimeout` bounds how long each statement waits for a lock that blocks the app, 3 seconds unless stated. Other queries on the table queue behind that wait. When it runs out, the apply fails and you repeat it. Index builds and validations block nobody, so they wait for the transactions that were open when they began, without that limit.

### [03.4]-[LOSSES]

Apply refuses a change that loses data, or shows rows to more readers, until `allow` names its kind. That refusal lists each object, as in `requires approval of drop-column at public.orders.note`. Nothing changes in the database or the apps that use it.

| [INDEX] | [ALLOW]             | [PERMITS]                                                        |
| :-----: | :------------------ | :--------------------------------------------------------------- |
|  [01]   | `drop-table`        | Drop a table with its rows                                       |
|  [02]   | `drop-column`       | Drop a column, or an attribute of a composite type               |
|  [03]   | `drop-schema`       | Drop a schema. Its tables need `drop-table` too                  |
|  [04]   | `drop-sequence`     | Drop a sequence, or the identity of a column that stays          |
|  [05]   | `drop-type`         | Drop an enum, domain, range or composite type                    |
|  [06]   | `alter-column-type` | Cast every value of a column to another type                     |
|  [07]   | `restart-sequence`  | Restart a sequence when its position lies outside its new limits |
|  [08]   | `expose-rows`       | Show rows to more readers                                        |

- Rows show to more readers when row security goes or is no longer forced, or a view loses `security_invoker`
- They also do when a restrictive policy goes or changes, a permissive one that reads comes or changes, or a function they call changes
- Allowed kinds cover every object of the database, at every apply, until you remove them from `allow`
- Renamed tables and columns count as a drop and a new, empty object. Allowing the drop deletes the values
- Casts cut values without an error: `varchar(10)` keeps 10 characters, and `date` loses the time
- Indexes, constraints, views, functions, triggers and permissive policies go without `allow` once the folder lacks them
- Some changes stay refused whatever `allow` says, such as removing an enum value while a column uses the type

To rename a column, deploy the new one with code that writes both. In the next release, copy the former values in a `release` task and read the new column. Drop the old one once no running version uses it.

### [03.5]-[ORDER_AND_FAILURE]

Schemas change before the new version of an app starts. Its former version runs on the new schema until it is replaced, or for longer when the rollout fails. Rollbacks change no schema, and refuse a release that ran with another one. Add what new code needs in the same apply. Drop a column in an apply of its own, after the code that used it is gone.

| [INDEX] | [APPLY_STOPPED]                  | [DATABASE_HOLDS]                                                            |
| :-----: | :------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | Before the transaction committed | Former schema, with new enum values at most                                 |
|  [02]   | While an index was built         | New schema with an invalid index. Unique ones can already refuse duplicates |
|  [03]   | While a constraint was validated | New schema with a constraint that binds new rows and not the old ones       |

All schema changes of one server have 45 minutes together, after which the apply fails. In each case the new version of the app does not start. Correct the rows or the files, then repeat the apply. It compares again and does what is left, which includes building an invalid index anew. Apply ends with one more comparison and fails if any object still differs.

## [04]-[SERVER]

### [04.1]-[MEMORY]

On a named machine, a server gets 512 MiB and an equal share of the memory that no workload claims. `shared_buffers` takes 25% of that, `effective_cache_size` 75% and `maintenance_work_mem` 6%. Processes without `memory` claim nothing, so state it for those beside a database, or both compete for it. When less than 512 MiB is free, placement refuses a new server, and one that already runs keeps running.

Shares change when a workload or server joins or leaves the machine. They are rounded down in steps of 6 to 12%, so most small changes restart nothing. Settings you state take precedence. Local servers keep PostgreSQL's own defaults.

### [04.2]-[SETTINGS]

`postgres` in the options of an environment or of `local` holds settings for all of its servers. `settings` on a database holds defaults for its sessions, and refuses settings that belong to the server.

- `idle_in_transaction_session_timeout` ends a session after one idle minute in a transaction. Both levels accept another value, or `0` for none
- Temporary files of all databases share half of the free disk, divided among their sessions. Queries past their part fail
- `limits.tempFilePercent` gives one database its own percentage of the free disk
- Changed database settings reach new sessions. Apply renews the pool's connections and waits up to 30 seconds for running transactions
- Direct sessions keep the former values until they reconnect
- When a server cannot load a changed file, apply restores the former one and fails

### [04.3]-[RESTARTS]

Restarts end every session on the server and roll back open transactions, for all of its databases. Plans state the interruption `service` and name the settings, as in `restart for shared_buffers`. These changes cause one:
- Another step of the memory share
- Server settings PostgreSQL reads at its start, such as `max_connections`
- First use of an extension that loads at the start, such as `pg_stat_statements`, `pg_cron`, `pg_textsearch` or `vchord`
- First use of a spatial extension, which needs the image with PostGIS
- Engine releases with another PostgreSQL image

Servers start only on the volume and cluster they were created with. When the volume is missing or replaced, apply refuses to start an empty server in its place.

## [05]-[EXTENSIONS]

List an extension by name, or as `{ name, version }`. Dependencies come with it. Its [image](../../images/postgres/image.nix) shows what a server on a machine holds. `timescaledb`, `pg_repack` and `pg_squeeze` are not in it and are refused.

- Extensions without a version follow the server's default. Newer images update them, and the plan calls the interruption `unknown`
- After such an update, indexes and stored values that the extension computed stay as they were. Read its release notes for what to rebuild
- The image holds PostGIS 3.7.1. Its [notes](https://github.com/postgis/postgis/blob/3.7.1/NEWS) ask for a `REINDEX` of affected `geography` indexes
- Lines and areas with a vertex at ±180° or a pole need `UPDATE t SET g = g::geometry::geography` before that `REINDEX`
- Those notes also name expression and partial indexes, generated columns and materialized views
- `pg_trgm`, `pg_textsearch` and `rum` search text, `vector` and `vchord` compare embeddings
- `pg_cron` and `pg_net` work in one database of a server. Another database is refused, also after the first one stopped asking
- Extensions you no longer list stay installed with their data and libraries
- When a new image sorts text differently, apply rebuilds the affected indexes beside reads and writes
- Rebuilding the index of an exclusion constraint blocks its table

## [06]-[DIGITALOCEAN]

`hosted: digitalocean.postgres({ region, size })` on an environment or an instance orders a Managed PostgreSQL cluster. It has one node and the newest major version offered, unless the instance states `major`. Logins, grants, extensions and database settings work as above, and each database gets a DigitalOcean pool in transaction mode.

`operators: ['203.0.113.0/24']` names the IPv4 ranges that can connect. Include the machines of the apps and the computer that applies. Without it, a new cluster is open to every address, and passwords and TLS alone protect it. Rules you set at DigitalOcean stay as long as you state none here. On a cluster under `existing`, the plan refuses ranges that differ from its rules.

Apps connect through the public address. Their containers hold the cluster's certificate authority as `/etc/ssl/<instance>.pem`, and each URL ends in `sslmode=verify-full&sslrootcert=` with that path. Drivers that ignore both, such as `tokio-postgres`, need the file in their own TLS settings.

| [INDEX] | [REQUEST]                                | [RESULT]                                                      |
| :-----: | :--------------------------------------- | :------------------------------------------------------------ |
|  [01]   | `structure`, queues or streams           | Refused. App or migration tool creates the tables             |
|  [02]   | Extension on a cluster not yet ordered   | Refused before the purchase. Apply without it, then add it    |
|  [03]   | Another `size`                           | Resizes the cluster, which interrupts connections. Nodes stay |
|  [04]   | Another region, account or major version | Refused, as is a move to or from a machine                    |
|  [05]   | `postgres` settings of the environment   | Not applied                                                   |
|  [06]   | `backups(store)`                         | Leaves these databases out                                    |
|  [07]   | Deletion of the cluster                  | Deletes DigitalOcean's own backups with it                    |

Plans do not read databases on a cluster, so a change to one has the interruption `unknown`. [Shape](../SHAPE.md) lists other suppliers that a definition accepts and a deployment does not.

## [07]-[NAMED_QUERIES]

`queries` names a folder with one statement in each `<name>.sql`, for Node and Python apps. `zirbana generate` turns `recordSale.sql` into `queries.db.recordSale` in Node and `queries.db.record_sale` in Python, with types read from PostgreSQL. It parses each statement as the app's login in a [temporary database](../SHAPE.md) with the declared schema, and errors name the query, line and column. Rights and values are first tested when the app runs the query.

In Node, pass a Postgres.js client or transaction:
- Columns keep their SQL names, and each needs a distinct one. Transforms of the client do not apply
- Columns are without `null` when their table declares `NOT NULL` and the statement cannot add one
- `citext`, enums, ranges and other types a driver returns as text are `string`
- JSON, arrays of your own types and every column of a client with custom codecs are `unknown`
- Dates of `infinity` arrive as the number `Infinity`, which the type `Date` leaves out
- Statements are prepared once for each connection. Pass `prepare: false` to the client where a pooler cannot keep them

In Python, pass the result to `execute` of a Psycopg `RawCursor` or `AsyncRawCursor`. Queries that return columns have a row type. With `row_factory=class_row(queries.db.SearchRow)`, and `class_row` from `psycopg.rows`, a type checker knows each column.

## [08]-[LIBRARY_OPERATIONS]

No command or deployment runs these operations of the libraries:
- `Server::repack` rewrites a bloated table while it serves, and `Server::vacuum_priorities` lists what autovacuum visits next
- `Server::recover` restores an archive beside a database, `Server::switch` [exchanges them](../../crates/databases/postgres/README.md#02-recovery)
- [Managed databases](../../crates/databases/managed-databases/README.md) orders, resizes, restores and removes RDS, Cloud SQL and Azure servers

## [09]-[NOT_BUILT]

Nothing runs a standby, fails over, streams changes or moves a server to another major version. These decisions hold for whoever builds them and the missing parts of schema changes:
- Renames are stated as a mapping from the former name. Guesses from similar columns can put values under the wrong name
- Allowed losses name their object, and wait until no running or retained release uses it. Kinds permit more than was reviewed
- Backfills commit one range of keys at a time and resume after the last one. One statement for all rows locks them until it ends
- Schemas on hosted servers are compared on the same server, in a scratch database, as versions, extensions and collations must match
- Standbys are promoted only after the former primary can no longer write. Neither an expired claim nor a lost connection proves that
- Plans state which acknowledged writes a failover can lose. With asynchronous replication, these are all the standby has not received
- Read URLs move to a replica only where the definition accepts its lag. Readers of their own writes wait for them or use the primary
- Change streams acknowledge a commit after the consumer stored it. After a lost slot they start again from a snapshot
- Copies in ClickHouse acknowledge the source once an insert is stored, and repeat the identical batch, as sorting keys keep duplicates
- Search indexes outside PostgreSQL follow deletes too. Each new one is built beside the one in use and takes over at its position
- Replication slots limit the log they retain, as a stopped consumer otherwise fills the primary's disk
- Major upgrades keep the former server. After the first write to the new one, the way back is a reverse transfer or a restore
