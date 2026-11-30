# [ANALYTICAL]

ClickHouse member of the analytical database category: its server, shares, structure, forms, backup, restore, upgrade, and move.

## [01]-[SERVER]

ClickHouse runs its official image `clickhouse/clickhouse-server` by digest, configured by variables, files on its volume, and SQL alone, with no image of this repository:
- Volume mounted at `/var/lib/clickhouse`, and readiness `{ http: ':8123/ping' }`, which answers `Ok.` once the server accepts queries
- `CLICKHOUSE_USER` is `zirbana`, `CLICKHOUSE_PASSWORD` a password the engine generates, and `CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1`, so that user makes every other by SQL
- With none of those variables set, the image's `default` user takes no network access, and `CLICKHOUSE_SKIP_USER_SETUP` stays unset
- Apps reach its HTTP port 8123 alone, and no app reaches its native port 9000
- Container takes `nofile` 262144 for soft and hard, which ClickHouse's image documents
- Container's memory limit is its memory budget, and ClickHouse sizes its own limit from its cgroup by `max_server_memory_usage_to_ram_ratio`
- ClickHouse holds no telemetry, since the Victoria stores serve every signal

## [02]-[SHARES]

Database share `n` is a database and users made by SQL on the HTTP port as the engine's user:

| [INDEX] | [REQUEST]      | [USERS]                                                                       |
| :-----: | :------------- | :---------------------------------------------------------------------------- |
|  [01]   | No `structure` | `n`, holding every privilege on `n.*`                                         |
|  [02]   | `structure`    | Migrator `n_owner` holding DDL on `n.*`, runtime `n` holding reads and writes |

- Each user is `CREATE USER "<user>" IDENTIFIED WITH sha256_password BY '<password>'`, its password drawn by the engine and kept by the unit
- `CREATE DATABASE "n"` precedes its grants, and `GRANT … ON "n".*` names its database alone, so no share reads another
- Mover's user `n_mover` holds `INSERT` on `n.*`, where the request's `streams` name a stream
- Observation reads `system.databases`, `system.users`, and `system.grants`, and tries each kept password by a login over HTTP
- Login refused -> `ALTER USER … IDENTIFIED WITH sha256_password BY`, with its record's password
- Grants differing from the stated ones -> `REVOKE`, then those grants again
- Share no request wants -> `ALTER USER … HOST NONE`, which keeps its database and refuses every login
- No share drops a database or a user

Bounds:
- Each runtime user takes a settings profile of its own, so one app's query past its share fails alone and no other's
- Its `max_memory_usage_for_user` is its share of the server's memory, in proportion to the replicas of processes reaching its request, as PostgreSQL's roles divide connections

## [03]-[STRUCTURE]

Request's `structure` names a folder of SQL stating every table of its database, as PostgreSQL's does:
- Folder rules, its byte order, and its hash are PostgreSQL's, and the hash sits in the database's `comment`
- Fresh databases take the folder directly, its statements run in order as the migrator
- No open tool diffs ClickHouse structure, Atlas holding it on its paid plan alone, so `shares` diffs it in its ClickHouse module
- That diff applies the folder to a plan database on the same server, then compares `system.tables` and `system.columns` of both, table by table
- Changes map to `ALTER TABLE … ADD COLUMN`, `DROP COLUMN`, `MODIFY COLUMN`, `MODIFY TTL`, and `MODIFY ORDER BY` where ClickHouse takes one
- Changed engines and sorting keys ClickHouse refuses to modify are a hazard kind, applied only where `allow` lists it, as a copy into a new table
- Changes that add apply before a release replaces any process, and changes that remove after the old release stops, as PostgreSQL's do

## [04]-[FORMS]

| [INDEX] | [FORM]           | [RESOURCES]                                             | [BACKUP]                                         |
| :-----: | :--------------- | :------------------------------------------------------ | :----------------------------------------------- |
|  [01]   | `machine`        | Container of the image, one volume                      | `BACKUP DATABASE … TO S3` into the backup bucket |
|  [02]   | `cluster`        | StatefulSet of the image, one replica, its volume claim | `BACKUP DATABASE … TO S3` into the backup bucket |
|  [03]   | ClickHouse Cloud | Service per instance, databases and users by SQL        | Its vendor's chain, and the same `BACKUP` beside |

ClickHouse Cloud:
- Each instance is one service, made by `instanceCreate` through ClickHouse Cloud's generated client, its databases and users by SQL at port 8443
- Its service holds tags, at most 50, its ownership mark, and `instanceGetList` filtered by that tag recovers it after a lost answer
- `instanceCreate` returns its password at create alone, and `instancePasswordUpdate` sets a new one, which the catalog's rule for credentials returned once takes
- `provider`, `region`, and `tier` are create-only, so a change of one is a move
- Every `MergeTree` it creates is a SharedMergeTree, so derived and stated tables are the same under every form
- Its backups form a chain of one full and its incremental backups, daily with 24 hours' retention by default
- Scale and Enterprise tiers keep backups up to 45 days
- Its backups restore into a new service alone, so the engine's own `BACKUP` into the environment's bucket serves a restore in place
- It runs its own current release, so an instance holding an older year is refused there, naming the release it serves

## [05]-[BACKUP_AND_RESTORE]

- Each instance backs up daily by `BACKUP DATABASE "<n>" TO S3('<backup bucket>/clickhouse/<instance>/<time>', …)`, one statement per database
- Each daily backup is incremental by `base_backup` on the last full one, and a full one starts a new chain every 7 days
- Its key is the backup bucket's writing key, and its chain expires with the bucket's lifecycle, as every other member's does
- Restore of one database is `RESTORE DATABASE "<n>" AS "<n>_restored" FROM S3(…)` of the newest backup at or before its time, then a swap by `RENAME DATABASE`
- Restoring an incremental backup reads its base too, so naming the newest backup restores its chain
- Tried restores restore each database into a scratch server and runs `CHECK TABLE` over each table

## [06]-[UPGRADE]

- ClickHouse's major is its release year, 26 at this release, held per instance until a writer raises `major`
- Newer releases read every earlier release's parts, and a downgrade works within one year alone and only before a new feature is used
- Raised majors recreate the server from the new year's image over its volume inside the window, after its newest backup
- No raised major returns to an earlier year
- ClickHouse keeps one year's compatibility between servers of a cluster, and a one-replica instance upgrades with its downtime across any span

## [07]-[MOVE]

- Moves between machines or forms fence the source by revoking `INSERT` from its runtime users, then back up each database and restore it at the target
- Streams its request moves keep their entries while the fence holds, and the mover resumes at the target from each stream's high-water
- Plans print the fence's length as the window of refused direct inserts, from the size of its last backup
