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
- Share no request wants -> `ALTER USER … HOST NONE`, which keeps its database and refuses every login, then `KILL QUERY WHERE user = '<user>' SYNC`
- HTTP requests each log in, a `session_id` among them, so no session of a retired user runs past its running queries
- No share drops a database or a user

Bounds:
- Each runtime user takes a settings profile of its own, so one app's query past its share fails alone and no other's
- Its `max_memory_usage_for_user` is its share of the server's memory, in proportion to the replicas of processes reaching its request, as PostgreSQL's roles divide connections

## [03]-[STRUCTURE]

Request's `structure` names a folder of SQL stating every table of its database, as PostgreSQL's does:
- Folder rules, its byte order, and its hash are PostgreSQL's, and the hash sits in the database's `comment`
- Fresh databases take the folder directly, its statements run in order as the migrator
- MIT `clickhouse-migrations` diffs a schema file into a numbered migration for review, refusing engine, sorting key, partition, and settings changes
- Atlas holds ClickHouse on its paid plan alone
- No open tool so applies a folder's whole structure with those changes as hazard kinds, and `shares` diffs it in its ClickHouse module
- Plan applies the folder in a helper container of the instance's own image and year, started for one plan with its end in a label, never the instance
- It reads both sides from `system.tables`, `system.columns`, `system.data_skipping_indices`, and `system.projections`
- It compares every table, view, materialized view, and dictionary
- Each comparison reads engine, partition key, sorting key, `TTL`, each column's type, default, and codec, each index, and each projection
- Columns, codecs, `TTL`, indexes, and projections change by `ALTER TABLE` in place
- Materialized view queries whose output columns match their target table change by `ALTER TABLE … MODIFY QUERY`, which reaches rows inserted after it alone
- Queries changing those columns change the target table with them, its rows keeping the old query's values unless `allow` lists that hazard kind
- Views and dictionaries are made again, a materialized view's target table kept
- Changed engines, partition keys, and sorting keys ClickHouse refuses to modify are a hazard kind
- Such a change applies only where `allow` lists its kind, as a copy into a new table
- Each plan diffs against the live database, so a hand change reads as `Drifted`, and the comment's hash names the folder last applied
- Tables a stream moves into keep `position` stored, never `EPHEMERAL`, since insert deduplication by token holds within its window alone and the stored position past it
- Changes that add apply before a release replaces any process, and changes that remove after the old release stops, as PostgreSQL's do

## [04]-[FORMS]

| [INDEX] | [FORM]                      | [RESOURCES]                                          | [BACKUP]                                         |
| :-----: | :-------------------------- | :--------------------------------------------------- | :----------------------------------------------- |
|  [01]   | `machine`                   | Container of the image, a volume per replica         | `BACKUP DATABASE` into the backup bucket         |
|  [02]   | `cluster`                   | StatefulSet of the image, a volume claim per replica | `BACKUP DATABASE` into the backup bucket         |
|  [03]   | `clickhousecloud.service()` | Service per instance, databases and users by SQL     | Its vendor's chain, and the same `BACKUP` beside |

`replicas` of a `place` row placing a ClickHouse instance counts its servers, one by default, each holding every table whole:
- Copies spread over locations, then machines, each a container on a machine of its own or a pod of its StatefulSet
- Every server runs ClickHouse Keeper inside it by its `keeper_server` configuration, one Raft quorum over the instance's servers, a lone server's included
- Instances of 2 servers run a third Keeper alone in a container on another machine, so a lost server keeps the quorum, and `plan` names that machine
- Each database is `CREATE DATABASE "<n>" UUID '<uuid>' ENGINE = Replicated('/clickhouse/databases/{uuid}', '{shard}', '{replica}')` on every server, its UUID drawn once and kept by the unit, so every server's copy meets one Keeper path
- `Replicated` databases run each DDL statement on every server from their Keeper log, an app's own `CREATE TABLE` among them, so a table made on one server exists on each
- `Replicated` databases convert no `MergeTree` to its replicated form, so every server and every runtime profile take `database_replicated_allow_only_replicated_engine` 1, ClickHouse Cloud's own default
- App code writing a table itself writes `ReplicatedMergeTree` with no arguments, which ClickHouse Cloud takes as SharedMergeTree
- Plain `MergeTree` is refused at its `CREATE` on every form, so app code reads alike under each
- Engine writes each `MergeTree` family engine of the folder in its `Replicated` form with no arguments
- Paths come from `/clickhouse/tables/{uuid}/{shard}` and `{replica}`, each server's macro its copy's name, and the database's own log gives every server one table UUID
- New servers take each database by its `CREATE DATABASE`, which replays its DDL log and fetches every part
- New servers serve once `system.replicas` shows their queue empty and their delay under a minute
- Every server takes inserts and queries, so `<instance>.part.internal` answers every server and no failover exists
- Inserts take `insert_quorum` `'auto'`, a majority of servers, so an acknowledged insert sits on a majority and 3 servers keep inserting through one's loss
- Instances of 2 servers so stop inserts while one is lost, which `plan` prints, and reads of another server lag an insert until it replicates
- Lowered counts drop a server's copy by `SYSTEM DROP DATABASE REPLICA` and `SYSTEM DROP REPLICA` after its server stops, its volume kept until `zirbana delete`
- Backups run on one server after `SYSTEM SYNC REPLICA` of each table there, so it holds every part another server acknowledged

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

