# [POSTGRESQL]

`postgres()` gives an app a database with its own logins, a connection pool and a server to run on. Each apply changes its schema, extensions, settings and grants to what the definition states. [Backup and movement](backup-and-movement.md) covers archives and restores, and the [PostgreSQL library](../../crates/databases/postgres/README.md) works without a project.

## [01]-[DATABASE_AND_CONNECTIONS]

Each request gets its own server: a container of PostgreSQL 19 with a volume, and PgBouncer beside it. Databases that an [`instance`](../SHAPE.md#012-environments) puts on one server keep separate logins, settings and data, and share memory, connections and restarts.

Resource `db` supplies these URLs:

| [INDEX] | [VARIABLE]            | [REACHES]            | [USE]                                                                     |
| :-----: | :-------------------- | :------------------- | :------------------------------------------------------------------------ |
|  [01]   | `ZIRBANA_DB_POOL_URL` | PgBouncer            | Queries and short transactions, the default for an app                    |
|  [02]   | `ZIRBANA_DB_URL`      | Server               | `LISTEN`, `SET`, advisory locks, temporary tables and other session state |
|  [03]   | `ZIRBANA_DB_READ_URL` | Server, as read-only | Code that must not write                                                  |

PgBouncer lends a server connection for one transaction, so session state is gone in the next one. Statements a driver prepares through the protocol keep working. Read URLs reach the same server as the others and take no load off it.

Apply divides the connections of a server among its databases. Both logins of a database get one direct connection for each running copy of the app's processes, one for each copy a release starts beside them, and `limits.reservedConnections` more, which is 1 unless stated. Pools share the rest by number of copies. Apps that open more direct sessions take them from their own pool, and PostgreSQL refuses a session past the login's total. When a database has no pooled connection left, apply refuses it. Raise `max_connections` or give the database another server.

When the server has too few direct connections for the copies a release starts, the plan counts those copies under `release` and names the `max_connections` that serves all. The release still starts them, and one that connects directly can fail. Copies that use the pool are not affected.

## [02]-[LOGINS]

App `shop` with resource `db` gets the database `shop_db` and these logins:

| [INDEX] | [LOGIN]         | [EXISTS]               | [RIGHTS]                                                                                     |
| :-----: | :-------------- | :--------------------- | :------------------------------------------------------------------------------------------- |
|  [01]   | `shop_db`       | Always                 | Read and write rows, use sequences, call functions, refresh materialized views               |
|  [02]   | `shop_db_read`  | Always                 | Read tables and sequences, call `STABLE` or `IMMUTABLE` functions, except `SECURITY DEFINER` |
|  [03]   | `shop_db_owner` | With `structure`       | Own the database and its objects, for apply alone                                            |
|  [04]   | `shop_db_mover` | With queues or streams | Deliver [messages](jobs-and-streams.md) from the schema `jobs`                               |

Without `structure`, `shop_db` owns the database. Apps can then create their own tables, and a migration tool can run as a [`release` task](processes.md). With `structure`, the app can neither create a table nor `TRUNCATE` one. Row security policies then bind it, while an owner bypasses its own policies by default.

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

Choose `structure` before the database holds objects. Apply refuses to add it once the app created tables, and to remove it from a database that has it. `adopt` applies it to a database that Zirbana did not create.

### [03.1]-[FOLDER]

Files at the top of the folder run in the order of their names, one statement after the other, on a temporary server with the same settings, collation and extensions. Zirbana compares the resulting objects with the live database.

- Statements that write rows, or change grants or settings, are refused by file. On a server that does not exist yet, the first apply refuses them
- Fill a new database with a [`seed` task](processes.md), and change the rows of a live one with a `release` task
- `CREATE EXTENSION` is refused. State the extension under `extensions`
- [Some kinds](../../crates/databases/postgres/README.md#03-declared_schemas), such as publications, are refused. Ones created by hand stay

### [03.2]-[PLAN]

To find the tables a change locks, Zirbana runs it on the temporary server against a copy of the live schema:

| [INDEX] | [INTERRUPTION] | [CONDITION]                                                                  |
| :-----: | :------------- | :--------------------------------------------------------------------------- |
|  [01]   | `none`         | No statement blocks reads or writes                                          |
|  [02]   | `queries`      | Reads wait for a brief lock at most, or writes alone wait                    |
|  [03]   | `service`      | Table is rewritten or read through under a lock that stops reads             |
|  [04]   | `unknown`      | Server does not run, replay failed, or an updated extension's script decides |

That copy has no rows, so some failures show only in the apply: a `NOT NULL` column without a default on a table with rows, a value the new type cannot hold, or duplicates under a new unique index. For a new database, the plan lists the files and does not run them.

### [03.3]-[EXECUTION]

1. New enum values are added and unusable indexes dropped, one by one
2. Everything else that needs no scan runs in one transaction. A change that only adds new objects, as the first one does, commits every 64 statements
3. Indexes build and constraints validate one by one, while reads and writes continue

Some work cannot run beside writes and stays in the transaction: exclusion constraints, indexes on partitioned tables, column types that rewrite the table, and materialized views, which are built again when their query changes.

PostgreSQL holds a lock on each new table until its transaction commits, and 2,000 tables in one can exceed `max_locks_per_transaction`. Commits in between let a folder of thousands of tables through without a change of that setting. Nothing uses the new objects yet, and they are created in the order they need each other, so a stopped change continues with the next apply. A change that also alters or drops something stays whole. If it exceeds the setting, PostgreSQL names it and nothing has changed. Add the new tables in an apply of their own then.

`lockTimeout` bounds how long each statement waits for a lock that blocks the app, 3 seconds unless stated. Other queries on the table queue behind that wait. When it runs out, the apply fails and you repeat it. Index builds and validations block nobody, so they wait for the transactions that were open when they began, without that limit.

### [03.4]-[LOSSES]

Apply refuses a change that loses data, or shows rows to more readers, until `allow` names its kind. That refusal names each kind and object, as in `requires approval of drop-column at public.orders.note`.

- Allowed kinds cover every object of the database, at every apply, until you remove them from `allow`
- Renamed tables and columns count as a drop and a new, empty object. Allowing the drop deletes the values
- `alter-column-type` casts every value of a column. Casts cut values without an error: `varchar(10)` keeps 10 characters, and `date` loses the time
- `restart-sequence` restarts a sequence when its position lies outside its new limits
- `expose-rows` shows rows to more readers: row security goes or is no longer forced, a view loses `security_invoker`, a restrictive policy goes or changes, a permissive one that reads comes or changes, or a function they call changes
- Tables that stop inheriting drop the columns, constraints and indexes they had from that parent, unless their own statement names them. Columns need `drop-column`
- Indexes, constraints, views, functions, triggers and permissive policies that the folder lacks are dropped without `allow`, those made by hand too
- Some changes stay refused whatever `allow` says, such as removing an enum value while a column uses the type

To rename a column, deploy the new one with code that writes both. In the next release, copy the former values in a `release` task and read the new column. Drop the old one once no running version uses it.

### [03.5]-[ORDER_AND_FAILURE]

Schemas change before the new version of an app starts. Its former version runs on the new schema until it is replaced, or for longer when the rollout fails. After a schema change, [rollback](releases.md#05-rollback) refuses the releases before it.

Add what new code needs in the same apply. Drop a column in an apply of its own, after the code that used it is gone.

| [INDEX] | [APPLY_STOPPED]                  | [DATABASE_HOLDS]                                                            |
| :-----: | :------------------------------- | :-------------------------------------------------------------------------- |
|  [01]   | Before the transaction committed | Former schema, with new enum values at most. A first one holds some tables  |
|  [02]   | While an index was built         | New schema with an invalid index. Unique ones can already refuse duplicates |
|  [03]   | While a constraint was validated | New schema with a constraint that binds new rows and not the old ones       |

All schema changes of one server have 45 minutes together, after which the apply fails. In each case the new version of the app does not start. Correct the rows or the files, then repeat the apply. It compares again and does what is left, which includes building an invalid index anew.

## [04]-[SERVER]

### [04.1]-[MEMORY]

On a named machine, a server gets 512 MiB and an equal share of the memory that no workload claims. `shared_buffers` takes 25% of that, `effective_cache_size` 75% and `maintenance_work_mem` 6%. Processes without `memory` claim nothing, so state it for those beside a database, or both compete for it. Memory that other projects or programs of the machine hold is not taken off, as each change of it would restart the server. State `shared_buffers` where projects share a machine.

Shares change when a workload or server joins or leaves the machine. They are rounded down in steps of 6 to 12%, so most small changes restart nothing. Settings you state take precedence. Local servers keep PostgreSQL's own defaults.

### [04.2]-[SETTINGS]

`postgres` in the options of an environment or of `local` holds settings for all of its servers. `settings` on a database holds defaults for its sessions, and refuses settings that belong to the server.

- `idle_in_transaction_session_timeout` ends a session after one idle minute in a transaction. Both levels accept another value, or `0` for none
- Temporary files of all databases share half of the free disk, divided among their sessions. Queries past their part fail
- `limits.tempFilePercent` gives one database its own percentage of the free disk
- Changed database settings reach pooled connections with the apply, and direct sessions once they reconnect

### [04.3]-[RESTARTS]

Restarts end the sessions of every database on the server. Plans state the interruption `service` and name the settings, as in `restart for shared_buffers`. These changes cause one:
- Another step of the memory share
- Server settings PostgreSQL reads at its start, such as `max_connections`
- First use of an extension that loads at the start, such as `pg_stat_statements`, `pg_cron`, `pg_textsearch` or `vchord`
- First use of a spatial extension, which needs the image with PostGIS
- Engine releases with another PostgreSQL image

## [05]-[EXTENSIONS]

This [image](../../images/postgres/image.nix) shows the extensions a server on a machine holds. Dependencies come with the extension you list. `timescaledb`, `pg_repack` and `pg_squeeze` are not in it and are refused.

- Extensions without a version follow the server's default. Newer images update them, and the plan calls the interruption `unknown`
- After such an update, indexes and stored values that the extension computed stay as they were. Plans list the indexes under `outdatedIndexes`
- `zirbana reindex production` rebuilds the listed indexes beside reads and writes. `--instance` and `--database` select one database
- Read the release notes of the extension for whether its indexes need that
- PostGIS is at 3.7.1 in the image. Its [notes](https://github.com/postgis/postgis/blob/3.7.1/NEWS) ask to `REINDEX` some `geography` indexes
- Lines and areas with a vertex at ±180° or a pole need `UPDATE t SET g = g::geometry::geography` before that `REINDEX`
- Generated columns and materialized views can hold values from before the update. No list shows them, so write or refresh them yourself
- `pg_cron` and `pg_net` work in one database of a server. Another database is refused, also after the first one stopped asking
- Extensions you no longer list stay installed with their data and libraries
- When a new image sorts text differently, apply rebuilds the affected indexes beside reads and writes
- Rebuilding the index of an exclusion constraint blocks its table

## [06]-[HOSTED_SERVERS]

`hosted` on an environment or an instance orders a server at a supplier. It has one node and the newest major version offered, unless the instance states `major`. Logins, grants, extensions and database settings work as above.

| [INDEX] | [CHOICE]                                                                    | [SERVER]           | [POOL_URL_REACHES]       |
| :-----: | :-------------------------------------------------------------------------- | :----------------- | :----------------------- |
|  [01]   | `digitalocean.postgres({ region, size })`                                   | Managed PostgreSQL | Pool in transaction mode |
|  [02]   | `aws.rds({ region, class })`                                                | RDS                | Server                   |
|  [03]   | `google.cloudSql({ project, region, tier })`                                | Cloud SQL          | Server                   |
|  [04]   | `azure.flexibleServer({ subscription, region, resourceGroup, tier, size })` | Flexible Server    | Server                   |

Suppliers without a pool leave pooling to the driver of the app, and PostgreSQL refuses a session past the share of its login. No order was ever sent to a real account of AWS, Google Cloud or Azure, so try one before you depend on it.

DigitalOcean and RDS name the login of the administrator. For Cloud SQL and Azure, the engine draws its password before the order and keeps it in the state. Servers it did not order are refused there under `existing` and `adopt`, as nobody tells their password.

### [06.1]-[ADMISSION]

Machines of the environment that run an app of the server can connect to it, and nobody else. The engine admits them itself: a Droplet by its ID at DigitalOcean, any other machine by its public IPv4 addresses. Those of releases it can still return to stay admitted, so an app that moves keeps its connection.

`admits: ['203.0.113.0/24', 'runner']` adds IPv4 ranges, and the public address of the computer that applies.

- Changes show in the plan as `accepts` and `closes`, also after somebody edited the rules at the supplier. The next apply undoes such edits
- For its own work the engine admits its address and withdraws it afterwards, so its address can change between runs. `destroy` does so while it plans. It asks `checkip.amazonaws.com` for the address
- When a run is killed in between, its address stays until the next apply closes it, which the plan shows
- `runner` keeps the address admitted between runs, as for `psql` on your computer. Every apply replaces it with the present one
- Machines without a public IPv4 address are refused until `admits` states a range. State the address they connect from, such as that of their gateway
- DigitalOcean opens a cluster without rules to everybody. When no machine uses it and `admits` is empty, the engine leaves its own address as the only rule
- `0.0.0.0/0` admits every address, and the plan notes that passwords and TLS alone protect the server then
- `adopt` closes everything else that could connect, and the plan names it. `existing` changes no rule, and refuses a range of `admits` that the server shuts out

RDS admits by security group and has no `admits`. `securityGroups: ['sg-0a1b']` names groups you made, and one of them has to admit the machines and the computer that applies. Without it, the server joins the default group of the VPC, which admits its own members alone.

### [06.2]-[CONNECTION]

Apps connect through the public address. Their containers hold the certificate authority of the server as `/etc/ssl/<instance>.pem`, and each URL ends in `sslmode=verify-full&sslrootcert=` with that path. Cloud SQL is reached by an IP address, which its certificate does not name. Its URLs state `verify-ca`, and the authority belongs to that server alone. For Azure the engine has no authority, so its URLs state `require`, which encrypts and does not verify the server. Drivers that ignore both, such as `tokio-postgres`, need the file in their own TLS settings.

| [INDEX] | [REQUEST]                                | [RESULT]                                                                            |
| :-----: | :--------------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | `structure`, queues or streams           | Refused. App or migration tool creates the tables                                   |
|  [02]   | Extension on a server not yet ordered    | Refused before the purchase. Apply without it, then add it                          |
|  [03]   | Another size                             | Resizes the server, which interrupts connections. Nodes stay                        |
|  [04]   | Another supplier, region, account, major | Refused, as is a move to or from a machine                                          |
|  [05]   | `postgres` settings of the environment   | Not applied                                                                         |
|  [06]   | Deletion of the server                   | Deletes the backups at DigitalOcean. The others keep a last copy                    |
|  [07]   | Return to a backup or a time             | [`backup restore`](backup-and-movement.md#051-hosted_databases) orders a new server |

Plans do not read databases on a hosted server, so a change to one has the interruption `unknown`.

## [07]-[NAMED_QUERIES]

[Named queries](../SHAPE.md#03-app_access) get their types from PostgreSQL. Generation parses each statement and does not run it, so missing rights and refused values show only when the app runs the query.

- Transforms of a Postgres.js client do not apply, and columns keep their SQL names
- Dates of `infinity` arrive in Node as the number `Infinity`, which the type `Date` leaves out
- Psycopg cursors with `row_factory=class_row(queries.db.SearchRow)`, and `class_row` from `psycopg.rows`, return rows with typed columns

## [08]-[NOT_BUILT]

Nothing runs a standby, fails over, streams changes or moves a server to another major version. These decisions hold for whoever builds them and the missing parts of schema changes:
- Renames are stated as a mapping from the former name. Guesses from similar columns can put values under the wrong name
- Schemas on hosted servers are compared in a scratch database on the same server, which the engine creates for the plan and drops after it
- Versions, extensions and collations match there. A server started elsewhere lacks the supplier's extensions, and can sort text differently
- Standbys are promoted only after the former primary can no longer write. Neither an expired claim nor a lost connection proves that
- Read URLs move to a replica only where the definition accepts its lag. Readers of their own writes wait for them or use the primary
- Change streams acknowledge a commit after the consumer stored it. After a lost slot they start again from a snapshot
- Replication slots limit the log they retain, as a stopped consumer otherwise fills the primary's disk
- Major upgrades keep the former server. After the first write to the new one, the way back is a reverse transfer or a restore
