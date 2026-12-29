# [POSTGRESQL]

`postgres()` gives an app a database and its logins. Declare schema, extensions and session defaults on the request. Select a server in the environment. The [PostgreSQL library](../../crates/databases/postgres/README.md) can observe, plan and reconcile a server without a project.

## [01]-[DATABASE_AND_CONNECTIONS]

Each request gets a PostgreSQL 19 container with a data volume and PgBouncer by default. Databases on one [`instance`](../SHAPE.md#012-environments) keep separate logins, session defaults and data. They share memory, disk, connections and restarts. The server has one copy of the data. After disk loss, [select an archive](backup-and-movement.md#03-failure_and_retention) for each database and follow [recovery](backup-and-movement.md#05-recovery).

For resource `db`, [generated access](../SHAPE.md#03-app_access) reads the following URLs. [Hosted servers](#06-hosted_servers) differ in pooling and TLS.

| [INDEX] | [VARIABLE]            | [REACHES]            | [USE]                                                                     |
| :-----: | :-------------------- | :------------------- | :------------------------------------------------------------------------ |
|  [01]   | `ZIRBANA_DB_POOL_URL` | PgBouncer            | Queries and short transactions                                            |
|  [02]   | `ZIRBANA_DB_URL`      | Server               | `LISTEN`, `SET`, advisory locks, temporary tables and other session state |
|  [03]   | `ZIRBANA_DB_READ_URL` | Server, as read-only | Code that must not write                                                  |

PgBouncer lends a connection for one transaction and supports statements prepared through the PostgreSQL protocol. The read URL reaches the primary with a reader login.

Zirbana budgets one direct session per app copy for each of the writer and reader logins, with `limits.reservedConnections` extra sessions each (one by default). Each [direct queue sender](jobs-and-streams.md#01-declaration) gets a separate producer role on the receiver's database. Its direct budget is one connection per sender copy, with a minimum of one per role. PgBouncer counts the sender's clients separately from the receiver's.

PostgreSQL's `max_connections` and PgBouncer's file descriptor budget both limit capacity. The engine accounts for server reservations, administration, readers, schema owners, queue producers and relays before dividing the remaining sessions in proportion to each database's copy count plus one. Each share covers direct writer sessions, extra copies during release and pooling. The database needs at least one pooled connection or planning refuses it.

During a release the engine budgets extra direct sessions for writers first, then readers. For an existing database the plan reports shortfalls by login and the required `max_connections` when known. Direct and pooled sessions share a login's PostgreSQL limit. Extra copies can start and then fail to connect. When the pooler's file descriptor budget limits capacity, raising `max_connections` alone cannot help. Give new requests a separate server.

## [02]-[LOGINS]

App `shop` with resource `db` gets database `shop_db`. Run `zirbana connect app:shop/database:db production` to open `psql` as the app. [Credential rotation](security.md#041-rotation) changes the login that assumes a role. Use the generated URLs to follow it.

| [INDEX] | [ROLE]          | [EXISTS]          | [RIGHTS]                                                                                    |
| :-----: | :-------------- | :---------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | `shop_db`       | Always            | Read and write rows, use sequences, call functions, refresh materialized views              |
|  [02]   | `shop_db_read`  | Always            | Read tables and sequences, call `STABLE` or `IMMUTABLE` functions unless `SECURITY DEFINER` |
|  [03]   | `shop_db_owner` | `structure`       | Own the database and its objects for schema changes                                         |
|  [04]   | `shop_db_mover` | Queues or streams | Deliver [messages](jobs-and-streams.md) from the schema `jobs`                              |
|  [05]   | `shop_db_write` | Grant to `write`  | Read and write rows for [other backends](security.md#051-other_backends), without a login   |

Without `structure`, the writer owns the database, can create tables and normally bypasses row security on its own tables. With `structure`, policies bind the writer, which can create temporary tables but cannot create permanent tables or `TRUNCATE` them. [`existing`](definition.md#031-databases_and_buckets) grants access to another owner's tables. Use `adopt` to take ownership.

After rotation, plans report the issued login separately from the original role. A replacement login needs a direct grant to inherit and assume its role without administering it. A missing grant or a password mismatch makes the login appear inactive. Plans report other restrictions separately.

`apply` restores managed grants and passwords. Replacement logins receive their role's connection limit and session defaults. The engine removes other memberships, direct database grants and obsolete settings from those logins. It asks PgBouncer to reconnect affected sessions.

On a self-hosted server, the recorded PostgreSQL system identifier binds database inspection, changes, removal and login rotation to that cluster. Queue administration uses the same identity on the session that runs the operation. [Recovery](backup-and-movement.md#051-databases) also identifies the reviewed destination by cluster and database OID. Recreating a database under the same name can invalidate the plan. The archive can come from a different cluster.

[Local sessions](development.md#02-what_stays) leave credentials and data with the checkout. If deployment state is lost, [recover access](backup-and-movement.md#051-databases) from the surviving server.

In a named environment, removing a request and applying the whole definition retires its logins and ends their sessions on a shared server. An unused self-hosted server stops and retains its volume. Restoring the request reopens the database.

Preview deletion with `zirbana destroy production --delete app:shop/database:db`. Add `--apply` to delete the database. Deleting the last database on a retired server can remove its implicit volume. Delete a [declared volume](machines.md#051-volumes) separately.

## [03]-[DECLARATIVE_SCHEMA]

`structure` names a folder of SQL declarations for the desired catalog. Edit the files to change it. The engine compares catalogs and runs the resulting DDL in dependency order on the app database.

```ts
import { app, backend, node, postgres } from 'zirbana';

const shop = app('shop', node('./shop'), {
    resources: { db: postgres({ structure: { folder: './sql', lockTimeout: '10s' } }) },
});

export default backend('store', shop);
```

Choose `structure` before the app creates objects. Only adoption can bring an existing unmanaged schema under `structure`. Removing it from a managed database fails.

`zirbana up` [watches the folder](development.md#011-edits), including files Git ignores. `zirbana exec app:shop -- <command>` applies the schema before running the local command. For a named environment, use `zirbana plan production` and `zirbana apply production`.

### [03.1]-[FOLDER]

`folder` is relative to the app's source directory. Capture follows links and includes SQL files that Git ignores. Nested SQL files and suffixes such as `.SQL` cause a refusal. Keep declarations at the top level with the suffix `.sql`. A [named run](releases.md#03-interruption) uses the files captured at submission. Submit a new run after fixing a file.

Schema evaluation runs files in filename order as the schema owner on a temporary server.

- Schema evaluation refuses detected row writes and changes to grants or settings and names the file
- Declare sequence settings in the schema. After each file, the engine flags owner sequences marked called or away from their declared starts
- Use a [`seed` task](processes.md) for initial data and a `release` task for changes to rows or sequence positions
- Declare extensions under `extensions`. The engine refuses `CREATE EXTENSION` in the folder
- [Unsupported declarations](../../crates/databases/postgres/README.md#03-declared_schemas) like publications fail. Existing ones stay

### [03.2]-[PLAN]

For a new server, the schema plan lists only filenames. The engine evaluates the SQL once `apply` starts the server. A failed read of an existing server or database appears separately.

For a new database on a running server, the engine reads `template1`. It reproduces the template catalog on a temporary server with the running image, locale, settings and extensions. It creates the requested roles there and applies pending database settings and extension changes. If the catalog differs or the SQL fails, the engine refuses the request before creating the real roles and database.

Plans show the first schema changes and hazards. A saved plan fixes those steps and the target catalog. If a database disappears, a saved plan to update it cannot recreate it.

For an existing database, the engine compares the live catalog with the objects the files declare under the requested settings and extensions. It can skip the temporary server when the SQL filenames and bytes, live definitions and server inputs match the last successful apply and no setting or extension change is pending.

Lock rehearsal runs only for changes to an existing, nonempty schema. The engine uses a copy without rows and the extensions the running image can resolve. A new image can change the result.

| [INDEX] | [INTERRUPTION] | [CONDITION]                                                                |
| :-----: | :------------- | :------------------------------------------------------------------------- |
|  [01]   | `none`         | No reported lock blocks reads or writes                                    |
|  [02]   | `queries`      | Lock blocks writes alone or blocks reads during a definition change        |
|  [03]   | `service`      | Scan or rewrite holds a lock that stops reads                              |
|  [04]   | `unknown`      | Comparison or lock rehearsal failed, or an installed extension will update |

Unresolved schema comparisons or lock rehearsals prevent saving an executable plan. Rehearsal cannot expose failures that depend on stored rows. A populated table can reject a new `NOT NULL` column without a default, values can fail a cast and duplicates can prevent a unique index.

### [03.3]-[EXECUTION]

After preparing the database, `apply` reads the live catalog again to determine the remaining work.

1. Add enum values and remove obsolete invalid indexes in separate statements
2. Apply dependent schema changes in a transaction. Additions confined to new top-level objects commit in groups of up to 64 statements
3. Build eligible indexes concurrently and validate eligible constraints separately

After executing changes, the engine compares the catalog again and asks PgBouncer to reconnect. It does not wait for active transactions to release their connections. On success the engine records the declaration digest and a separate catalog fingerprint in the database. The digest covers SQL filenames and bytes.

Exclusion constraints, indexes on partitioned tables, table rewrites and rebuilt materialized views can block queries. Their lock effects appear in the rehearsal.

PostgreSQL holds object locks until commit. A transaction that exceeds the lock table's capacity rolls back. Apply large additions separately from changes that alter or drop existing objects.

`lockTimeout` limits each lock wait in a transaction group to 3 seconds by default. Queries can queue behind that wait. Concurrent index operations and separate constraint validations run without that limit.

### [03.4]-[LOSSES]

Schema plans identify refused losses and increases in row access by kind and object, for example `drop-column at public.orders.note`. Adding `'drop-column'` to `structure.allow` permits every matching change in the database on every apply until you remove it. [Protection](definition.md#022-protection) does not override that choice.

- Renaming a table or column in a declaration creates an empty replacement and drops the former object if allowed
- Dropping or replacing an ordinary or stored generated column on a retained table requires `drop-column`
- Virtual columns store no values. Conversion to an ordinary column creates a replacement without copying computed values
- `alter-column-type` casts the values. A cast to `varchar(10)` can silently keep only 10 characters. A cast to `date` loses the time
- `restart-sequence` covers a position outside new bounds, even after `setval` with `false` moves the next value away from the start
- Tables that stop inheriting lose inherited definitions absent from their own declaration
- Indexes, constraints, views, functions, triggers and permissive policies absent from the desired catalog can be dropped without `allow`
- `allow` cannot enable unsupported changes like removing an enum value while a column uses the type

Remove the declared expression to convert a stored generated column to an ordinary one. [`DROP EXPRESSION`](https://www.postgresql.org/docs/19/sql-altertable.html) keeps existing values and stops computing new ones.

`expose-rows` covers disabling row security or removing `FORCE ROW LEVEL SECURITY`. On a table with row security, the engine compares the roles and `USING` conditions of `SELECT` and `ALL` policies. It flags a new permissive condition, the loss of a restrictive one or a change to a routine an existing policy directly references. The plan lists the writer and reader roles under `schema.select`. This comparison cannot determine which rows a user will see.

PostgreSQL normally applies the [view owner's policies](https://www.postgresql.org/docs/19/sql-createview.html). A new or changed view using its owner's rights requires `expose-rows` when it directly references a table with row security. This includes materialized views and unchanged views that gain their first such dependency. Use `security_invoker` on an ordinary view for the caller's rights. Removing `security_invoker` or `security_barrier` also requires `expose-rows`.

### [03.5]-[ORDER_AND_FAILURE]

Schemas change before new copies start. Former copies use the changed schema during rollout and after a failed release. [Rollback](releases.md#05-rollback) leaves committed schema and data changes in place. It can still change database settings and extensions.

Rollback uses the applied schema independently of the checkout's SQL files. For a returning app, the release's declaration digest must match the deployment record and the database's recorded digest. Even a deployed change to a SQL comment can block rollback.

Live catalogs must also match the fingerprint recorded in the database. A missing fingerprint, a manual change to a table definition or a partially committed schema change can block rollback. The fingerprint excludes row data and current sequence positions. To run earlier declarations again, apply them as a new release.

To rename a column, add the new column and deploy code that writes both. Once every writer does, copy missing values in a `release` task and switch reads. Drop the old column after all code that uses it has retired.

| [INDEX] | [APPLY_STOPPED]                 | [DATABASE_HOLDS]                                                      |
| :-----: | :------------------------------ | :-------------------------------------------------------------------- |
|  [01]   | Before a transaction commits    | Earlier commits, including separate enum additions and index removals |
|  [02]   | During a concurrent index build | Earlier commits and possibly an invalid index                         |
|  [03]   | During constraint validation    | Constraint applies to new writes. Existing rows await validation      |

If a DDL statement fails, the engine reports the statement and its error. A fresh comparison lists the remaining SQL, confirms a match or explains why the remaining work is unknown. The [library](../../crates/databases/postgres/README.md#03-declared_schemas) exposes this result in `PostgresError::SchemaApply`. A failure between statements can identify only the planned changes. A PgBouncer reconnect error appears alongside the original failure.

Execution or reconnect errors prevent recording the new fingerprint and starting the new app version, even when the catalog matches. A [worker interruption](releases.md#031-results) can prevent the comparison or its report. Earlier commits remain. An [invalid unique index](https://www.postgresql.org/docs/19/sql-createindex.html) can already reject duplicates. Correct the cause and rerun `apply`. It rereads the catalog and can rebuild the index.

To resume a saved plan for a live schema, the remaining groups must match the end of the reviewed sequence. The engine compares the target catalog and the recorded definitions of objects at risk. New hazards, new locks or a change in lock order require another plan. If the first remaining step builds an index, it can discard a matching invalid index before retrying.

## [04]-[SERVER]

### [04.1]-[MEMORY]

Placement reserves 512 MiB for each PostgreSQL instance without a memory declaration. On a named machine, these instances divide the remaining memory after workload reservations and the memory limits of other projects' containers. Placement uses current memory pressure to decide whether the workloads fit. Changes in free memory alone leave PostgreSQL settings unchanged.

Set `memory` and `cpus` on an instance to limit its server container. The engine rounds the budget down to avoid restarts for small changes. It sets `shared_buffers` to 25%, `effective_cache_size` to 75% and `maintenance_work_mem` to one sixteenth of the budget, bounded between 64 MiB and 2 GiB. Explicit settings take precedence. Local servers without a memory budget keep PostgreSQL's defaults.

### [04.2]-[SETTINGS]

`postgres` in environment options or in `local(...)` sets startup defaults. Instance `settings` override them. Set `volume` on the instance to mount its data directory on a declared volume. Use `settings` on the database request for session defaults. The engine reserves settings needed to start and manage the server.

- `idle_in_transaction_session_timeout` defaults to one minute. Set it to `0` to allow an idle transaction to continue
- By default the engine divides half the measured free disk among sessions for temporary files
- `limits.tempFilePercent` gives one database its own percentage to divide. Queries over their session's limit fail
- Apply reconnects pooled sessions to change their defaults. Direct sessions take the changes on reconnect

### [04.3]-[RESTARTS]

Restarts end sessions for every database on the instance. Plans report `interruption: service`. A new image or startup setting can trigger one. Examples include changed `shared_buffers` or `max_connections`, the first preload of `pg_stat_statements`, `pg_textsearch` or `vchord`, and a switch to the image with PostGIS.

## [05]-[EXTENSIONS]

List extension names under `extensions`, or use `{ name, version }` to pin a version. The [bundled images](../../images/postgres/image.nix) supply PostgreSQL 19 and standard or spatial extensions. The server catalog resolves versions, update paths and dependencies. The images omit `timescaledb`, `pg_repack` and `pg_squeeze`.

- Unpinned extensions follow the default in the server catalog. Plans report an extension update's interruption as `unknown`
- Plans can list indexes that depend on an updated extension under `outdatedIndexes`
- `zirbana reindex` rebuilds outdated indexes locally. Use `zirbana reindex production` for a deployment on your machines
- Pass `--instance` and `--database` together to select one database
- Reindexing an exclusion constraint can block its table
- Extension updates leave generated values and materialized views as stored. Follow the extension's release notes for rewrites and refreshes
- `pg_cron` and `pg_net` each bind to one database per server. That binding stays with a retained database
- Extensions left out of later definitions remain installed with their data and libraries
- Collation version changes make `apply` rebuild affected indexes

For [PostGIS 3.7.1](https://github.com/postgis/postgis/blob/3.7.1/NEWS), recast stored non-point `geography` values with a vertex at longitude ±180° or a pole before reindexing. Use `UPDATE t SET g = g::geometry::geography` on the affected rows.

In the library, `Server::repack` runs PostgreSQL 19's native [`REPACK`](https://www.postgresql.org/docs/19/sql-repack.html) concurrently. `Server::vacuum_priorities` reads autovacuum scores.

## [06]-[HOSTED_SERVERS]

`hosted` on a backend, environment or instance selects a managed PostgreSQL supplier. New orders use one node and the newest major in the offer unless the instance states `major`. The offer can differ from the bundled PostgreSQL 19, and the engine refuses servers before PostgreSQL 18. The engine keeps the recorded major and manages logins, grants and session defaults per database.

| [INDEX] | [CHOICE]                                                                    | [SERVER]           | [POOL_URL_REACHES]       |
| :-----: | :-------------------------------------------------------------------------- | :----------------- | :----------------------- |
|  [01]   | `digitalocean.postgres({ region, size })`                                   | Managed PostgreSQL | Pool in transaction mode |
|  [02]   | `aws.rds({ region, class })`                                                | RDS                | Server                   |
|  [03]   | `google.cloudSql({ project, region, tier })`                                | Cloud SQL          | Server                   |
|  [04]   | `azure.flexibleServer({ subscription, region, resourceGroup, tier, size })` | Flexible Server    | Server                   |

The pools of a DigitalOcean cluster share its connections. An `apply` of the whole environment divides them among its apps. An `apply` for one app leaves the pools of the others as they are and refuses a new pool while those hold every connection.

Where `poolUrl` reaches the server, pool connections in the app. The [managed databases library](../../crates/databases/managed-databases/README.md) exposes offers, server changes, backup lookup and restore without a project.

DigitalOcean supplies an administrator login. RDS supplies one when it manages the password. For Cloud SQL and Azure, the engine records the [administrator password](security.md#042-service_credentials) before ordering. It refuses `existing` and `adopt` without that record.

### [06.1]-[ADMISSION]

For suppliers with `admits`, the engine allows connections from machines used by apps and releases kept for rollback. DigitalOcean accepts Droplet IDs in the same account. Other machines use public IPv4 addresses.

`admits: ['203.0.113.0/24', 'runner']` adds a range and keeps the applying computer's public address between runs.

- Plans name the sources that gain or lose access. Before adoption, include every outside source that still needs access in `admits`
- For a machine without public IPv4, declare the range it connects from, for example its gateway's address
- For an otherwise empty DigitalOcean list, the engine keeps the operator's address to avoid opening the server to everyone
- Plans flag access from every IPv4 address (`0.0.0.0/0`), even when the rule stays unchanged
- `existing` leaves access rules in place and refuses a declared range they exclude

Database work can [add the operator's address](../../crates/databases/managed-databases/README.md#051-this_computer) temporarily, even during a deletion plan. The engine takes that address out again after success, failure, cancellation or timeout, and keeps rules that others added meanwhile. Cleanup can outlast the command deadline. If cleanup fails, the command reports it alongside any database error. An interruption can leave the temporary address until the next apply.

RDS uses `securityGroups`. Supply groups that grant access to the apps' machines and to the operator. Omitting the field uses the default group of the VPC. That group admits its own members, and the plan warns that its rules may admit others.

### [06.2]-[CONNECTION]

Apps reach the public endpoint over TLS. When the supplier returns a certificate authority, each app and container finds it at `/etc/ssl/<instance>.pem`, and a daemon at [a path of its own](processes.md#012-files). URLs use `verify-full` with a hostname and `verify-ca` with an IP address. Azure and DigitalOcean's Advanced Edition hold certificates of public authorities. Their URLs state `sslmode=verify-full&sslrootcert=system`, so the program needs the public roots and gets no file. The engine checks the same certificate before it signs in, also to read metrics. If a supplier does not say who issued its certificate, URLs use `require`, which encrypts the connection without authenticating the server. Drivers that do not load the authority from the URL need it in their TLS configuration.

| [INDEX] | [REQUEST]                                | [RESULT]                                                                            |
| :-----: | :--------------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | `structure`, queues or streams           | Refused. Apps can create tables in a database they own                              |
|  [02]   | Extension on a server not yet ordered    | Checked at RDS before purchase. Elsewhere, declare it once the server runs          |
|  [03]   | Another size                             | Resizes the server and interrupts connections. Node count stays the same            |
|  [04]   | Another supplier, region, account, major | Refused, as is a move to or from a machine                                          |
|  [05]   | `postgres` settings of the environment   | Self-hosted servers only                                                            |
|  [06]   | Deletion of the server                   | DigitalOcean deletes its backups. Other suppliers can retain copies                 |
|  [07]   | Return to a backup or a time             | [`backup restore`](backup-and-movement.md#052-hosted_databases) orders a new server |

Planning reads the supplier's server and access rules. Individual database changes report an unknown interruption as the planner does not read hosted catalogs.

Deletion requests a final RDS snapshot for a primary and a final Cloud SQL backup. RDS can retain automated backups on failure. Azure offers recovery for five days after removal. [Retained copies](../../crates/databases/managed-databases/README.md#02-suppliers) can incur charges.

## [07]-[NAMED_QUERIES]

Set `queries` to a folder in a Node, Python, C# or Rust app and run `zirbana generate`. PostgreSQL prepares each [named query](../SHAPE.md#03-app_access) as the app login in a temporary database with the declared schema and extensions. Preparation describes parameters and columns, and each `<name>.sql` becomes a function for the driver of the app. Privilege and data errors can first emerge when the app runs the query.

| [INDEX] | [APP]  | [DRIVER]    | [CALL]                                           | [LARGE_RESULT]                                      |
| :-----: | :----- | :---------- | :----------------------------------------------- | :-------------------------------------------------- |
|  [01]   | Node   | Postgres.js | `queries.db.search(sql, 'guestbook')`            | `queries.db.search(sql, 'guestbook').cursor(100)`   |
|  [02]   | Python | Psycopg     | `queries.db.search(connection, "guestbook")`     | `queries.db.search.stream(connection, "guestbook")` |
|  [03]   | C#     | Npgsql      | `Queries.Db.SearchAsync(source, "guestbook")`    | Reads rows as they arrive                           |
|  [04]   | Rust   | `sqlx`      | `db::search(Some("guestbook")).fetch_all(&pool)` | `db::search(Some("guestbook")).fetch(&pool)`        |

Calls on a connection with an open transaction run in it. `AsyncConnection` of Psycopg and `NpgsqlDataSource` work too.

One run reports every wrong file with its app and database, and changes no generated file while one is left:
- Statements that PostgreSQL refuses, with line and column. The others are still described
- Columns that share a name in one result. Give each its own with `AS`
- Files whose names become one in the language of the app, such as `find-user.sql` and `findUser.sql` in C#
- In Rust, types that `sqlx` reads only with a feature the app lacks, or not at all

Types say what the driver delivers. Columns can be null unless [PostgreSQL proves otherwise](../../crates/databases/postgres/README.md#061-statement_description). Parameters accept null, except those of a domain that refuses it. Enumerations have a type with their labels, and domains the type they are based on.

- In Node, `bigint` and `numeric` columns are strings. Settings of the client for types and names have no effect on a named query
- `Date` in Node holds milliseconds. Cast the column to `text` to keep microseconds, as a cursor for the next page needs
- `infinity` fails a query in Node that reads it as a `Date`
- Numbers inside JSON round where a double cannot hold them, in Node, Python and Rust
- Psycopg reads an `interval` as `timedelta`, in which a month has 30 days. Cast it to `text` to keep months
- C# reads `numeric` as `decimal` if its declaration needs 28 digits at most, and as `Queries.Numeric` otherwise
- Composite types and most types of extensions arrive as PostgreSQL's text. In Rust, the statement has to cast them to `text`
- A Python `datetime` with a time zone is refused for a `timestamp` parameter. One without a zone is read in the zone of the session for `timestamptz`
- `BigDecimal` of `sqlx` keeps the value of a `numeric` and not its number of decimal places. A 12.5 written back becomes 12.5000
- In Rust, write `$1::json` for a parameter of type `json`, as `sqlx` sends each document as `jsonb`

## [08]-[NOT_BUILT]

- Inspect an existing schema before adoption. Record exclusions so omitted objects do not become accidental drops
- Declare renames by former and new identity, including signatures of overloaded routines. Similar names cannot establish where data belongs
- Online backfills need a stable key order and progress committed with the rows. Keep both representations through the rollback window
- Record the objects and types each release needs so a compatible schema addition can permit rollback
- Retire partitions by declared age. Finish an interrupted concurrent detach before starting another
- Hosted schema plans need a temporary database on the selected server to match its extensions, settings and collation
- Give change streams a snapshot and matching WAL position. Acknowledge commits after the consumer stores them
- Bound slot retention to protect the primary's disk. A lost slot requires a new snapshot
- Major upgrades need the [movement protocol](backup-and-movement.md#08-not_built), including a retained source and an explicit cutover
- Plans do not refuse a hosted PostgreSQL older than 18 yet. The library does, so `apply` fails when it reads the server

Place standbys where they can survive loss of the primary. For acknowledged writes that must survive, wait for a [synchronous flush](https://www.postgresql.org/docs/19/warm-standby.html) there. Promotion requires proof that the former primary cannot write. After asynchronous replication, compare durable replica positions with known commits and report any uncertain loss.

Route reads to a replica only when the app accepts its lag. Capture a WAL position after the write commits. On a physical standby of the same system and timeline, use PostgreSQL 19's [`WAIT FOR LSN`](https://www.postgresql.org/docs/19/sql-wait.html) in `standby_replay` mode before taking the read snapshot. Use the primary on timeout or a change of timeline.