- Each instance backs up daily by `BACKUP DATABASE "<n>"`, one statement per database, to `clickhouse/<instance>/<n>/<chain start>/<time>` of the backup bucket
- Destination is `S3(…)` on every form speaking S3, and `AzureBlobStorage(…)` under `azure.blob()`, ClickHouse's own engine for Blob REST
- ClickHouse refuses a backup over an existing destination, so a path naming database, chain, and time is written once
- Each daily backup is incremental by `base_backup` on its chain's full one, the base's path recorded beside it
- Full backups start a new chain every 7 days
- Its key is the backup bucket's writing key, and each chain sits under a prefix of its own
- Full backups take a lock of the horizon and 7 days once complete, so the base outlives the lock of each incremental reading it
- Maintenance job deletes a chain only once its newest backup leaves the horizon, so no incremental outlives the full backup it reads
- Restore of one database makes `<n>_restored` on every server under a UUID of its own, then runs `RESTORE DATABASE "<n>" AS "<n>_restored"` of the newest backup at or before its time
- Cutover fences the share's users as a move does, since ClickHouse applies a `RENAME TABLE` of many tables one at a time and a reader would meet a missing table
- `RENAME DATABASE` then takes `<n>` to `<n>_before_<time>` and `<n>_restored` to `<n>`, grants naming the database by name, and the users take their hosts again
- Restoring an incremental backup reads its base too, so naming the newest backup restores its chain
- Tried restores restore each database into a scratch server and run `CHECK TABLE` over each table

## [06]-[UPGRADE]

- ClickHouse's major is its release year, 26 at this release, held per instance until a writer raises `major`
- Newer releases read every earlier release's parts, and a downgrade works within one year alone and only before a new feature is used
- Raised majors recreate the server from the new year's image over its volume inside the window, after its newest backup
- No raised major returns to an earlier year
- ClickHouse keeps one year's compatibility between servers of a cluster, and a one-replica instance upgrades with its downtime across any span

## [07]-[MOVE]

- Moves between machines of one form back up each database and restore it at the target, since both run one table engine
- Moves between a self-hosted form and ClickHouse Cloud copy table by table, since a SharedMergeTree backup restores into no self-hosted server
- Target structure comes from the source's live definitions in `system.tables`, since an app with no folder states none, each engine written in the target form's own
- Stored tables are made and copied first, each row once, then materialized views and dictionaries in dependency order
- Self-hosted servers run every copy, reaching the service's native TLS port 9440 by `remoteSecure`, as `INSERT INTO FUNCTION remoteSecure(…) SELECT` toward the service and `INSERT … SELECT * FROM remoteSecure(…)` from it
- Service's IP access list takes the self-hosted machines' fixed egress addresses for the move's life, so no port of a machine opens
- Fence sets `HOST NONE` on the runtime, mover, and migrator users on every server, and ends their queries by `KILL QUERY … SYNC`
- It then waits until `system.mutations` holds no unfinished mutation of the database
- `Verify` compares each table's `count()` and `sum(cityHash64(*))` at both ends, and a difference stops before `Cutover` with the source's users taking their hosts again
- Streams its request moves keep their entries while the fence holds, and the mover resumes at the target from each stream's high-water
- Plans print the fence's length as the window of refused direct inserts, from the size of its last backup

## [08]-[EXPORTS]

Exports are `bucket({ streams: [...] })`, stream requests of its own app whose entries the mover writes into that bucket as files:
- Each window of a stream becomes one object `<key>/<first position>-<last position>.jsonl.zst`, JSON Lines compressed by Zstandard
- Mover commits the window's reach before its write, as a movement into ClickHouse does, so a replay names the same positions
- Each object is written under `If-None-Match: *` with the SHA-256 of its uncompressed lines in its metadata
- Replayed windows meet 412, or 409 from an R2 lock rule, and read that object's metadata by `HeadObject`, completing where its digest matches
- Digests that differ stop the export, naming the object, since a refusal proves an object present and never equal
- Entries a stream's retention removed before their window's write count in the export group's `dropped`, and its next window starts past them
- Mover holds a key of its own on the bucket, allowed `PutObject`, `GetObject` for its reads of metadata, and `ListBucket` alone
- Windows close at 200,000 entries or 64 MiB or one minute, whichever comes first, so files stay a size every query engine reads whole
- Each bucket option holds, so `expire` ages exports and `lock` keeps each file unchanged
- Removal of a stream from `streams` stops its group and keeps every written file
- ClickHouse, DuckDB, and any S3 reader query those files in place
