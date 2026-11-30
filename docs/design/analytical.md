# [ANALYTICAL]

ClickHouse member of the analytical database category: its server, shares, structure, forms, backup, restore, upgrade, move, and the exports of a stream into a bucket.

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
- Share no request wants -> `ALTER USER … HOST NONE`, which keeps its database and refuses every login, then `KILL QUERY WHERE user = '<user>'`
- No share drops a database or a user

Bounds:
- Each runtime user takes a settings profile of its own, so one app's query past its share fails alone and no other's
- Its `max_memory_usage_for_user` is its share of the server's memory, in proportion to the replicas of processes reaching its request, as PostgreSQL's roles divide connections

## [03]-[STRUCTURE]

Request's `structure` names a folder of SQL stating every table of its database, as PostgreSQL's does:
- Folder rules, its byte order, and its hash are PostgreSQL's, and the hash sits in the database's `comment`
- Fresh databases take the folder directly, its statements run in order as the migrator
- No open tool diffs ClickHouse structure, Atlas holding it on its paid plan alone, so `shares` diffs it in its ClickHouse module
- Plan applies the folder in a helper container of the instance's own image and year, started for one plan with its end in a label, never the instance
- It reads both sides from `system.tables`, `system.columns`, `system.data_skipping_indices`, and `system.projections`
- It compares every table, view, materialized view, and dictionary
- Each comparison reads engine, partition key, sorting key, `TTL`, each column's type, default, and codec, each index, and each projection
- Columns, codecs, `TTL`, indexes, and projections change by `ALTER TABLE` in place, and a materialized view's query by `ALTER TABLE … MODIFY QUERY`
- Views and dictionaries are made again, a materialized view's target table kept
- Changed engines, partition keys, and sorting keys ClickHouse refuses to modify are a hazard kind
- Such a change applies only where `allow` lists its kind, as a copy into a new table
- Each plan diffs against the live database, so a hand change reads as `Drifted`, and the comment's hash names the folder last applied
- Tables a stream moves into keep `position` stored, never `EPHEMERAL`, since insert deduplication by token holds within its window alone and the stored position past it
- Changes that add apply before a release replaces any process, and changes that remove after the old release stops, as PostgreSQL's do

## [04]-[FORMS]

| [INDEX] | [FORM]                      | [RESOURCES]                                          | [BACKUP]                                         |
| :-----: | :-------------------------- | :--------------------------------------------------- | :----------------------------------------------- |
|  [01]   | `machine`                   | Container of the image, a volume per replica         | `BACKUP DATABASE … TO S3` into the backup bucket |
|  [02]   | `cluster`                   | StatefulSet of the image, a volume claim per replica | `BACKUP DATABASE … TO S3` into the backup bucket |
|  [03]   | `clickhousecloud.service()` | Service per instance, databases and users by SQL     | Its vendor's chain, and the same `BACKUP` beside |

`replicas` of a `place` row placing a ClickHouse instance counts its servers, one by default, each holding every table whole:
- Copies spread over locations, then machines, each a container on a machine of its own or a pod of its StatefulSet
- Instances of more than one server run ClickHouse Keeper inside each server by its `keeper_server` configuration, one Raft quorum over them
- Instances of 2 servers run a third Keeper alone in a container on another machine, so a lost server keeps the quorum, and `plan` names that machine
- Databases stay `Atomic`, and the share procedure runs each statement of a share on every server, since the conversion flag below acts in an `Atomic` database
- Engine writes each `MergeTree` family engine of the folder in its `Replicated` form with no arguments, since a `Replicated` database converts no table itself
- Paths come from the servers' `default_replica_path` of `/clickhouse/tables/{uuid}/{shard}` and `default_replica_name` of `{replica}`, each server's macro its copy's name
- New servers fetch every part from the others, and a server serves once `system.replicas` shows its queue empty and its delay under a minute
- Every server takes inserts and queries, so `<instance>.part.internal` answers every server and no failover exists
- Inserts take `insert_quorum` of 2 where more than one server runs, so an acknowledged insert sits on 2 servers
- Raising `replicas` from one writes a `convert_to_replicated` file into each table's data folder, and ClickHouse converts that table at its restart inside the window
- Lowered counts drop a server's copy by `SYSTEM DROP REPLICA` after its server stops, its volume kept until `zirbana delete`
- Backups run on one server, since every server holds every part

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
- Its key is the backup bucket's writing key, and each chain sits under a prefix of its own
- Maintenance job deletes a chain only once its newest backup leaves the horizon, so no incremental outlives the full backup it reads
- Restore of one database is `RESTORE DATABASE "<n>" AS "<n>_restored" FROM S3(…)` of the newest backup at or before its time
- One `RENAME TABLE` statement then moves each table of `<n>` into `<n>_before_<time>` and each restored table into `<n>`, which both database engines take
- Restoring an incremental backup reads its base too, so naming the newest backup restores its chain
- Tried restores restore each database into a scratch server and runs `CHECK TABLE` over each table

## [06]-[UPGRADE]

- ClickHouse's major is its release year, 26 at this release, held per instance until a writer raises `major`
- Newer releases read every earlier release's parts, and a downgrade works within one year alone and only before a new feature is used
- Raised majors recreate the server from the new year's image over its volume inside the window, after its newest backup
- No raised major returns to an earlier year
- ClickHouse keeps one year's compatibility between servers of a cluster, and a one-replica instance upgrades with its downtime across any span

## [07]-[MOVE]

- Moves between machines of one form back up each database and restore it at the target, since both run one table engine
- Moves between a self-hosted form and ClickHouse Cloud copy table by table, since a SharedMergeTree backup restores into no self-hosted server
- Such a move applies the folder at the target, then runs `INSERT INTO <table> SELECT * FROM remoteSecure(<source>, …)` there per table
- Fence revokes `INSERT`, `ALTER`, and `CREATE` from the runtime, mover, and migrator users, then ends their running queries by `KILL QUERY`
- `Verify` compares each table's `count()` and `sum(cityHash64(*))` at both ends, and a difference stops before `Cutover` with the source's grants restored
- Streams its request moves keep their entries while the fence holds, and the mover resumes at the target from each stream's high-water
- Plans print the fence's length as the window of refused direct inserts, from the size of its last backup
- Move to ClickHouse Cloud opens the source's HTTPS port at its machine vendor's firewall to the service's published addresses for the move's life

## [08]-[EXPORTS]

Exports are `bucket({ streams: [...] })`, stream requests of its own app whose entries the mover writes into that bucket as files:
- Each window of a stream becomes one object `<key>/<first position>-<last position>.jsonl.zst`, JSON Lines compressed by Zstandard
- Mover commits the window's reach before its write, as a movement into ClickHouse does, so a replay names the same positions
- Each object is written under `If-None-Match: *`, so a replayed window meets 412 and completes with no second object
- Mover holds a key of its own on the bucket, allowed `PutObject` and `ListBucket` alone
- Windows close at 200,000 entries or 64 MiB or one minute, whichever comes first, so files stay a size every query engine reads whole
- Each bucket option holds, so `expire` ages exports and `lock` keeps each file unchanged
- Removal of a stream from `streams` stops its group and keeps every written file
- ClickHouse, DuckDB, and any S3 reader query those files in place
