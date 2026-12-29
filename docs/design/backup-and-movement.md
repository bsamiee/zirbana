# [BACKUP_AND_MOVEMENT]

Declare `backups` in a named environment to archive data on your machines. Hosted PostgreSQL uses copies held by its supplier.

```ts
import { app, backend, backups, environment, machine, node, postgres, ssh } from 'zirbana';
import { aws } from 'zirbana/aws';

const shop = app('shop', node('./web'), { resources: { db: postgres() } });
const web = machine('web', ssh({ host: '203.0.113.7' }));
const archives = backups(aws.s3('archives'), {
    schedule: { every: '6h', keep: '7d' },
    deletion: { credential: 'PRUNE' },
});

export default backend('shop', shop, environment('production', web, archives));
```

Use an existing bucket or container separate from [deployment state](definition.md#05-stores). Keep access to both after a machine loss. Service archives omit login passwords. If state alone was lost, [recover access](#051-databases) from surviving services.

## [01]-[COVERAGE]

`plan` names resources without an archive destination and data outside coverage, including retained storage that has lost its declaration.

| [INDEX] | [SOURCE]                   | [RECOVERY_COPY]                                                        |
| :-----: | :------------------------- | :--------------------------------------------------------------------- |
|  [01]   | PostgreSQL on a machine    | One database with jobs, settings, roles and grants                     |
|  [02]   | `kv()`                     | Whole server with key expirations, under database `0`                  |
|  [03]   | SeaweedFS or RustFS bucket | [Visible objects and their properties](object-storage.md#021-archives) |
|  [04]   | Declared `volume()`        | Files in its recorded mount, unless it backs a service instance        |
|  [05]   | Hosted PostgreSQL          | Supplier backups and recovery times for one server                     |
|  [06]   | `cache()`, container files | Outside archive coverage                                               |
|  [07]   | Supplier bucket            | Outside archive coverage                                               |

PostgreSQL exports one snapshot per database. A key-value copy includes every app sharing that server. Captures across databases have no common recovery point, even in one run. Stop writers before capture when files, objects or stores must agree. Volume reads and bucket listings can mix changes from concurrent writes.

## [02]-[RUNS]

`backup create production` captures all covered data on demand. Select one database with `--instance main-app-shop-db --database shop_db`. Use the same selectors with `backup list`.

For creation, listing, rehearsal, restore and removal, `--resource` takes one address. Use `volume:uploads` for a declared volume, `bucket:media` for a named bucket or `app:shop/bucket:documents` for the `documents` resource of `shop`.

With `schedule`, `apply` installs a systemd timer on each source machine. Timers run without your computer and use sources and credentials from the last deployment. Without copied credentials, AWS, Google and Azure can use machine credentials. On-demand runs use the operator's credentials and temporary disk.

- Set `every` in whole minutes dividing a day or whole hours dividing a week. Slots use UTC
- Expect only one catch-up trigger after downtime, regardless of missed slots. An active service skips overlapping starts
- Set `within` to bound a run. It defaults to `every` and cannot exceed it. A timeout can leave later databases without a copy
- Leave space for temporary archives and PostgreSQL dumps. Key-value capture needs extra memory for pages that change during the copy

Databases on one server run in sequence. Other servers, buckets and volumes can run concurrently. An individual failure leaves completed uploads in place and reports the affected source. Retry a failed capture with `backup create` before the next slot.

Settings a PostgreSQL server changes from their defaults go into the metadata of each of its archives. S3-compatible stores hold about 100 of them, Google and Azure more. A capture with too many fails before its upload.

If an upload loses its reply, the next on-demand capture looks up its recorded ID at the original store. A completed upload stays beside the new copy. If the store is gone, use the reported `state settle` command to close that request.

## [03]-[FAILURE_AND_RETENTION]

Compare capture times per source. Writes after the latest usable copy can be lost. A running timer alone says nothing about upload success.

```sh
zirbana backup list production
zirbana daemon status daemon:backup production
zirbana connect machine:web production -- sudo journalctl --unit zirbana.shop.production.backup.service --lines 50
```

`backup list` includes former sources, scheduled and on-demand copies, holds and unreadable entries. Add `--versions` to include older copies, even those hidden by delete markers. A refused metadata read can leave intact bytes.

Copy a listed identifier into `ARCHIVE` for `backup test`, `backup remove` or self-hosted `backup restore`. Stores that report versions give `UUID@VERSION`. Keep that suffix to select an exact version. A UUID alone selects the current version. Restores that match a [machine recovery](#054-machine_loss) or an unfinished restore reuse the selected version.

`latest` compares capture times of eligible current copies and breaks ties by archive ID. Upload order can differ from capture order. Rehearsals, restores and machine replacement skip former bucket and volume contents saved during recovery when selecting `latest`.

Unreadable metadata on any current copy blocks a fresh selection of `latest` for that source. For `backup test` or a single-source restore, select a known readable copy by ID. Machine replacement needs `latest` for every newly lost source. Restore access to the unreadable metadata before retrying `apply --recover-machine`.

### [03.1]-[EXPIRY]

Archive writers run no cleanup. Set `deletion.credential` to a different [credential prefix](providers.md#01-accounts) for removal and pruning. Writers, restores and pruning agree through [entries beside the archives](../../crates/storage/backup/README.md#03-retention), so the deletion login needs to [create objects there](../../crates/storage/backup/README.md#04-stores) too. Set `deletion.on` to a machine that writes no archives for scheduled pruning.

Pruning needs a schedule. It considers current versions only. For each eligible source it counts back `keep` from the latest scheduled archive, by its capture time or its store receipt, whichever came first. Failed uploads leave that cutoff unchanged. Shortening `keep` can expire earlier copies on the next prune.

- Pruning keeps copies reserved for recovery, the newest scheduled copy and the newest successfully rehearsed copy
- Former bucket and volume contents saved by a restore qualify for pruning after their own deadline
- Ordinary on-demand archives, unreadable entries, active holds, protected data and sources outside the schedule stay
- Pruning ends unfinished S3 uploads older than `every`. Google and Azure delete theirs after a week
- Partial deletion leaves completed removals in effect. Review reported failures before retrying

Preview with `backup prune production` and add `--apply` to delete. Pruning skips sources with pending reservations. With a recorded deployment, manual `--apply` releases abandoned reservations on eligible sources after pruning. A later run can then expire those copies.

Set `lock` to a duration for per-archive retention on AWS, B2 or compatible S3 storage with Object Lock enabled. Store holds can outlast `keep`. [App bucket expiry and locking](object-storage.md#01-options) operate independently.

### [03.2]-[REMOVAL]

`backup remove` needs a specific identifier and refuses `latest`. It previews deletion even for an unreadable archive. Add `--apply` to delete it. Recorded protection, pending restores, machine recovery, former data deadlines and active holds can block removal. Missing metadata can hide a hold. A versioned bucket can hide a copy and retain its bytes when the version ID is unknown.

After a lost reply, apply the saved removal plan again. It reports a copy that is already gone and refuses to delete another one that took its place.

```sh
zirbana backup remove production main-app-shop-db shop_db "$ARCHIVE"
zirbana backup remove production --resource volume:uploads --archive "$ARCHIVE"
```

## [04]-[TEST]

`backup test` restores an archive into temporary storage, then removes the temporary copy. Rehearsals read the selected version and compare its digest. Results apply to that capture alone. A replacement under the same ID needs its own rehearsal.

Publishing a rehearsal result requires a read claim on backups in the configured deployment state store. Local database rehearsals can use an empty store. While the claim is active, `backup prune --apply` stops without deleting anything.

Database and key-value rehearsals start an isolated Docker server. Keep its captured image available by digest locally or at its registry.

```sh
zirbana backup test production main-app-shop-db shop_db "$ARCHIVE" --machine machine:web
zirbana backup test production kv-app-shop-cart 0
zirbana backup test production --resource volume:uploads --archive "$ARCHIVE" --machine machine:web
zirbana backup test production --resource bucket:media
zirbana backup test production --live app:shop/database:db
```

Omit the archive ID for `latest`. Databases and volumes use local Docker unless you give `--machine`. Volume rehearsals extract files into a temporary volume. Buckets need room for a temporary bucket on their own server. Use `--live` alone with an app database or key-value address to capture and rehearse on its host without object storage.

PostgreSQL compares row counts and aggregate hashes for tables outside extensions, locale and total large-object counts and bytes. Noncycling sequences outside extensions must reach their captured positions in the direction of increment. `pg_amcheck` examines supported tables and indexes. Inspect `restored.changed` in JSON for differences in extensions, extension tables, materialized view population and subscriptions. Restore omits subscriptions.

Key-value rehearsals report how many keys loaded. Keys can expire between capture and rehearsal. Rehearsals do not run application code.

With a controller, set `monitoring.rehearsals.every` to rehearse the latest available copies. Databases and volumes use scratch storage on `rehearsals.on` or the controller's selected machine. Rehearsal success and scheduled archive freshness have [separate alerts](observability.md#043-continuous_evaluation).

## [05]-[RECOVERY]

`backup restore` previews replacement. Add `--apply` to plan and run in one command. To run the plan you reviewed, save it with `--out` and pass that file to `apply --plan`. Saving a plan keeps the selected archive IDs, versions and digests but reserves no copies. Use `--json` with `--out` to read the preview on standard output even when the engine seals the saved file.

For self-hosted restores, `--keep-until` sets how long former data stays. Give a future RFC 3339 timestamp or Unix seconds. Without it, recovery needs a schedule and adds `keep` to planning time. Allow time for recovery and inspection. An unused plan expires at that deadline. A restore that has begun can always be finished or undone, also after it. Retrying does not extend retention for data already saved.

```sh
zirbana backup restore production main-app-shop-db --database shop_db --archive "$ARCHIVE" --out restore.json
zirbana apply --plan restore.json
```

Without a selection, a new `backup restore production` plan uses pending [machine recovery](#054-machine_loss) selections first. When none remain, it selects the latest copies of all covered self-hosted PostgreSQL and key-value databases. A missing archive can block the whole plan.

One plan holds databases, key-value stores, buckets and volumes alike. Each of its `entries` names the `data`, the `machine`, the `owners` that stop, the `archive` and the `change`. An environment has one unfinished restore at a time.

To select an archive by ID, name a service and `--database`, or use `--resource`. Use `--database 0` for a key-value server. Adopt an `existing` database before replacing it. Plans name affected resources and compare PostgreSQL inventories or loaded key counts at review time.

Self-hosted restores and machine replacements reserve each source and selected copy in storage before recording a recovery request in deployment state. Reservations block `backup prune` and `backup remove` for that source. Keep store lifecycle rules from deleting the [entries of reservations](../../crates/storage/backup/README.md#03-retention) or reserved copies.

If reservation fails, recovery tries to release new reservations. An interruption can leave [abandoned reservations](#031-expiry).

Pending deletion blocks reservation of that copy. Let deletion finish, then select a surviving copy.

Stop independent writers and relays before recovery. For self-hosted data, recovery stops dependent apps, containers and daemons it finds through declared or recorded dependencies, including workloads that mount a service's named volume directly. It also stops backups and the outbox relay on affected machines.

Recovery refuses to start if a writer container is already paused. Stop the container or resume it before retrying the restore.

### [05.1]-[DATABASES]

If deployment state was lost but data survived, [locate the original machine and volumes](machines.md#073-lost_state). Keep existing service containers and poolers in place. Run `zirbana apply production` with the same service names, engines and mounts.

`apply` reads administrator credentials from an access file on each service volume. A different service or engine in that file blocks reuse. If the file is absent, `apply` looks for a matching project container that mounts that volume.

- PostgreSQL uses PgBouncer's login file when present or the server's password file for `postgres` otherwise
- Valkey and Redis use their administrator login file and can start with new credentials if it is missing
- SeaweedFS and RustFS need an encryption key in the container environment and a readable administrator file

Administrator rotation can prevent subsequent PostgreSQL password logins as `postgres`. SeaweedFS reuses its administrator. RustFS uses its root password to create a new service account.

`apply` generates missing app passwords and bucket keys. Refresh connections outside the deployment before reopening traffic.

Review schema compatibility with deployed code. Recovery brings back archived schema and jobs. A later `apply` reconciles declared schema.

PostgreSQL needs at least the major version recorded in each archive and a `pg_restore` that reads directory dumps with Zstandard compression and planner statistics. Rehearsal uses the captured image. A different target can still lack required extensions. Leave at least the database size at capture plus `max_wal_size` free for each staged copy.

PostgreSQL restricts new connections and ends existing sessions. Prepared transactions, replication slots or subscriptions on a serving database can block exchange.

PostgreSQL recovery reads relay progress from declared and previously recorded databases. An unread peer, a restored position behind live receipts or pruned history, or incompatible sender and receiver positions can stop exchange. Even matching positions cannot recover application writes after capture or undo [outside effects](jobs-and-streams.md#08-retention_and_removal).

Refusals before the exchange remove what was loaded and start the paused writers again. A canceled command leaves the restore as it is, so repeating the same request or saved plan goes on from there. PostgreSQL exchanges names in one transaction per database. A key-value restore restarts its server and replaces all prefixes. Clients reconnect with existing logins.

No transaction spans databases. Failure during exchange can leave some copies serving and writers stopped. Resume an unfinished restore with the same request or saved plan before reopening access.

Inspect `verified` in JSON for [reported differences](#04-test) by PostgreSQL database. Recovery reports where former data remains on each server. PostgreSQL leaves former databases closed to connections. Recover any intervening writes you need before removal.

`backup forget production "$RESTORE"` previews removal of those database copies together. Add `--apply` after their retention ends. Use the restore ID, distinct from each input archive ID.

### [05.2]-[HOSTED_DATABASES]

`backup restore production main` lists supplier backups for a managed PostgreSQL instance. Select a ready backup ID or a time with `--at`. Plans refuse a time the supplier keeps no log for.

```sh
zirbana backup restore production main "$BACKUP" --out restore.json
zirbana backup restore production main --at 2026-12-24T14:05:00Z --apply
```

Planning requires a public endpoint on the source. Allow [operator access](postgresql.md#061-admission) to the replacement too. Stop writers before cutover.

Recovery orders a replacement in the same location and applies capacity and admitted sources. Before moving any apps, it opens an administrator SQL session on that server.

After the restore, one change sets size and sources. At RDS it also enables managed administrator credentials, and recovery reads the login from Secrets Manager.

Cloud SQL and Azure plans need the administrator password in state. If PostgreSQL rejects it, recovery sets the password on the replacement to the recorded value and tries again.

If the session fails, state still points to the original server. Restore operator access and repeat the same request to reuse the replacement. Once connected, recovery records the new server and applies the environment. An interrupted rollout can leave apps using different servers. Later writes to either server stay there.

- After a lost reply during ordering, retry with the same source and point. Resolve an uncertain order before replacing it
- Remove a failed replacement by its reported ID at the supplier before ordering another
- After state selects the replacement, run `apply` to finish moving apps. Leave `adopt` unchanged even when it names the former server
- Both servers incur charges. Use `state inspect` to find `former` and delete it at the supplier once its data is no longer needed
- For an instance under `existing`, restore it at its supplier and declare the new ID

### [05.3]-[VOLUMES_AND_BUCKETS]

`backup restore production --resource volume:uploads --archive "$ARCHIVE"` previews replacement. On apply, recovery stops running containers using that volume and clears its contents before extracting files into the recorded mount.

For `--resource bucket:media`, review additions, replacements and removals with the [destination server's conditions](object-storage.md#022-restore_conditions). Adopt an `existing` bucket before replacing its contents. Recovery writes missing and changed objects before removing keys absent from the archive.

Saved plans keep the reviewed operations and conditions. Before queuing a restore, `backup restore --apply` and `apply --plan` report each bucket's conditions on standard error by default. Use `--progress json` for [`bucketRestore` events](../../cli/README.md#03-results) with `address` and `conditions`. Execution proceeds without a prompt. Read the completed report on standard output for the outcome.

Recovery archives former contents before changing the volume or bucket and reserves that copy against pruning during replacement. An interruption can leave partial contents and stopped containers. Repeat the same restore to finish.

If a restore cannot save the former contents and starts the writers again, recovery refuses the old saved plan. Review a fresh `backup restore` plan. Its new archive ID lets recovery save any writes made since the earlier upload.

During bucket replacement, a retry skips completed changes. Each remaining operation must match the reviewed store type, key, revision and conditions. If another write invalidates the plan, preview the same restore again. When a former copy already exists, applying the revised plan saves the changed bucket in a separate archive. Copies that recovery has yet to save keep the deadline of the plan. State a later `--keep-until` with the preview to extend it.

Each entry of the result lists the copies of its former contents in `formerArchives`, oldest first. Use an `id` from there to go back. After the `keepUntil` of a copy, pruning or `backup remove` can delete it.

### [05.4]-[MACHINE_LOSS]

For a [lost machine](machines.md#071-replacement) the environment can order again, keep traffic off the replacement until recovery finishes. Run the first command alone when all data survives on attached disks. For a server you operate over SSH, follow [manual recovery](machines.md#072-manual_recovery).

```sh
zirbana apply production --recover-machine machine:worker
zirbana backup restore production --json --out recovery.json
zirbana apply --plan recovery.json
```

Keep the lost services' engines, volumes and resource ownership unchanged. Before ordering a replacement, `apply` reserves the latest archive for each lost database, key-value store, bucket and declared volume under [backup coverage](#01-coverage).

Repeat an interrupted `apply production --recover-machine machine:worker` with the same archive store. A retry can choose newer copies until state records the selections. A second loss preserves outstanding selections and adds any newly lost sources. Replacement reads archive metadata. Restore reads the bytes and refuses a copy whose version, digest or capture metadata differs from the selection.

Machine replacement can succeed while workloads wait for their data. Read `plan.awaitingRestore` in the applied result to see which data each change needs. Captures skip pending sources and the outbox relay omits their databases.

While machine recovery selections remain, a new `backup restore production` targets those selections alone. To restore one source, select its instance and database or use `--resource`. Omitting the archive ID, giving `latest` or naming the reserved UUID uses the reserved version. Choose another archive or version explicitly before starting the restore to override that selection. An unfinished restore requires the same selection.

Review `scope` in the CLI's JSON preview before applying the saved file. A new plan without a selection uses `machineRecovery` for pending selections and `allDatabases` otherwise. A single database or key-value restore uses `database`. Each lost source under `restores` or `resources` names its replacement request in `recovery`. After a separate restore or another machine replacement, review a new plan for the remaining selections.

Before pausing writers, a new combined restore compares the reviewed selections, destinations and bucket changes with current observations. These reads do not lock the buckets. Recovery exchanges databases first. A later bucket conflict can leave databases restored while volumes or buckets still need work. Resume the combined restore before starting a different one.

Each workload waits for all its data, even after a successful restore of one source. Recovery releases reservations for restored data and skips release and seed tasks.

Recovery chooses a release for each affected app independently. Keep each recorded release's published image available on the target or in its original repository. A missing or incompatible image can block restart. For apps without such a release, recovery uses the captured definition and builds from source where needed.

If deployment fails, resume the unfinished restore. After a lost reply, apply the same saved plan. Once all selections clear, a new unqualified restore again targets every covered database.

## [06]-[MOVES]

Placement refuses changes that strand data on another machine, instance or supplier. For an offline move, stop writers and take a verified copy before removing the declaration. Apply its removal and release retained data with `destroy --delete`. Declare the new location, apply and recover before reopening writes.

After an [applied rename](definition.md#021-aliases), use the bucket or volume's current address with `--resource`. State keeps its original archive address for new captures, pruning and machine recovery. Review a fresh plan after a rename.

While a resource owns its original archive address, a new resource that reuses the name stays outside coverage. After [state loss](machines.md#073-lost_state), the disk's `.volumes` catalog preserves that exclusion even if you recover the new volume first. Use the renamed volume to rehearse, restore or remove those archives.

Keep the original instance and native database name to locate database archives. A different database identity needs an explicit transfer through the [PostgreSQL](../../crates/databases/postgres/README.md#02-recovery) or [Valkey](../../crates/databases/valkey/README.md#04-copies) library.

## [07]-[COPIES]

Checkouts start with the declared schema and what its seeds write. `copy` starts one with the data of another checkout of the same backend instead:

```sh
zirbana copy ../main
zirbana up
```

`zirbana copy production` takes the newest [sanitized archive](#073-sanitized_archives) of each resource instead.

End `up` and `exec` in the checkout that receives the data first. The other one can stay in use. Its data is read as its last `up` or `apply` left it, so edits it has not applied change nothing. When none of its servers run, `copy` starts them until it is done.

- Databases, key-value stores and buckets match by address or [former address](definition.md#021-aliases), whichever server they are on
- `--resource` selects some of them. Plain volumes need it, as writers wait until a volume is read to its end
- Resources that the other checkout lacks start empty. The next `up` brings the copied schema to the one this checkout declares
- Data that this checkout already holds is given up with `--replace` alone
- `--expire 7d` removes all data of this checkout after that time, unless a session uses it. Checkouts with data of their own refuse it
- Later copies of some resources keep the expiry and the choice on scheduled work, unless they state another. One of all starts over

Repeat a `copy` that was interrupted to load everything again. Without that, the next `up` or `exec` finishes one that had loaded everything and gives up any other. Databases then keep what they held before, and key-value stores, buckets and volumes it had begun to write are empty.

### [07.1]-[CUTOFF]

Everything that writes in the other checkout waits until each snapshot exists: app containers, declared containers and daemons, scheduled work, and messages on their way from one database to another. A volume, and a bucket that keeps no versions, are read in full for that. Then it goes on, also when the copy fails or its process is killed. Clients see a slow answer. The report states how long the wait was, and the first and last moment the data is from. A request on its way at that time can be in one database and missing in the next.

Programs on your computer that use a server of the other checkout, such as a debugger or a command of `exec`, keep writing. The report names each one with its process ID.

### [07.2]-[EFFECTS]

| [INDEX] | [WORK]                                  | [IN_THE_COPY]                                                 |
| :-----: | :-------------------------------------- | :------------------------------------------------------------ |
|  [01]   | Unfinished jobs, dead letters, outbox   | [Left out](../../crates/messaging/jobs/README.md#042-copies)  |
|  [02]   | Scheduled processes, daemons and queues | Off until `zirbana up --schedules`, then from their next time |
|  [03]   | Seeds                                   | Skipped for copied databases                                  |
|  [04]   | Release tasks                           | Run once, as the copy is another database                     |

Apps can still repeat an effect. One that derives an idempotency key from its own rows sends the same key from both checkouts, and one that looks for due invoices finds them in both. Give each checkout a test account at suppliers it charges or notifies.

### [07.3]-[SANITIZED_ARCHIVES]

Checkouts and previews can have the shape and size of production's data without its people. Each resource states what a copy leaves out, and the environment makes a second archive of it, where its data already is:

```ts
import { app, backend, backups, bucket, environment, kv, machine, node, postgres, ssh } from 'zirbana';
import { aws } from 'zirbana/aws';

const shop = app('shop', node('./web'), {
    resources: {
        db: postgres({ structure: './sql', copies: { omit: ['audit.*'], sanitize: './sanitize' } }),
        carts: kv({ copies: { omit: ['session:*'] } }),
        media: bucket({ copies: { omit: ['exports/*'] } }),
    },
});
const web = machine('web', ssh({ host: '203.0.113.7' }));
const archives = backups(aws.s3('archives'), { schedule: { every: '6h', keep: '7d' }, sanitized: { every: '1d', keep: '7d' } });

export default backend('shop', shop, environment('production', web, archives));
```

| [INDEX] | [FIELD]           | [RESOURCE]   | [LEAVES_OUT]                                                            |
| :-----: | :---------------- | :----------- | :---------------------------------------------------------------------- |
|  [01]   | `copies.sanitize` | `postgres()` | What the SQL files of this folder change, relative to the app's source  |
|  [02]   | `copies.omit`     | `postgres()` | Rows of tables that match, as schema and name such as `public.sessions` |
|  [03]   | `copies.omit`     | `kv()`       | Keys that match, as the app writes them                                 |
|  [04]   | `copies.omit`     | `bucket()`   | Objects whose name matches                                              |

- Resources without `copies` get no sanitized archive, so nobody hands one out by forgetting a field
- Resources without an archive start empty in a checkout or preview, and the report names them. When none has one, `copy` and the plan fail
- State `copies: {}` to copy a resource unchanged. `*` stands for any characters in `omit`, which also applies to a copy from another checkout
- SQL files run in name order as an administrator, in one `psql` session without its backslash commands
- Buckets are read as they are now. Objects keep their contents, metadata and tags, so omit those that name a person
- PostgreSQL at a supplier is read over an administrator session, on a machine of the environment that can reach it
- Buckets at a supplier and resources bound to an endpoint are outside the coverage, and the report lists them

```sh
zirbana backup create production
zirbana backup create production --sanitized
zirbana backup list production --sanitized
zirbana copy production
```

Databases and key-value stores come from their newest archive and keep its cutoff, so make one before the first sanitized one. One resource is prepared at a time. The machine that serves it needs room for a second copy of the database.

With `sanitized` in the policy, `apply` installs the timer `backup-sanitized` on each source machine, beside the one for original archives. In these cases the plan refuses it, and `backup create --sanitized` does the work instead:
- PostgreSQL databases with `copies` are at a supplier, as no machine holds the login of its administrator
- SQL files need 128 KiB or more with their settings, as Linux hands a service less than that in one variable

### [07.4]-[ORDER_OF_SANITIZING]

Databases load into a server without network. Whatever a step leaves behind is removed by a later one:
1. SQL of the team runs. Triggers fire, and one that queues the former row writes original values again
2. `omit` empties its tables, with the rows such a trigger wrote, and restarts their sequences
3. Jobs and messages go, `pg_cron` jobs stop, `pgmq` queues with their archives empty, and subscriptions and foreign logins are dropped
4. Materialized views refresh, and planner statistics are deleted and made again, as they hold the most common values of each column
5. Settings of the database and its roles return to their defaults, as one can hold the salt of a hash
6. PostgreSQL dumps the result into a new archive

Names of roles, comments, defaults, function bodies and the texts of `pg_cron` jobs stay, as they are definitions. Large objects stay too, and the report counts them. Remove either in the SQL when it names a person.

Reports name a failed file with its line and SQLSTATE. Errors that are not about definitions withhold their message, because it can quote a row and a scheduled run writes it to the journal of its machine. Run the file against a checkout to read the whole message.

### [07.5]-[ACCESS_TO_SANITIZED_ARCHIVES]

Sanitized archives have a prefix of their own, `<backend>/<environment>/sanitized/`. Give developers and the jobs of previews a login for the store that lists and reads this prefix alone. The engine takes it from their own environment variables or ambient login, never from the secret source of the environment.

- `backup create --sanitized` reads the original archive through the computer it runs on. The timer keeps it on the machine
- Pruning expires what the timer made by the `keep` of `sanitized`, under the rules of [expiry](#031-expiry)
- Archives made on request stay until you remove them
- They have no object lock, even where `lock` protects the others, so an archive whose SQL had a mistake can be deleted:

```sh
zirbana backup remove production --sanitized --resource app:shop/database:db --archive "$ARCHIVE"
```

### [07.6]-[PREVIEWS_WITH_DATA]

State `data` in the preview policy of [delivery](releases.md#061-previews) to start each new preview from the newest sanitized archives of an environment:

```ts
preview: { environment: staging, lifetime: '7d', data: production },
```

Previews load them once, before their schema is compared and their release tasks run. The plan names each archive with the time of its data. Later pushes keep the data, and a resource they add starts with its schema and seeds. When a load is interrupted, the next delivery discards what it began and loads the archives that are newest then.

Schema changes of a pull request are compared once the tables are loaded, so the plan cannot list them. One that needs `allow` ends the deployment there.

Scheduled processes and queues stay off, so no preview repeats what production does by the clock. State `schedules: true` to run them. A changed policy takes effect with the next push.

Jobs of the generated workflow read the archives with the store variables of their [GitHub environments](releases.md#06-delivery). Save the login that reads the sanitized prefix in `<template>-plan` and `<template>`, under the names that the store of `data` uses.

## [08]-[NOT_BUILT]

- Name shared disks, hosts and sites in plans so teams can choose archives that survive a source failure
- Retain compatible server images for as long as recovery depends on them
- Lock single archives at Google Cloud Storage and Azure Blob Storage, as at S3. Both suppliers can hold one object until a date
- Point-in-time recovery needs a physical base and contiguous WAL on a known timeline. Report recoverable intervals and retain their dependencies
- Online moves must follow changes until writers stop and copies agree. After target writes begin, returning requires transferring those writes
- Across PostgreSQL versions or suppliers, follow rows by logical replication and refresh sequences after stopping writes where supported
- Transfer roles, DDL, large objects and unlogged tables separately. Logical row replication excludes them
- Online volume copies need consistent snapshots. Bucket moves need version and hold mappings when destination IDs differ
- Sanitize hosted PostgreSQL on a temporary copy of its server at the supplier, which costs one server until the archive is stored
- With that copy, raw rows never leave the supplier, and an environment without a machine can make sanitized archives
- Previews load sanitized archives. A copy of the server for each preview would cost a whole server and have to be sanitized every time
- AWS, Azure, DigitalOcean and Cloud SQL share no storage with a copy. With a supplier that does, previews can branch from one sanitized branch
- A restore that can never finish keeps its environment closed to `apply`, `rotate` and `destroy`, as no command gives it up
- A restore of a hosted database records the new server before its apps move there. Interrupted in between, the apps still use the former server, and nothing in the state says so. Repeating the restore finishes it
- No test shows that an interrupted restore of a key-value store finishes after its container was made again. Compare the keys after repeating it
