# [POSTGRESQL]

`postgres()` gives an app a database and its logins. Declare schema, extensions and session defaults on the request. Select a server in the environment. The [PostgreSQL library](../../crates/databases/postgres/README.md) can observe, plan and reconcile a server without a project.

## [01]-[DATABASE_AND_CONNECTIONS]

Each request gets a PostgreSQL 19 container with a data volume and PgBouncer by default. Databases on one [`instance`](../SHAPE.md#012-environments) keep separate logins, session defaults and data. They share memory, disk, connections and restarts. The server has one copy of the data. After disk loss, [select an archive](backup-and-movement.md#03-failure_and_retention) for each database and follow [recovery](backup-and-movement.md#05-recovery).

For resource `db`, [generated access](../SHAPE.md#03-app_access) reads the following URLs. [Hosted servers](#06-hosted_servers) differ in pooling and TLS.

| [INDEX] | [VARIABLE]            | [REACHES]            | [USE]                                                                     |
| :-----: | :-------------------- | :------------------- | :------------------------------------------------------------------------ |
|  [01]   | `ZIRBANA_DB_POOL_URL` | PgBouncer            | Queries and short transactions                                            |
|  [02]   | `ZIRBANA_DB_URL`      | PgBouncer or server  | `LISTEN`, `SET`, advisory locks, temporary tables and other session state |
|  [03]   | `ZIRBANA_DB_READ_URL` | PgBouncer, read-only | Code that must not write                                                  |

All of them support statements prepared through the PostgreSQL protocol, and name a database of PgBouncer:
- `ZIRBANA_DB_POOL_URL` names `<name>~tx`, whose transactions share connections to the server that writes
- `ZIRBANA_DB_URL` names `<name>`, where each session keeps a connection to that server until it ends
- `ZIRBANA_DB_READ_URL` names `<name>~ro` and has a reader login
- It leads to the nearest [standby](#044-standbys) within [`maxStaleness`](../SHAPE.md#012-environments), or to the writer without one
- Apps that share a database read by the strictest `maxStaleness` among them, and at the writer once one of them states none

Each machine whose programs use the instance gets a PgBouncer of its own, and their URLs lead there:
- It takes the logins of every app on the instance, so a copy can move between these machines. Connections of a login are divided among them
- Copies that start on a machine without a PgBouncer wait until it stands there, also when the controller has just ordered that machine
- Other PgBouncers give up their part of the connections first, and `max_connections` stays as it is
- While a deployment holds the instance, such a copy waits for the end of the deployment
- `apply` for selected apps brings every PgBouncer of the instance up to date, and names a machine it cannot reach
- One that nobody could reach during a change gets the present logins, and new sessions, before the next copy starts there
- Machines keep their PgBouncer until an `apply` of the whole environment finds no program there that uses the instance

Programs in a cluster and apps of [other backends](security.md#051-other_backends) have none beside them. They use the one on the machine of the server, and their `ZIRBANA_DB_URL` leads to the server itself. So does that of a program on a development computer, where PgBouncer runs beside the server.

Apps connect without TLS to the PgBouncer of their machine, on the machine of their server and over a [mesh](networks.md), which encrypts by itself. When an app of the environment, or of a backend with a grant, reaches the server from another machine over any other network, the server gets a certificate from the environment. PostgreSQL and the PgBouncer beside it then answer on the ports they had:
- PgBouncers of other machines check that certificate, so nothing changes for the apps there
- URLs of apps without a PgBouncer beside them ask for `verify-full`, so clients check the address they dial against the authority of the environment
- On that network, both refuse a connection without TLS before they ask for a password
- Apps that run when the first certificate comes can connect without TLS until they get their new URLs
- Apps of [other backends](security.md#051-other_backends) can do the same, until the next `apply` here closes this way
- No certificate restarts the server or ends a session, neither the first one nor a renewal
- Each member of a replicated server has a certificate of its own, and members reach each other in the same way
- `connect` and backups come from the machine of the server, so nothing changes for them
- [Relays](jobs-and-streams.md#023-between_machines) on another machine use TLS as apps do

Zirbana budgets one session per app copy for the writer login, and `limits.reservedConnections` extra ones for writer and reader each (one by default). Transactions and readers share connections, which count for as many machines as can have a copy at once. Each [direct queue sender](jobs-and-streams.md#01-declaration) gets a separate producer role on the receiver's database. Its direct budget is one connection per sender copy, with a minimum of one per role. PgBouncer counts the sender's clients separately from the receiver's.

PostgreSQL's `max_connections` and PgBouncer's file descriptor budget both limit capacity. The engine accounts for server reservations, administration, readers, schema owners, queue producers and relays before dividing the remaining sessions in proportion to each database's copy count plus one. Each share covers direct writer sessions, extra copies during release and pooling. The database needs at least one pooled connection or planning refuses it.

During a release the engine budgets an extra session for each copy it starts. For an existing database the plan reports shortfalls by login and the required `max_connections` when known. Direct and pooled sessions share a login's PostgreSQL limit. Extra copies can start and then fail to connect. When the pooler's file descriptor budget limits capacity, raising `max_connections` alone cannot help. Give new requests a separate server.

## [02]-[LOGINS]

App `shop` with resource `db` gets database `shop_db`. Run `zirbana connect app:shop/database:db production` to open `psql` as the app. [Credential rotation](security.md#041-rotation) changes the login that assumes a role. Use the generated URLs to follow it.

| [INDEX] | [ROLE]          | [EXISTS]          | [RIGHTS]                                                                                       |
| :-----: | :-------------- | :---------------- | :--------------------------------------------------------------------------------------------- |
|  [01]   | `shop_db`       | Always            | Read and write rows, use sequences, call functions, refresh materialized views                 |
|  [02]   | `shop_db_read`  | Always            | Read tables and sequences, call `STABLE` or `IMMUTABLE` functions unless `SECURITY DEFINER`    |
|  [03]   | `shop_db_owner` | `structure`       | Own the database and its objects for schema changes                                            |
|  [04]   | `shop_db_mover` | Queues or streams | Deliver [messages](jobs-and-streams.md) from the schema `jobs`                                 |
|  [05]   | `shop_db_write` | Grant to `write`  | Read and write rows for [other backends](security.md#051-other_backends), without a login      |
|  [06]   | `shop_db_view`  | Grant             | Rights of `shop_db_read` for [other backends](security.md#051-other_backends), without a login |

Without `structure`, the writer owns the database, can create tables and normally bypasses row security on its own tables. With `structure`, policies bind the writer, which can create temporary tables but cannot create permanent tables or `TRUNCATE` them. [`existing`](definition.md#031-databases_and_buckets) grants access to another owner's tables. Use `adopt` to take ownership.

`adopt` hands over a database somebody made by hand, or one of another app, with all its objects. The former owners lose their rights there. Roles that hold rights of their own on its tables keep them and can still connect. Others who came in through `PUBLIC` cannot. Plans refuse an adoption that would take a role in use elsewhere: a superuser, or one with objects or rights in a second database. Take these away from the role first. A role the adoption brings in gets its new password, or loses its login, once the database is taken over, so its former program works on after a run that stopped before. The next `apply` finishes an adoption that was interrupted. The plan has everybody who loses a database under `formerOwners`, and under `logins` what changes for each login that another environment has through a grant.

After rotation, plans report the issued login separately from the original role. A replacement login needs a direct grant to inherit and assume its role without administering it. The state of a login names a missing grant (`membershipMismatch`) or another password (`drifted`), and a role of somebody else under its name (`foreign`). Plans list the attributes, memberships and databases of a role that nobody declared as separate fields, and say when a login has other session defaults than its role. A login of somebody else under the same name is refused before `apply` changes anything.

`apply` restores managed grants and passwords. What a managed role got from someone beside the owner goes as well. At a supplier, it stays where the administrator may not act for that person. Replacement logins receive their role's connection limit and session defaults. The engine removes other memberships, direct grants and obsolete settings from those logins. It asks PgBouncer to reconnect affected sessions.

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

`folder` is relative to the app's source directory. Capture follows links and includes the SQL files of every folder below it, also those that Git ignores. A [named run](releases.md#03-interruption) uses the files captured at submission. Submit a new run after fixing a file.

Schema evaluation runs files in the order of their paths as the schema owner on a temporary server.

- Schema evaluation refuses detected row writes and changes to grants or settings and names the file
- Files that open a transaction without ending it declare what they hold. The next file starts outside of it
- Declare sequence settings in the schema. After each file, the engine flags owner sequences marked called or away from their declared starts
- Use a [`seed` task](processes.md) for initial data and a `release` task for changes to rows or sequence positions
- Declare extensions under `extensions`. The engine refuses `CREATE EXTENSION` in the folder
- [Unsupported declarations](../../crates/databases/postgres/README.md#03-declared_schemas) like publications fail. Existing ones stay

### [03.2]-[PLAN]

For a new server, the schema plan lists only filenames. The engine evaluates the SQL once `apply` starts the server. A failed read of an existing server or database appears separately.

For a new database on a running server, the engine reads `template1`. It reproduces the template catalog on a temporary server with the running image, locale, settings and extensions. It creates the requested roles there, applies pending database settings and extension changes, and takes every step of the first deployment. If the catalog differs or a statement fails, the engine refuses the request before creating the real roles and database.

Plans show the steps of a schema change and its hazards. A saved plan fixes those steps and the target catalog. If a database disappears, a saved plan to update it cannot recreate it.

For an existing database, the engine compares the live catalog with the objects the files declare under the requested settings and extensions. It can skip the temporary server when the SQL filenames and bytes, live definitions and server inputs match the last successful apply, each release for which it kept something can still run, and no setting or extension change is pending. Partitions that are due are planned then too, without a comparison.

Changes are rehearsed step by step on a copy without rows. The copy holds the definitions, extensions, settings and invalid indexes of the live one, and has to equal it. Constraints and indexes of a partition or an inheriting table have their own names there too, as they keep them when a step detaches it. Tables whose partitions somebody else makes get one with the bounds of a real one. Extensions the image lacks are left out, and named when the comparison fails without them. Plans whose copy or rehearsal fails are refused with the step at fault, as nobody could say what it blocks. From the rehearsal, the plan states:
- What each step blocks, and whether it scans, builds, fills or rewrites an object of how many bytes
- Disk that rewrites and backfills need at most at one time. Plans are refused when a server of the environment has less
- Sizes of the tables as they are now, also when `apply` runs a saved plan. Steps that are done need no more space
- Tables that get an index and new materialized views, whose size PostgreSQL cannot tell before they are built
- Partitions the run creates, and tables whose declared partitions need more locks than the server has
- Whether each release that somebody still needs works with the database afterwards, and which unique keys and checks it loses
- What a [former name](#037-renames) takes no longer, in one sentence for each table, view, trigger and constraint
- App triggers that fire for each filled row: those marked `ENABLE ALWAYS` or `ENABLE REPLICA`, and all for updates if the login cannot silence them

PostgreSQL keeps locks until the commit, so a table waits for the longest work in its transaction. Objects that a needed release names stay until that release is gone, even with `allow`. Rollbacks get the same answer for the release they return to.

At an endpoint, objects that belong to another role refuse the plan when the change needs them, by their former name too. A schema of somebody else can take new objects where the login may create them, and only its owner can drop it.

| [INDEX] | [INTERRUPTION] | [CONDITION]                                                           |
| :-----: | :------------- | :-------------------------------------------------------------------- |
|  [01]   | `none`         | No reported lock blocks reads or writes                               |
|  [02]   | `queries`      | Lock blocks writes alone or blocks reads during a definition change   |
|  [03]   | `service`      | Scan, index build or rewrite holds a lock that stops reads            |
|  [04]   | `unknown`      | Comparison or rehearsal failed, or an installed extension will update |

Unresolved schema comparisons or rehearsals prevent any change. Rehearsal cannot expose failures that depend on stored rows. A populated table can reject a new `NOT NULL` column without a default, values can fail a cast and duplicates can prevent a unique index.

### [03.3]-[EXECUTION]

After preparing the database, `apply` takes a lock on its schema, reads the live catalog and the recorded renames, finds the step the database has reached and runs the ones after it. The rehearsal noted the state behind each step, so nothing is compared a second time. Someone else's change since the plan gives a state that no step reaches, and `apply` refuses it. Objects that an adoption left out of the schema are no part of these states, so their owner can change them. A plan that is applied again after it ended changes nothing.

At an endpoint, extensions and settings change behind the same lock, in one transaction before the first step. A refusal leaves them as they were. The login of an endpoint cannot read the files of the server. When a time zone or date style stands there alone, the engine converts values as if it were UTC and `ISO, MDY`, so state both for the database or the role. Poolers that share sessions between clients cannot hold the lock, so the engine refuses their address.

Steps that open [renames](#037-renames) and fill their columns come first, and those that close them last. In between:
1. Add enum values in separate statements
2. Build what replaces a materialized view, or the index of a primary key or unique constraint, beside the one in use
3. Change objects that depend on each other in one transaction. Additions confined to new top-level objects commit in groups of 64 statements
4. Build eligible indexes concurrently, validate eligible constraints separately and remove obsolete indexes

After the last step, the engine compares the catalog with the rehearsed one. If somebody changed it meanwhile, `apply` fails with the statements that are missing for the declared schema. It records the digest of the SQL filenames and bytes in the database, with everything a release of these files can name, and creates missing [partitions](#036-partitions). PgBouncer reconnects and waits up to 30 seconds for active transactions. Connections that are busy for longer are replaced when their transaction ends.

Unrelated objects change in transactions of their own, so rewriting one table holds no lock on another. Objects that replace each other share a transaction, such as policies of one table or its former and new primary key. Tables that change their parent leave the former one before both change, so a detached partition keeps a column that its former table drops in the same apply. They join the next one after both have changed. A table that becomes a partition gets the columns, constraints and indexes it lacks first, and is attached last. Transactions that add columns and tables come first, then those that change routines, then removals, as PostgreSQL does not know which columns the text of a function names.

Constraints, indexes, statistics, triggers, rules, policies and owned sequences with a new name and an unchanged definition are renamed, so an index keeps its file. Indexes and keys that a partition has from its table are no part of the comparison. A new database gives them PostgreSQL's names, also where a file states others.

New materialized views take the names of the former ones in a short transaction, together with the views that read them. If the new definition reads something else the same apply changes, PostgreSQL fills it inside the transaction and its readers wait. A key takes over its new index the same way, and builds it inside the transaction when one of its columns changes too. If the app already has a unique index of the same form, under any name, the key takes that one and nothing is built. Whether a materialized view holds rows is up to the app: one declared `WITH NO DATA` stays filled once somebody refreshed it, also under another definition.

Indexes, stored generated columns and checks keep what a function answered when they were made, and PostgreSQL says nothing when its body changes. So the engine builds these indexes again, computes these columns and validates these checks in the same apply, also behind functions that call the changed one. The plan has a statement for each of them.

- PostgreSQL records calls in a SQL-standard body alone (`RETURN`, `BEGIN ATOMIC`). Behind a body written as text, a changed helper goes unnoticed
- Functions that decide the partition of a row cannot get another body, as no row would move
- Columns that get an identity or a serial while their table has rows count on after the values in use
- Views, functions and generated columns that have to be made again keep the rights somebody gave on them, in the same transaction

Exclusion constraints, indexes on partitioned tables, table rewrites and materialized views filled inside a transaction can block queries. Constraints of a domain block writes to each table with such a column while PostgreSQL reads it. Their lock effects appear in the rehearsal.

PostgreSQL holds object locks until commit. A transaction that exceeds the lock table's capacity rolls back. Apply large additions separately from changes that alter or drop existing objects.

No query waits longer than `lockTimeout`, 3 seconds by default, behind a transaction that changes definitions alone. This time covers its waits and its work together. Scans and rewrites have it for each lock, then block for as long as they work, which the plan names beforehand. Transactions that block nobody, as all of a new database do, have it for their waits alone.

Each transaction reaches PostgreSQL as one message, and the server counts its time. No lock waits for the network, or for an engine that stopped in between. Commits wait for the disk of the primary alone, and the last one of a run waits for the standbys.

When somebody holds a lock for longer, PostgreSQL undoes the step. `apply` tries it again, and queries go on in the pauses. All waits of a run together last up to a minute, the one for the schema lock included. After that it fails and names the statement and the sessions in the way, with their role, application and state. An autovacuum in the way is cancelled after half of `lockTimeout`, unless it prevents a wraparound. PostgreSQL does the same after a second, which a shorter `lockTimeout` never reaches.

Concurrent index operations, separate constraint validations and materialized views built beside the ones in use block nobody and wait without a limit.

`apply` and `up` show the step that runs, its place among those that are left, and how much of a table a backfill has read. When a statement waits for longer than half of `lockTimeout`, they name the sessions in its way with their role, application, state and the age of their transaction, and again when others take their place. With `--progress json`, each of these is an event of the database.

### [03.4]-[LOSSES]

Schema plans identify refused losses and increases in row access by kind and object, for example `drop-column at public.orders.fax`. An entry in `structure.allow` permits that change of that object alone: `allow: { 'drop-column': ['public.orders.fax'] }`. [Protection](definition.md#022-protection) does not override that choice.

- New names without an entry in [`renames`](#037-renames) create an empty replacement and drop the former object if allowed
- Dropping an ordinary or stored generated column of a retained table, or replacing it with one that holds other values, requires `drop-column`
- Generated columns that stay generated are computed again, so they need no approval. Another type of a column they read replaces them
- Virtual columns store no values. Conversion to an ordinary column creates a replacement without copying computed values
- `alter-column-type` casts the values. A cast to `varchar(10)` can silently keep only 10 characters. A cast to `date` loses the time
- `restart-sequence` covers a position outside new bounds, even after `setval` with `false` moves the next value away from the start
- Tables that stop inheriting lose inherited definitions absent from their own declaration
- Heirs that declare a column themselves keep it with its values when their parent drops it. Partitions cannot
- Indexes, constraints, views, functions, triggers and permissive policies absent from the desired catalog can be dropped without `allow`
- `allow` cannot enable unsupported changes like removing an enum value while a column uses the type

Remove the declared expression to convert a stored generated column to an ordinary one. [`DROP EXPRESSION`](https://www.postgresql.org/docs/19/sql-altertable.html) keeps existing values and stops computing new ones.

`expose-rows` covers disabling row security or removing `FORCE ROW LEVEL SECURITY`. On a table with row security, the engine compares what each policy lets its roles read and update. It flags a new permissive policy, the loss of a restrictive one, and a change to a function or view that an existing policy asks, also through another one. The plan lists the writer and reader roles under `schema.select`. A policy for `UPDATE` counts, as an update without a condition can move hidden rows into view. One for `INSERT` or `DELETE` alone shows no row and needs no approval. This comparison cannot determine which rows a user will see.

PostgreSQL normally applies the [view owner's policies](https://www.postgresql.org/docs/19/sql-createview.html). A new or changed view using its owner's rights requires `expose-rows` when it reads a table with row security, also through another such view. This includes materialized views, unchanged views that gain their first such dependency and views that only a former release still reads. Use `security_invoker` on an ordinary view for the caller's rights. Removing `security_invoker` or `security_barrier` also requires `expose-rows`.

Functions with `SECURITY DEFINER` count like such views, except those of triggers, which nobody can call. PostgreSQL records what a SQL-standard body reads. One written as text could read any table, so it counts as soon as a table of the database has row security.

### [03.5]-[ORDER_AND_FAILURE]

Schemas change before new copies start. Former copies use the changed schema during rollout and after a failed release. [Rollback](releases.md#05-rollback) leaves committed schema and data changes in place. It can still change database settings and extensions.

Rollback uses the applied schema independently of the checkout's SQL files. The engine asks the live catalog whether it still has everything the returning release names and still takes its writes. An added column or a changed SQL comment blocks no rollback, and a change by hand only one that takes something the release uses. A new unique index over `lower(mail)` can take a write the release relies on, and so can a key that no longer waits for the end of a transaction. To run earlier declarations again, apply them as a new release.

Databases remember what a release uses for as long as you can return to it, also after a later schema dropped something of it. The refusal then names what is gone.

Rollbacks are also refused where nobody knows what the returning release uses:
- Nothing in the database records the schema that release declared
- Only the present or the returning release declares a schema for the database, and not both

| [INDEX] | [APPLY_STOPPED]                 | [DATABASE_HOLDS]                                                      |
| :-----: | :------------------------------ | :-------------------------------------------------------------------- |
|  [01]   | Before a transaction commits    | Earlier commits, including separate enum additions and index removals |
|  [02]   | During a concurrent index build | Earlier commits, and an invalid index if the session was killed       |
|  [03]   | During constraint validation    | Constraint applies to new writes. Existing rows await validation      |

If a statement fails, the engine reports it with its error, whoever was in the way, and the steps not done. The [library](../../crates/databases/postgres/README.md#034-runs) exposes this in `PostgresError::SchemaApply`. A PgBouncer reconnect error appears alongside the original failure.

Execution or reconnect errors prevent starting the new app version, even when the catalog matches. A [worker interruption](releases.md#031-results) can prevent the report. Earlier commits remain. Correct the cause and rerun `apply`, which goes on after the last step that ended. A failed index build drops its [invalid index](https://www.postgresql.org/docs/19/sql-createindex.html), as a unique one would refuse duplicates already. A killed one leaves it to the next `apply`, which drops it first.

Saved plans hold each step with the state of the schema behind it. `apply` finds the state of the live database among them and runs the steps after it, without comparing or rehearsing anything again. Another plan is required when the database is in none of these states, when the SQL files differ, or when a release that needs the database since then would not work with the new schema. A plan for a new database holds filenames alone, so an interrupted first deployment is rehearsed from its beginning to find the state it reached.

### [03.6]-[PARTITIONS]

`structure.partitions` states how a range partitioned table grows and what it keeps. The SQL folder declares the parent alone.

```ts
partitions: { 'public.events': { every: '1 month', keep: '12 months' }, 'public.readings': { every: 1000000 } }
```

- Bounds of a time are calendar bounds in UTC. Weeks begin on Monday, months on the first. Numbers begin at multiples of `every`
- Partitions exist four spans ahead, and at least 48 hours. `ahead` states another time or number
- Time comes from the server's clock. Numbers count from the highest value in the table
- New partitions also cover the next value of the column's own sequence
- Partitions go with their rows when their end lies `keep` behind that point. Without `keep`, nothing is dropped
- When `every` changes, new partitions begin at the highest bound that exists. PostgreSQL 19 cannot split or merge partitions
- Rows older than the first partition need one made by hand

After a time without maintenance, partitions of the present and of the time ahead come first, and then those of the missed periods. With `keep`, each missed span within it gets a partition of its own. Without it, spans get their own as far back as partitions reach ahead, and one partition takes each gap before that. A table whose newest partition ended years ago gets one empty table for these years, and late rows still find a place.

PostgreSQL locks every partition and its indexes for a query over the whole table. When the spans, `keep` and `ahead` of a declaration come to more locks than the server has room for, such queries fail, and later dumps do too. The next plan then names the table with both numbers. Until the declaration changes, the table gets the default time ahead, and one partition for its missed periods. Late rows in that partition stay until its end is `keep` old.

Each `apply` and `up` creates the partitions a table needs, also when its folder did not change. [Endpoints](definition.md#033-endpoints) have no controller, so apply them again before their partitions run out, as `plan` says. For the other databases, the [controller](releases.md#041-controllers) asks each declared table once per lease, so that writes never run out of partitions. It takes no lock that a schema change, a backfill or a dump could hold. A partition it cannot create is a failure of its duty and opens an alert. Databases on this computer have no controller. Their partitions reach four spans or 48 hours past the last `up`, or `ahead` where it is stated.

New partitions take the owner, tablespace, access method, row-level security, replica identity and statistics targets of their table. PostgreSQL copies neither row-level security nor replica identity nor statistics targets. Without row-level security of its own, a partition would show a reader the rows its table hides. Policies stay on the table, so whoever reads a partition directly sees nothing. Storage parameters belong to each partition, as PostgreSQL refuses them on the parent.

| [INDEX] | [STEP]                | [BLOCKS]                                                                                         |
| :-----: | :-------------------- | :----------------------------------------------------------------------------------------------- |
|  [01]   | `CREATE` and `ATTACH` | Nothing in the table. For a moment, writes to tables on the other side of a foreign key          |
|  [02]   | `DETACH CONCURRENTLY` | Nothing in the table. Writes to tables that refer to it, while PostgreSQL looks for rows that do |
|  [03]   | `DROP`                | For a moment, reads and writes of tables the partition refers to                                 |
|  [04]   | Refresh of a view     | Nothing for its readers, with a unique index over plain columns                                  |

Before the detachment, a comment on the partition records its retirement. The next call finishes a detachment that a long query held up, or attaches the partition again when `keep` covers its rows by then. Partitions go once the materialized views that read their table are fresh. The comment also lists the views already refreshed, so an interruption repeats none. When a refresh fails, the views that read that one wait with it, and so does the partition.

- Materialized views without such an index keep the rows of dropped partitions until somebody refreshes them
- These views are in the report as long as their table declares `keep`, already before the first partition goes
- Rows that another table refers to keep their partition. PostgreSQL refuses the detachment, and the report names the constraint
- `keep` is refused beside a default partition, as PostgreSQL then detaches no partition concurrently
- With a default partition and no `keep`, each new partition waits until PostgreSQL has scanned the default one, within `lockTimeout`

### [03.7]-[RENAMES]

`structure.renames` maps an object, by the identity a plan prints, to its new name. Both names work while a release that knows the former one can still run.

```ts
renames: {
    'public.customer': 'account',
    'public.orders.note': 'remark',
    'public.orders.amount': { to: 'cents', up: 'amount * 100', down: 'cents / 100' },
    'public.total(integer)': 'billing.sum_up',
}
```

Columns stay in their table. Other objects can move to another schema with `<schema>.<name>`. Keep an entry until every environment has applied it. It can stay after that. The engine refuses one whose new name the folder lacks or whose former name the folder still declares. When a database has an object under neither name, as after a release it never got, the plan says so and the new object is created.

| [INDEX] | [OBJECT]          | [NEW_NAME]                  | [FORMER_NAME]                                      |
| :-----: | :---------------- | :-------------------------- | :------------------------------------------------- |
|  [01]   | Column            | New column, filled          | Former column, kept equal by a trigger             |
|  [02]   | Table             | Same table                  | View that takes reads and writes                   |
|  [03]   | View, routine     | Same object                 | Copy with the same privileges                      |
|  [04]   | Materialized view | Same materialized view      | View of it                                         |
|  [05]   | Generated column  | Column the folder declares  | Former column, which computes the same             |
|  [06]   | Type, sequence    | Same object, after the wait | None, so the rename waits until no release uses it |

- Without a release that uses the former name, objects are renamed in place. A column with `up` and `down` is filled and replaced in one apply
- When a table is renamed in the same apply, its view shows columns without `up` and `down` under their former names, so they need no copy
- Indexes, constraints and triggers whose definition stays equal are renamed too
- Former names go with the last release that uses them, without an entry in `allow`

Views under a former table name read the table with the rights of its owner. Each role gets the rights on the view that it had on the table, down to single columns. Row security has to judge the role that reads, so a table with it gets a view with `security_invoker`. Its readers then need rights on every column and on the new schema, which the plan says. When a later release turns row security on, the view changes with it, whether or not the entry is still there. A new column gets the rights that roles have on its former one alone.

`up` computes the new column from the former one and `down` the former one from the new one. Use both to change the type of a large column without a rewrite that blocks it. Each expression reads its own column alone, is immutable and names functions and types of the app with their schema. PostgreSQL judges both on the temporary server. Without them, both columns have one type and hold the same value.

These columns cannot exist twice, so their rename waits until no release uses the former name:
- Identities, primary keys and partition keys
- Columns that foreign keys refer to
- Columns of a table that other tables inherit from
- Generated columns that become ordinary ones, as no write can give them a value

PostgreSQL computes the values of a generated column, so the engine refuses to rename an ordinary column to one. Its values would be lost.

One trigger per table keeps all names of a column equal, for every login. It finds the name that was written and passes the value on from there. An update shows which column changed. For an insert, the trigger compares each column with its own default, the former one first:
1. Whichever column is the first to differ from its default was written
2. When none does, the former release wrote the row
3. New columns stay as they are when `down` turns them into the former ones already. Rows that move between partitions keep exact values this way

Inserts that name neither column do not show who wrote them. While both releases write, their values must correspond under `up` or `down`, and no default can differ at each insert as `gen_random_uuid()` does. Without a default the value is null, so `up: coalesce(note, 0)` needs the default 0 on the new column. Change a default in the release after the rename.

Defaults can differ when the new column is `NOT NULL` without a default, or when the former one is and the new one is `NOT NULL` too. One release then names its column in every insert, which tells the trigger who wrote the row.

Columns without a default need a type that takes null, as rows hold null until they are filled. Give a column a default when its domain has `CHECK (VALUE IS NOT NULL)`.

For each row it writes, the trigger takes about a microsecond, and a third of one for each further column. Updates also compare long values that they leave alone, which takes longer the longer these are.

Through the trigger, constraints of one column also judge writes of the other. A `NOT NULL` that the folder no longer declares goes before the new release starts, as it would refuse its writes. Without `up` and `down`, checks, unique and foreign keys go for the same reason. The plan names constraints that judge writes of the other release for the first time, and what else the former release loses:

| [INDEX] | [FORMER_NAME]                     | [LOSS]                                                                                      |
| :-----: | :-------------------------------- | :------------------------------------------------------------------------------------------ |
|  [01]   | View of a table                   | `COPY`, `TRUNCATE`, `TABLESAMPLE`, `WHERE CURRENT OF`, `ON CONFLICT ON CONSTRAINT`          |
|  [02]   | View of a materialized view       | `REFRESH MATERIALIZED VIEW`                                                                 |
|  [03]   | Column in a trigger's `UPDATE OF` | Trigger for writes that name the former column, once the folder's trigger names the new one |
|  [04]   | Column with a unique constraint   | `INSERT … ON CONFLICT` that never fails                                                     |

Under row 01, system columns and the row type are lost too, and `pg_get_serial_sequence` finds no sequence. Row 04 holds for the new name too. Both columns are unique, and `ON CONFLICT` watches the one it names. When sessions insert the same new value at the same moment, PostgreSQL can refuse one of them at the other column with `unique_violation`. Repeat such a statement while both names work. An index with the column in `INCLUDE` alone is safe, as `ON CONFLICT` then watches both.

Subscribers of a publication receive the new name of a table and the new column at once, as with any change of a schema. Statements prepared with `SELECT *` fail once when a column is added, and work for a table that a view replaces.

PostgreSQL computes a stored generated column anew when it reads the renamed column. That rewrites the table under a lock, and the plan names it with its size.

When somebody drops or disables the trigger, the next `apply` puts it back. It fills all rows again while no release writes the new column. After that it cannot know which column is right, so the plan names both, and rows written in the meantime stay as they are.

To give up a rename after a rollback, take the entry out and declare the former name again. The release that returned still knows that name:
- Tables and materialized views take it back, with the columns that were renamed along with them. Releases that use the other name find a view there
- Filled columns go with the last release that uses them, without a loss, as the former ones hold their values

Where no release knows the former name any more, an entry that leads back renames the object again. Databases that need no entry pass it by.

Environments get releases at different times, so an object can have another name in each. Lead every former name to the last one:

```ts
renames: { 'public.orders.note': 'comment', 'public.orders.remark': 'comment' }
```

- Production still at `note`, a preview at `remark` and a new database take the same folder
- In each database, the entry for the name it holds counts, and the other says nothing
- Entries for a column count under every name its table has had, whichever of them the database uses now
- `up` and `down` of an entry read the column it names. Entries for one column with different expressions are refused
- Where releases still use `note` and `remark`, the columns of all names stay equal until those releases retire
- Where both names are objects of their own, the plan refuses, as only one of them could keep its rows
- Definitions with `note: 'remark'` beside `remark: 'comment'` are refused, and the message says to lead both to the last name

While no release uses the new column yet, its entry can lead to another name, or have another `up` and `down`. The column is then filled again. Once a release writes it, another type, `up` or `down` waits, and the plan names the releases it waits for.

Rollbacks can bring a release back while the next name opens, and it shares its column in the same way. A column that no release uses stays for as long as the values of others pass through it, or a view under a former name of its table shows it.

### [03.8]-[BACKFILLS]

1. One transaction adds the new column with its default and creates the trigger. From then on, each write computes the new column
2. Batches fill the rows that exist. Each commits its rows with the position it reached
3. Either release can write once the trigger's function is replaced, which locks no table
4. `ANALYZE` reads the filled columns, so queries on the new name get plans that fit
5. Remaining [changes](#033-execution) follow, such as indexes, constraints and views

No write waits for a batch longer than `lockTimeout`. Batches aim at a quarter of that time and adapt their size to the last one. PostgreSQL ends a batch at `lockTimeout`, and the next one starts with a single block. When a single block takes too long, the backfill tries it again like a locked row, until it has stood still for too long.

- Servers commit each batch by themselves, without waiting for a standby. Lost connections and a stopped engine keep no row locked
- Columns that the new release writes already are left alone, also when a finished backfill runs again
- Rows that another session holds are skipped and taken later. Batches wait for no row, so they cannot deadlock with the app
- Between batches, the backfill waits until standbys and the WAL archive have followed. The login of an endpoint cannot see either and skips that wait
- Batches run without the app's triggers where the login can set `session_replication_role`. Triggers marked `ENABLE ALWAYS` or `ENABLE REPLICA` fire
- Row security never hides a row. Where a policy would, the batch fails
- Interrupted backfills go on at their last position, and their column is used once the next `apply` has closed the backfill
- Between commands, the controller continues a backfill, and stops within about a second when an `apply` or `up` wants the schema
- Rows whose default already is the right value are not written
- Filled rows leave their former versions to autovacuum. Expect the table to need up to twice its space

Backfills have no time limit while their position moves or rows get filled. After ten minutes without either, the run ends. Whatever holds a backfill up blocks nobody else, so it waits longer than a change that needs a lock. Ten minutes are ten times what PostgreSQL gives an idle transaction before it ends it (`idle_in_transaction_session_timeout`), and enough for a standby that restarts or an archive that refused a segment. What is still in the way needs somebody to look at it, and the failure names it:

> database shop has new columns of public.orders left to fill, and nothing moves, as another session holds rows of public.orders. The oldest transaction there is client backend 4711 of worker on shop (import), active with a transaction open for 47m. The next run goes on from there

PostgreSQL does not say which session holds a row, so the engine names the oldest transaction that locks rows of this table. The position stays, and the next `apply` goes on from there.

Positions are blocks of the table, so it needs no key. A table is complete once all of its blocks were read without finding a row to fill. The backfill reads each partition again after it has filled all of them:

| [INDEX] | [CAUSE]                                          | [FIRST_ANSWER]                                     | [LAST_READ_DECIDES]             |
| :-----: | :----------------------------------------------- | :------------------------------------------------- | :------------------------------ |
|  [01]   | Update by the app                                | Trigger computes the new column                    | Trigger was disabled by hand    |
|  [02]   | `REPACK`, `VACUUM FULL`, `CLUSTER`, `TRUNCATE`   | Other `relfilenode` under lock, table starts again | No known case                   |
|  [03]   | Restore of an archive                            | Usually another `relfilenode`                      | New server gave the same number |
|  [04]   | Partition attached, rows loaded without triggers | None                                               | They came before that read      |
|  [05]   | `VACUUM`, pruning, HOT updates                   | Rows stay in their block                           | No known case                   |

Backfills miss rows of row 04 that come after the last read of their partition, and no later `apply` looks for them:
- Load rows with the trigger enabled. It fires under `session_replication_role = replica` too
- Fill both columns of a table before you attach it as a partition
- Where such rows exist, run `UPDATE <table> SET <new> = <up> WHERE <new> IS DISTINCT FROM <up>` before the new release writes

That update sets the former column to `down` of the new value where the columns do not correspond already. Updates that change neither column fill nothing.

## [04]-[SERVER]

### [04.1]-[MEMORY]

Placement reserves 512 MiB for each PostgreSQL instance without a memory declaration. On a named machine, these instances divide the remaining memory after workload reservations and the memory limits of other projects' containers. Placement uses current memory pressure to decide whether the workloads fit. Changes in free memory alone leave PostgreSQL settings unchanged.

Set `memory` and `cpus` on an instance to limit its server container. The engine rounds the budget down to avoid restarts for small changes. It sets `shared_buffers` to 25%, `effective_cache_size` to 75% and `maintenance_work_mem` to one sixteenth of the budget, bounded between 64 MiB and 2 GiB. Explicit settings take precedence. Local servers without a memory budget keep PostgreSQL's defaults.

### [04.2]-[SETTINGS]

`postgres` in environment options or in `local(...)` sets startup defaults. Instance `settings` override them. Set `volume` on the instance to mount its data directory on a declared volume. Use `settings` on the database request for session defaults. The engine reserves settings needed to start and manage the server.

- `idle_in_transaction_session_timeout` defaults to one minute. Set it to `0` to allow an idle transaction to continue
- `wal_compression` defaults to `zstd`, as the first change of a page after a checkpoint writes the whole page to WAL
- Archives and standbys take that WAL too. Compression saved a third of it in a trial with small JSON records that were sent, read and deleted
- By default the engine divides half the measured free disk among sessions for temporary files
- `limits.tempFiles: 0.2` gives one database a part of its own to divide. Queries over their session's limit fail
- Apply reconnects pooled sessions to change their defaults. Direct sessions take the changes on reconnect
- Settings of a database that its declaration lacks are reset

### [04.3]-[RESTARTS]

Restarts end sessions for every database on the instance. Plans report `interruption: service`. A new image or startup setting can trigger one. Examples include changed `shared_buffers` or `max_connections`, the first preload of `pg_stat_statements`, `pg_textsearch` or `vchord`, and a switch to the image with PostGIS.

### [04.4]-[STANDBYS]

`standbys: { count: 2, synchronous: 1 }` gives an instance 3 servers, each on a machine of its own. Programs write to one of them, and the others repeat its changes. A plan names the machine and the failure domain of each server, who writes, and what a commit waits for.

`apply` builds the cluster in this order:
1. Start the writer, and record its machine, its system and its timeline
2. Issue the login that members use among themselves, and one for the routers of poolers
3. Restart members that follow, one after the other, and then copy the data to new ones together
4. Write the settings of the writer, and wait until every standby streams from it
5. Let standbys vote. The record of the cluster gets the quorum once the server has proven it
6. Restart standbys for limits that fell, such as `max_connections`, one after the other

On the machine of each member, the unit `<instance>.member` starts the server, judges whether it may write and copies what it lacks. It goes on when `apply` ends. A copy that takes longer than the step does not start again with the next `apply`.

- With `synchronous`, only standbys outside the failure domain of the writer vote. State the `site` of each machine, or its zone at the supplier
- Plans refuse an instance where too few standbys could vote, whichever of its servers writes
- Members talk in plain text where a mesh encrypts every way between them, and with TLS on all ways once one leads over an unencrypted network
- Plans and `drift` name a member's unit that was stopped, disabled, changed or removed by hand
- `apply` repairs such a unit without touching the server
- Plans and `drift` also say when the server of a member has lost its data or waits for the others
- Every member has the same settings, so a promotion alone needs no restart
- Lower connection and worker limits restart the writer first, and each standby once it has replayed that. Plans name both restarts
- Until then, a standby runs and starts with the former limits, as PostgreSQL refuses to replay their WAL with less
- With a lower `count`, the writer stays, and then who follows it. Servers that leave end, and the writer keeps no log for them. Their volumes stay
- Delete such a volume by its address, such as `destroy production --delete instance:main/machine:web2`
- `destroy` refuses the volume of a server that writes or follows, unless the data of the whole instance goes too
- Members on a lost machine stay in their server, with certificate, address and vote. `apply` changes the others and leaves that machine alone
- Once the machine is back, its member follows by itself, and programs there get their PgBouncer again
- What an `apply` changed meanwhile reaches that member with the next one
- Instances do not change while the machine of their writer is lost and no standby has [taken over](#045-failover)
- `backup restore production main --at <time>` returns [all databases](backup-and-movement.md#051-databases) to an instant and keeps the cluster
- Relays and scheduled archives run on the machine of the writer. Base backups have a timer on each, which acts where the server writes
- Beside each PgBouncer of the instance, the unit `<instance>.router` asks every server who writes and how far the others are behind
- It leads connections there without the controller

### [04.5]-[FAILOVER]

When the machine of a writer is lost, or the writer fails while its machine runs, the controller replaces it by a standby. `failover` says when:

| [INDEX] | [FAILOVER]            | [CONTROLLER]                                                                          |
| :-----: | :-------------------- | :------------------------------------------------------------------------------------ |
|  [01]   | `lossless`            | Promotes a standby that is proven to have every commit an app was told of             |
|  [02]   | `{ maxLag: '16 MB' }` | Promotes the standby with the most, if the log it is known to lack is no greater      |
|  [03]   | `manual`              | Promotes none. The alert `duty-failing` names the lost writer and the command for you |

1. Prove that the former writer writes no more. Its unit and container end, or its supplier switches the machine off
2. Let every standby replay what it holds, and elect the one with the most of the log
3. Promote it. Poolers stay closed until it has the logins that the state calls valid
4. Record the new writer, its timeline and what was lost, and start the relays and archives on its machine
5. Prove the quorum again as soon as enough standbys follow

Without the proof of step 1, nobody is promoted, and `machine status` says what is missing.

Writers have failed when their machine answers, but the server does not, and no standby has heard it for 2 minutes. The controller asks for another minute, in which no other command can change the instance, and then begins with step 1. A server that crashes and starts again within that time stays the writer, and so does one that a single standby still streams from.

Its successor may fail for the same reason, such as a full disk. One that fails within an hour after it took over is left to you, like all under `manual`. So is one whose replacement was refused, until a standby has heard it again. A lost machine is replaced each time.

Each step is recorded in the state, so another controller goes on after a crash. Without a controller, `machine fence` and `machine replace` take the same steps while they wait.

```sh
zirbana database status production main
zirbana database promote production main --apply
```

- `database status` shows who writes, how far each standby is behind, the quorum, and each past failover with its loss
- Losses are exact after a writer that ended in order. After any other, they reach up to the last position a standby heard of
- All writes after the time beside that position are uncertain
- This time is when the writer reported the position, or its last commit that the standby has, never when the standby noticed the silence
- `database promote` shows which standby can take over and what may be lost. `--apply` does it, and `--max-lag` accepts more loss than the declaration
- While the writer answers, `database promote` is a planned switchover. `--to machine:web2` chooses the standby
- In a switchover, poolers let go of their connections, the writer stops, and the standby has everything
- Without a standby that follows the writer, a switchover is refused before anything stops
- Once it began, the same command finishes it, also after a crash
- `database promote` finishes a failover that has not ended yet first, and the switchover to `--to` follows in the same command
- `machine drain` and updates of a machine switch over in the same way first
- While no standby may take over, the election is held again for 3 minutes
- After that, nothing is promoted, the alert opens, and the engine tries to start the lost machine or the failed server again
- Standbys keep the log that the archive of their writer lacks, up to half of what their disk has left
- After a takeover, the new writer archives this log, also when the store answers only later. Instants of such an outage so stay in reach
- Past that half, a standby drops the oldest log. `recovery-point-late` has opened long before, once changes were older than `recoveryPointObjective`
- Former writers that return follow the new one, and archive nothing meanwhile
- Before the data of a former writer is rewound or copied, `database status` keeps the commits it alone has, with their time and tables
- With them it keeps which messages another database accepted, whose jobs run without their rows, and which nobody else has, whose jobs never run
- Other programs of a returning machine start before its former writer follows. `machine status` names one that cannot, and the controller retries it
- `connect` leads to the server that writes. Name a machine before the address for another member
- Apps keep their URLs. Transactions through `ZIRBANA_DB_POOL_URL` wait for the new writer, and sessions of `ZIRBANA_DB_URL` end and connect again
- URLs of apps in a cluster and of [other backends](security.md#051-other_backends) name the machine of the writer
- Within a minute, the controller's next repair of the release restarts them with the new address. Without a controller, `apply` does it

## [05]-[EXTENSIONS]

List extension names under `extensions`, or use `{ name, version }` to pin a version. The [bundled images](../../images/postgres/image.nix) supply PostgreSQL 19 and standard or spatial extensions. The server catalog resolves versions, update paths and dependencies. The images omit `timescaledb`, `pg_repack` and `pg_squeeze`.

- Unpinned extensions follow the default in the server catalog. Plans report an extension update's interruption as `unknown`
- Plans can list indexes that depend on an updated extension under `outdatedIndexes`
- `zirbana reindex` rebuilds outdated indexes locally. Use `zirbana reindex production` for a deployment on your machines
- Pass `--database main/shop_db` to select one database
- Reindexing an exclusion constraint can block its table
- Extension updates leave generated values and materialized views as stored. Follow the extension's release notes for rewrites and refreshes
- `pg_cron` and `pg_net` each bind to one database per server. That binding stays with a retained database
- Extensions left out of later definitions remain installed with their data and libraries
- Collation version changes make `apply` rebuild affected indexes

For [PostGIS 3.7.1](https://github.com/postgis/postgis/blob/3.7.1/NEWS), recast stored non-point `geography` values with a vertex at longitude ±180° or a pole before reindexing. Use `UPDATE t SET g = g::geometry::geography` on the affected rows.

### [05.1]-[MAINTENANCE]

[`Server::maintain`](../../crates/databases/postgres/README.md#08-maintenance) does for one database what autovacuum of PostgreSQL 19 leaves undone. It reads what is due from the catalog, so no call depends on the one before. An advisory lock per database keeps it apart from schema changes and dumps. When somebody waits for that lock, maintenance cancels its step within about a second and gives way.

1. Create [partitions](#036-partitions), detach and drop old ones, and refresh the materialized views that read them
2. Analyze partitioned tables, which autovacuum never does. They are due when one of their partitions has newer statistics
3. Give unused space back with [`REPACK (CONCURRENTLY)`](https://www.postgresql.org/docs/19/sql-repack.html), when the caller allows it

Controllers do this for every database that a machine of the environment runs and `apply` has created or adopted, one database per server at a time.

| [INDEX] | [WHEN]                                         | [REASON]                                                                   |
| :-----: | :--------------------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | Once a day                                     | Autovacuum does the rest                                                   |
|  [02]   | After each span of a table with `keep`         | Partitions by the hour go within an hour of their time                     |
|  [03]   | When the window of `maintenance` opens         | Tables are rewritten inside it alone. A rewrite that began runs to its end |
|  [04]   | One hour after a call that left something open | Long queries, standbys behind and servers out of reach pass by themselves  |

- Partitions are detached and dropped only while the database is deployed as the call read it. When an `apply` changes `keep` meanwhile, they stay
- Databases that wait for a restore, and those on a machine that is drained, updated or lost, wait for a later turn
- Existing databases, endpoints and [hosted servers](#06-hosted_servers) are left to whoever runs them

Missing partitions and open [backfills](#038-backfills) do not wait for that. The controller looks for them every time it renews its lease, also after an `apply` that was cut off.

What needs a decision of the team stands in the next plan, under the server of the database, and in `state show`. It is no alert. Without `maintenance` on the environment, the plan names the tables that hold too much unused space.

`pgstattuple_approx` measures the space without reading the whole table. What counts is the size that a rewrite would save. Space reserved by `fillfactor`, rows too wide to share a page and dead rows that a transaction can still see give nothing back. A table qualifies above the declared share, from one WAL segment up.

| [INDEX] | [REPORTED_AND_LEFT_ALONE]                   | [REASON]                                                                            |
| :-----: | :------------------------------------------ | :---------------------------------------------------------------------------------- |
|  [01]   | Table without primary key or identity index | `REPACK` would block its readers                                                    |
|  [02]   | Table with an open backfill                 | Rewriting moves rows past the recorded position                                     |
|  [03]   | Table with an invalid index                 | Refused by PostgreSQL. Its index is left from a failed build, or still being built  |
|  [04]   | Too little free disk, or an unknown size    | New files and their WAL take twice the size that remains                            |
|  [05]   | Standby or archive behind                   | WAL of a second rewrite would pile up on the writer                                 |
|  [06]   | Table that autovacuum does not reach        | Its own `VACUUM` would cancel a worker of autovacuum and run without its cost limit |

Repeatable reads that began before the rewrite see the table as empty afterwards. `REPACK` needs an exclusive lock at its end. When a long query holds it up past `lockTimeout`, the work is lost and the next call begins again.

## [06]-[HOSTED_SERVERS]

`hosted` on a backend, environment or instance selects a managed PostgreSQL supplier. New orders use one node and the newest major in the offer, or the default of Neon there, unless the instance states `major`. The offer can differ from the bundled PostgreSQL 19. Plans refuse a server or an order before PostgreSQL 18, and before 19 for [queues and streams](#063-queues_and_streams). The engine keeps the recorded major and manages logins, grants and session defaults per database.

Plans also refuse an order that the supplier cannot carry out, and one whose server name the account already uses without a record of it. The refusal names the ID, for `adopt`.

| [INDEX] | [CHOICE]                                                              | [SERVER]           | [POOL_URL_REACHES]       |
| :-----: | :-------------------------------------------------------------------- | :----------------- | :----------------------- |
|  [01]   | `digitalocean.postgres({ region, size })`                             | Managed PostgreSQL | Pool in transaction mode |
|  [02]   | `aws.rds({ region, class })`                                          | RDS                | Server                   |
|  [03]   | `google.cloudSql({ project, region, tier })`                          | Cloud SQL          | Server                   |
|  [04]   | `azure.flexibleServer({ subscription, region, resourceGroup, size })` | Flexible Server    | Server                   |
|  [05]   | `neon.postgres({ region, size })`                                     | Neon project       | Pooler of the server     |

Pools of a DigitalOcean cluster share its connections. An `apply` of the whole environment divides them among its apps. An `apply` for one app leaves the pools of the others as they are and refuses a new pool while those hold every connection.

Neon gives each server a project of its own, except those of [previews that start from a branch](backup-and-movement.md#077-branches):

```ts
hosted: neon.postgres({ region: 'aws-eu-central-1', size: { min: 0.25, max: 2 }, suspendTimeout: '10m' })
```

`size` is the range of compute units the server follows its load in. After `suspendTimeout` without use its compute stops, and the next connection starts it. `never` keeps it running. State `organization` when the API key reaches more than one. Plans show prices and limits of the organization's Neon plan. Some regions refuse PostgreSQL 19, which only the order can tell.

Where `poolUrl` reaches the server, pool connections in the app. The [managed databases library](../../crates/databases/managed-databases/README.md) exposes offers, server changes, backup lookup and restore without a project.

DigitalOcean and Neon supply an administrator login. RDS supplies one when it manages the password. For Cloud SQL and Azure, the engine records the [administrator password](security.md#042-service_credentials) before ordering. It refuses `existing` and `adopt` without that record.

### [06.1]-[ADMISSION]

For suppliers with `admits`, the engine allows connections from whatever uses the server, also from releases kept for rollback:

| [INDEX] | [USER]                                                 | [ADMITTED_BY]                                   |
| :-----: | :----------------------------------------------------- | :---------------------------------------------- |
|  [01]   | Droplet in the account of a DigitalOcean server        | Its ID                                          |
|  [02]   | Any other machine                                      | Public IPv4 addresses it connects from          |
|  [03]   | K3s cluster                                            | Its members, as machines                        |
|  [04]   | Kubernetes cluster                                     | IPv4 ranges in its `egress`                     |
|  [05]   | [Backend with a grant](security.md#051-other_backends) | Public IPv4 addresses its machines connect from |

`admits: ['203.0.113.0/24', 'runner']` adds a range and keeps the applying computer's public address between runs.

- Plans name the sources that gain or lose access. Before adoption, include every outside source that still needs access in `admits`
- Machines without an address yet are named in the plan and admitted once they have one
- Machines that a copy of an app may go to are admitted before one runs there
- Machines that return, are replaced or join from a pool are admitted without an `apply`, and their former addresses are withdrawn
- Until the server admits a machine, programs there that need the database wait
- Machines behind a declared `nat` are admitted by the addresses of that gateway
- For other machines without public IPv4, declare the range they connect from
- For a Kubernetes cluster, declare its `egress` or that range
- For an otherwise empty list at DigitalOcean, the engine keeps the operator's address to avoid opening the server to everyone
- Plans flag access from every IPv4 address (`0.0.0.0/0`), even when the rule stays unchanged
- Neon restricts addresses on its Scale plan alone, and `plan` refuses `admits` while the organization has another one
- Without `admits`, a server at Neon accepts every address. An otherwise empty list blocks public connections there
- Allowed addresses at Neon belong to a project. After a restore they apply to the former server too, as it shares the project
- `existing` leaves access rules in place and refuses a declared range they exclude

Database work can [add the operator's address](../../crates/databases/managed-databases/README.md#051-one_server) temporarily, even during a deletion plan. The engine takes that address out again after success, failure, cancellation or timeout, and keeps rules that others added meanwhile. Cleanup can outlast the command deadline. If cleanup fails, the command reports it alongside any database error. An interruption can leave the temporary address until the next apply.

RDS uses `securityGroups`. Supply groups that grant access to the apps' machines and to the operator. Omitting the field uses the default group of the VPC. That group admits its own members, and the plan warns that its rules may admit others.

### [06.2]-[CONNECTION]

Apps reach the public endpoint over TLS. When the supplier returns a certificate authority, each app and container finds it at `/etc/ssl/authorities/<instance>.pem`, and a daemon at [a path of its own](processes.md#012-files). URLs use `verify-full`, as the authority of a supplier signs more than one server. Cloud SQL makes an authority for each instance unless you choose another kind, and its certificate names no address, so that URL uses `verify-ca`. With a shared or your own authority, Cloud SQL is reached by the DNS name in its certificate, for which [you set the record](https://docs.cloud.google.com/sql/docs/postgres/configure-ssl-instance). Azure, Neon and DigitalOcean's Advanced Edition hold certificates of public authorities. Their URLs state `sslmode=verify-full&sslrootcert=system`, so the program needs the public roots and gets no file. The engine checks the same certificate before it signs in, also to read metrics. If a supplier does not say who issued its certificate, URLs use `require`, which encrypts the connection without authenticating the server. Drivers that do not load the authority from the URL need it in their TLS configuration.

State records the public host, port and authority of the server, and the pool of each login. Copies that start without an `apply` take them from there, for example when an app scales or its machine returns. So do backends with a grant and the collector of metrics, and none of them asks the supplier.

Plans compare host, port and authority with the supplier, and `apply` records what changed. A restore clears the record when it moves the apps. Copies then wait until `apply` has made the databases ready at the new server. A copy whose login has no pool yet waits the same way.

| [INDEX] | [REQUEST]                                | [RESULT]                                                                            |
| :-----: | :--------------------------------------- | :---------------------------------------------------------------------------------- |
|  [01]   | `structure`                              | Refused. Apps can create tables in a database they own                              |
|  [02]   | Extension on a server not yet ordered    | Checked at RDS and Neon before purchase. Elsewhere, declare it once the server runs |
|  [03]   | Another size                             | Resizes the server and interrupts connections. Node count stays the same            |
|  [04]   | Another supplier, region, account, major | Refused, as is a move to or from a machine                                          |
|  [05]   | `postgres` settings of the environment   | Self-hosted servers only                                                            |
|  [06]   | Deletion of the server                   | DigitalOcean deletes its backups. Other suppliers can retain copies                 |
|  [07]   | Return to a backup or a time             | [`backup restore`](backup-and-movement.md#052-hosted_databases) orders a new server |

Planning reads the supplier's server and access rules. Individual database changes report an unknown interruption, as the planner reads no hosted catalog but the tables of [queues](#063-queues_and_streams).

### [06.3]-[QUEUES_AND_STREAMS]

Databases at every supplier of the table hold [queues and streams](jobs-and-streams.md) from PostgreSQL 19 on, declared as for a server of your own:

```ts
instance('postgres', 'shop', { serves: [shop], major: 19, hosted: neon.postgres({ region: 'aws-eu-central-1', size: { min: 0.25, max: 2 } }) });
```

- Plans refuse an earlier version before anything is ordered, and name the app and the version its server would get
- New servers at Neon run 18 unless you state `major`
- Relays have a login of their own there, and so has each app that sends without a database
- Relays run on each machine that runs a process of the app, and sign in to the public endpoint
- One relay delivers at a time, and another takes over when it is lost
- When the app runs on no machine, as in a Kubernetes cluster alone, the machines with a [controller](releases.md#041-controllers) relay for it
- Plans refuse the database while no machine runs the app or a controller
- Relays from other servers reach the database the same way, and the supplier admits their machines like those of an app
- Machines whose server owed messages stay admitted after the queue is withdrawn
- At DigitalOcean each app without a database gets a pool of one connection for its sends
- Relays ask every 30 seconds, so the compute at Neon never suspends while a database there has queues or streams
- Once a database there has queues, each plan signs in to read them, for which it can [admit the operator](#061-admission) for a moment
- Moves of a queue wait until the standbys of both servers have it, which the administrator can see with `pg_read_all_stats`
- Plans ask both servers, and refuse the move while one has a standby that its administrator may not see

[RDS](https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/Appendix.PostgreSQL.CommonDBATasks.Roles.View.html) and [Neon](https://neon.com/docs/manage/roles) give the administrator `pg_read_all_stats` through `pg_monitor`. At [DigitalOcean](https://docs.digitalocean.com/products/databases/postgresql/how-to/modify-user-privileges/) the administrator can grant the role, and the move does so. Cloud SQL and Azure do not say in their documentation what theirs has.

Deletion requests a final RDS snapshot for a primary and a final Cloud SQL backup. RDS can retain automated backups on failure. Azure offers recovery for five days after removal, and Neon for seven. [Retained copies](../../crates/databases/managed-databases/README.md#02-suppliers) can incur charges.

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
- C# reads `numeric` as `decimal` if its declaration needs 28 digits at most, and as `Sql.Numeric` otherwise
- Composite types and most types of extensions arrive as PostgreSQL's text. In Rust, the statement has to cast them to `text`
- Python's `datetime` with a time zone is refused for a `timestamp` parameter. Without a zone, it is read in the session's zone for `timestamptz`
- `BigDecimal` of `sqlx` keeps the value of a `numeric` and not its number of decimal places. A 12.5 written back becomes 12.5000
- In Rust, write `$1::json` for a parameter of type `json`, as `sqlx` sends each document as `jsonb`

## [08]-[NOT_BUILT]

- `apply` changes no schema on hosted servers yet. The [library](../../crates/databases/postgres/README.md#041-one_login) does, with one login
- `pg_dump` makes no copy for a [rehearsal](#032-plan). It locks every table and fails where the login has no rights to one of another role
- Its script has no statement from one definition to the next either, so the comparison writes each definition itself
- Give change streams a snapshot and matching WAL position. Acknowledge commits after the consumer stores them
- Bound slot retention to protect the primary's disk. A lost slot requires a new snapshot
- Major upgrades need the [movement protocol](backup-and-movement.md#08-not_built), including a retained source and an explicit cutover

Programs in a cluster and apps of other backends get a PgBouncer beside them as well, so a failover restarts none of them.
