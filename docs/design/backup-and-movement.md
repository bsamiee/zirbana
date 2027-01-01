# [BACKUP_AND_MOVEMENT]

Declare `backups` in a named environment to archive data on your machines. Hosted PostgreSQL uses copies held by its supplier.

```ts
import { app, backend, backups, environment, machine, node, postgres, ssh } from 'zirbana';
import { aws } from 'zirbana/aws';

const shop = app('shop', node('./web'), { resources: { db: postgres() } });
const web = machine('web', ssh('203.0.113.7'));
const archives = backups(aws.s3('archives'), {
    schedule: { every: '6h', keep: '7d' },
    deletion: { credential: 'PRUNE' },
});

export default backend('shop', shop, environment('production', web, archives));
```

Use an existing bucket or container separate from [deployment state](definition.md#05-stores). Keep access to both after a machine loss. Service archives omit login passwords. If state alone was lost, [recover access](#051-databases) from surviving services.

## [01]-[COVERAGE]

`plan` names resources without an archive destination or schedule and data outside coverage with the reason, such as retained storage that has lost its declaration, a volume without a published version or data of a lost machine until it is restored. In JSON, `backupCoverage` lists both, also in an environment without `backup`. It also names data that is lost together with its archives, as an S3-compatible `store` on one of your machines stands in the same `site` or zone.

| [INDEX] | [SOURCE]                   | [RECOVERY_COPY]                                                        |
| :-----: | :------------------------- | :--------------------------------------------------------------------- |
|  [01]   | PostgreSQL on a machine    | One database with jobs, settings, roles and grants                     |
|  [02]   | `kv()`                     | Whole server with key expirations, under database `0`                  |
|  [03]   | SeaweedFS or RustFS bucket | [Visible objects and their properties](object-storage.md#021-archives) |
|  [04]   | Declared `volume()`        | Files in its recorded mount, unless it backs a service instance        |
|  [05]   | Published versions         | Files of the [selected version](machines.md#054-shared_filesystems)    |
|  [06]   | Hosted PostgreSQL          | Supplier backups and recovery times for one server                     |
|  [07]   | `cache()`, container files | Outside archive coverage                                               |
|  [08]   | Supplier bucket            | Outside archive coverage                                               |
|  [09]   | Volume in a cluster        | Files of its [claim](clusters.md#07-recovery), beside its programs     |

PostgreSQL exports one snapshot per database. A key-value copy includes every app sharing that server. Captures across databases have no common recovery point, even in one run. Stop writers before capture when files, objects or stores must agree. Volume reads and bucket listings can mix changes from concurrent writes.

### [01.1]-[NAMES_OF_DATA]

Every `backup` command names data in one word, and an archive of it in the next:

| [INDEX] | [WORD]                      | [DATA]                                                                               |
| :-----: | :-------------------------- | :----------------------------------------------------------------------------------- |
|  [01]   | `app:shop/database:db`      | Database `db` of the app `shop`, as its definition declares it                       |
|  [02]   | `app:shop/kv:cart`          | Key-value server that holds `cart`, as a whole                                       |
|  [03]   | `app:shop/bucket:documents` | `documents` bucket of the app `shop`                                                 |
|  [04]   | `bucket:media`              | Named bucket                                                                         |
|  [05]   | `volume:uploads`            | Declared volume                                                                      |
|  [06]   | `main/shop_db`              | One PostgreSQL database by its server, also one that no definition declares any more |
|  [07]   | `main/0`                    | Whole key-value server                                                               |
|  [08]   | `main`                      | Whole PostgreSQL server, for `backup restore` alone                                  |

With `--sanitized`, the same words select the archives for previews and checkouts. SDK calls and tools take them as `data`, and the archive as `archive`. For `backup-test`, both stand in `source.archived`.

## [02]-[RUNS]

`backup create production` captures all covered data on demand. To select some of it, name the data in [one word](#011-names_of_data), as with `backup list`.

With `schedule`, `apply` installs a systemd timer on each source machine. Timers run without your computer and use sources and credentials from the last deployment. Without copied credentials, AWS, Google and Azure can use machine credentials. On-demand runs use the operator's credentials and temporary disk.

- Set `every` in whole minutes dividing a day or whole hours dividing a week. Slots use UTC
- Expect only one catch-up trigger after downtime, regardless of missed slots. An active service skips overlapping starts
- After a boot, that trigger starts once Docker does, and waits up to a minute for its answer
- Set `within` to bound a run. It defaults to `every` and cannot exceed it. A timeout can leave later databases without a copy
- Leave space for temporary archives and PostgreSQL dumps. Key-value capture needs extra memory for pages that change during the copy

Databases on one server run in sequence. Other servers, buckets and volumes can run concurrently. An individual failure leaves completed uploads in place and reports the affected source. Retry a failed capture with `backup create` before the next slot.

Settings a PostgreSQL server changes from their defaults go into the metadata of each of its archives. Amazon S3 holds about 100 of them, and R2, Google and Azure more. Captures with too many are refused, and the store keeps nothing of them.

When `backup create` is killed or an upload loses its reply, repeat the command. It makes a new archive, and one that was completed before stays beside it. `backup list` names an archive only once its upload is complete.

### [02.1]-[CONTINUOUS_ARCHIVES]

With `continuous`, each PostgreSQL server on your machines sends its write-ahead log to the store of `backups`, below `<backend>/<environment>/continuous/`:

```ts
const archives = backups(aws.s3('archives'), { continuous: { keep: '14d', recoveryPointObjective: '5m' } });
```

[pgBackRest](https://pgbackrest.org) does this inside the container of the server, and each server has a stanza of its own, named after its instance. The first `apply` restarts the server once for `archive_mode`, which the plan shows. A changed login takes effect without a restart. Until the store answers, the log stays on the disk of the server, and `recovery-point-late` opens once changes are older than `recoveryPointObjective`.

Recoveries start from a base backup and replay the log since. The timer `base-backup` stands on each machine with a PostgreSQL server and asks every hour whether one is due. `baseBackups.every` is a day by default, and every 7 days a whole copy follows in place of what changed. So the first one is there within an hour or so of the `apply`, and one that failed is tried again. At a standby the timer does nothing. After a failover it goes on at the new writer without an `apply`.

`schedule` goes on copying the databases of these servers. Sanitized archives and moves to another major version or supplier start from these copies.

Servers keep the login of the writer, so the plan refuses one that ends or that pgBackRest cannot use:

| [INDEX] | [STORE]           | [LOGIN]                                            | [REFUSED]                                                     |
| :-----: | :---------------- | :------------------------------------------------- | :------------------------------------------------------------ |
|  [01]   | S3, S3-compatible | Access key, or at Amazon also the machine's role   | Session token, web identity                                   |
|  [02]   | R2, B2            | Access key                                         | Session token                                                 |
|  [03]   | Google            | Key of a service account, or the machine's account | External account                                              |
|  [04]   | Azure             | Managed identity of the machine, no credential     | Client secret, access token, workload identity, chosen client |

pgBackRest removes a marker with each base backup, so the login of the writer has to delete objects below `continuous/backup/`. [Rights of each operation](../../crates/databases/postgres/README.md#0243-rights) says which, and how versions of the bucket keep what a stolen login deletes. `lock` covers none of these files.

`backup list production` shows to which moments each server can return, and what is wrong:

```text
main  any moment from 2026-12-15T02:10:44Z until 2026-12-29T20:41:07Z, and it goes on  timeline 1  14 base backups
```

One server has more than one line when something lies between them, such as a gap in the log, or a failover that began another timeline. In JSON, `servers` of the declared store lists the `intervals` and `problems` of each. When the server itself is silent, the command reads the store from your computer, which needs Docker for it. No interval is current then.

Controllers review the same archives. Alert `backup-late` opens for a server when a review finds one of these and the next review still does:
- No base backup completed for one and a half times `baseBackups.every`, or none at all once `every` has passed since the first review
- Log is missing between parts of the archive, or the history of a timeline
- Base backups hold damaged pages, or with `deletion` are older than `keep` allows
- Nothing is archived, or the server counts log as archived that the store does not hold

Archives that cannot be read leave an open alert as it is. How far the archive is behind the server is the subject of `recovery-point-late`.

Changes to an archive take turns. Whoever creates a stanza, takes a base backup, expires or restores one holds a [lease](../../crates/storage/backup/README.md#032-leases) in the store, on any machine and without the deployment state. `backup prune` clears the entries of ended leases, and without `deletion` they stay.

When `destroy` or a removal of databases needs a stopped server, it starts that server apart for a moment. What the server writes then waits on its disk, and its next regular start archives it.

## [03]-[FAILURE_AND_RETENTION]

Compare capture times per source. Writes after the latest usable copy can be lost. A running timer alone says nothing about upload success.

```sh
zirbana backup list production
zirbana daemon status daemon:backup production
zirbana connect machine:web production -- sudo journalctl --unit zirbana.shop.production.backup.service --lines 50
```

`backup list` includes former sources, scheduled and on-demand copies, holds and unreadable entries. Add `--versions` to include older copies, even those hidden by delete markers. A refused metadata read can leave intact bytes.

Copy a listed identifier, which is `id` in JSON, into `ARCHIVE` for `backup test`, `backup remove` or self-hosted `backup restore`. Stores that report versions give `UUID@VERSION`. Keep that suffix to select an exact version. A UUID alone selects the current version. Restores that match a [machine recovery](#054-machine_loss) or an unfinished restore reuse the selected version.

`latest` compares capture times of eligible current copies and breaks ties by archive ID. Upload order can differ from capture order. Rehearsals, restores and machine replacement skip former bucket and volume contents saved during recovery when selecting `latest`.

Unreadable metadata on any current copy blocks a fresh selection of `latest` for that source. For `backup test` or a single-source restore, select a known readable copy by ID. Machine replacement needs `latest` for every newly lost source. Restore access to the unreadable metadata before retrying `machine replace`.

### [03.1]-[EXPIRY]

Archive writers delete no archive. Set `deletion.credential` to a different [credential prefix](providers.md#01-accounts) for removal and pruning. Writers, restores and pruning agree through [entries beside the archives](../../crates/storage/backup/README.md#03-retention), so the deletion login needs to [create objects there](../../crates/storage/backup/README.md#04-stores) too. In an Azure container that keeps versions, as one with `lock` does, it needs the role `Storage Blob Data Owner`. No smaller built-in role may delete a version, and `backup prune` names the missing right. Set `deletion.on` to a machine that writes no archives for scheduled pruning.

Pruning needs `schedule`, `sanitized` or `continuous`. It considers current versions only. For each eligible source it counts back `keep` from the latest scheduled archive, by its capture time or its store receipt, whichever came first. Failed uploads leave that cutoff unchanged. Shortening `keep` can expire earlier copies on the next prune.

- Pruning keeps copies a restore reserved, the newest scheduled copy and the newest successfully rehearsed copy
- Former bucket and volume contents saved by a restore qualify for pruning after their own deadline
- Ordinary on-demand archives, unreadable entries, active holds, protected data and sources outside the schedule stay
- Archives of a protected server stay for each database it ever had, also in a store the environment left
- Pruning ends unfinished S3 uploads older than `every` of the schedule they belong to
- Google and Azure delete theirs after a week, also without pruning
- At S3, the next archive of the same data does that, if its login may [end uploads](../../crates/storage/backup/README.md#04-stores)
- When you cancel `backup create`, it ends its S3 upload before it returns. Interrupt it again to skip that, and pruning ends the upload later
- Pruning goes on with the other sources when one fails. Completed removals stay in effect, and the command reports them with each failure
- `backup prune --apply` asks for its claim on backups before each change, and changes nothing more once another command took it over
- Runs that lose their claim, reach `within` or are interrupted finish the request they are at
- Reports of such a run say once why, and name what was deleted and each copy and source left for the next run
- Each run also finishes deletions of an earlier one that was killed

Preview with `backup prune production` and add `--apply` to delete. Both name every copy past `keep` that stays, with the reason. Pruning skips sources that an unfinished restore or a machine recovery still needs, with every database of their server. With a recorded deployment, both count a restore that has ended as gone, and `--apply` releases its reservations and expires what they alone kept.

In JSON, `subjects` lists `expired` and `remaining` copies of each source, archives and base backups alike, with the `need` that keeps one, or `overdue` for a copy whose deletion failed or was not reached. `restorableSince` is the capture time of the oldest copy left, or the first moment a continuous archive still reaches, and `findings` holds what could not be read, deleted or reached. Each source names its `store` and `folder`. Sources that could not be examined, or that a stopped run did not begin, are in `failures`, so an unreachable store never looks like an empty one.

From a [continuous archive](#021-continuous_archives), pgBackRest deletes base backups and log that no moment within `keep` needs. The newest whole base backup before that window stays, so the store holds up to `baseBackups.full` more than `keep`.
- `backup prune` runs it from your computer, which needs Docker for that. With `deletion.on`, the timer runs it on that machine
- It takes turns with base backups and restores of the same server, waits up to ten minutes for them, and leaves the server for its next run then
- `subjects` in JSON has each server with the `folder` `continuous`, and its base backups as copies
- Archives of a server the definition no longer has, or in a store the environment left, get no new log
- Such archives go as a whole, so that no copy is `remaining`, once their last moment is past `keep`
- Below `continuous/`, the deletion login also reads, writes and deletes
- Plans refuse a deletion login that pgBackRest cannot use, as [for the writer](#021-continuous_archives)
- At Azure that is every login with a credential, so omit `deletion` there

Databases that exchange messages know how far back their archives reach, as [senders keep what a receiver acknowledged](jobs-and-streams.md#08-retention_and_removal) for as long as either can be restored. The engine records it in them after each `apply`, `backup create` and `backup prune`, and with each review of the controller. It counts scheduled copies, copies on request, continuous archives and those in a store the environment left. So an old copy on request holds messages back until `backup remove` takes it. While an archive cannot be read, the former time stays.

Set `lock` to a duration to keep each archive from deletion for that time, counted from its upload. Nobody can shorten it afterward, also not the account that owns the bucket. R2 cannot hold single objects, so a definition with `lock` and an R2 store is refused. Everywhere else, `plan` and `backup create` read whether the bucket can:

| [INDEX] | [STORE]    | [BUCKET_SETTING]           | [FURTHER_RIGHTS_OF_THE_WRITER]                                                          |
| :-----: | :--------- | :------------------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | S3 API, B2 | Object Lock                | `s3:PutObjectRetention`, `s3:GetObjectRetention`, `s3:GetBucketObjectLockConfiguration` |
|  [02]   | Google     | Object retention           | `setRetention`, `update` and `get` of `storage.objects`, and `storage.buckets.get`      |
|  [03]   | Azure      | Version-level immutability | `Storage Blob Data Owner`, as no smaller built-in role may set a policy                 |

Object retention of an existing bucket at Google is enabled in its console alone. Holds of the store can outlast `keep`. [App bucket expiry and locking](object-storage.md#01-options) operate independently.

### [03.2]-[REMOVAL]

`backup remove` needs a specific identifier and refuses `latest`. It previews deletion even for an unreadable archive. Add `--apply` to delete it. Recorded protection, pending restores, machine recovery, former data deadlines and active holds can block removal. Missing metadata can hide a hold. A versioned bucket can hide a copy and retain its bytes when the version ID is unknown.

After a lost reply, apply the saved removal plan again. It reports a copy that is already gone and refuses to delete another one that took its place.

```sh
zirbana backup remove production main-app-shop-db/shop_db "$ARCHIVE"
zirbana backup remove production volume:uploads "$ARCHIVE"
```

### [03.3]-[FORMER_STORES]

When you drop `backup` or name another bucket, the archives stay where they are. `plan` names that store and the prefix, and `apply` keeps the store with its last policy in the deployment state.

- `backup list` shows each store the environment left under a heading of its own. In JSON, `stores` has one record for each, with `isFormer` for these
- Stores that cannot be read are named there and hold up no other
- `backup prune --apply` deletes there what is past the `keep` it had, and so does the timer on `deletion.on`, with the login that policy names
- Without a declared `backup`, that timer stays on the machine of the policy left last, as long as the environment has that machine
- `backup test`, `backup restore`, `backup remove` and `volume publish` with an archive look in the declared store first
- After the declared store, they look in the others, from the one left last
- State the ID of an archive to choose a copy, as `latest` takes the first store that holds the source
- When you restore from a former store, the contents that the restore replaces are archived there as well
- Commands read credentials under the prefixes of that policy, so keep them until you are done
- Naming the bucket again makes it the declared store, with the policy you state

Deployment state forgets a store with its last archive, or once its bucket is gone. `backup prune --apply` and `backup remove` look for that. Expiry leaves the newest scheduled copy of each source and those made on request, so remove them by identifier.

Without `deletion` in the policy it had, nobody can delete there. Declare that store again with `deletion`, apply, and leave it then. [Continuous archives](#021-continuous_archives) go as a whole once their last moment is past the `keep` they had.

## [04]-[TEST]

`backup test` restores an archive into temporary storage, then removes the temporary copy, also when it is interrupted. It reports the capture time of the archive, what it checked, and in `took` how long download and restore lasted without the wait for a claim. Rehearsals read the selected version and compare its digest. Results apply to that capture alone. A replacement under the same ID needs its own rehearsal.

Publishing a rehearsal result requires a read claim on backups in the configured deployment state store. Local database rehearsals can use an empty store. While the claim is active, `backup prune --apply` stops without deleting anything.

Database and key-value rehearsals start an isolated Docker server. Their image comes by its digest from that Docker, from the [registry of the environment](builds.md#041-retention) or from its publisher.

```sh
zirbana backup test production main-app-shop-db/shop_db "$ARCHIVE" --machine machine:web
zirbana backup test production kv-app-shop-cart/0
zirbana backup test production volume:uploads "$ARCHIVE" --machine machine:web
zirbana backup test production bucket:media
zirbana backup test production --live app:shop/database:db
```

With `--at`, `backup test production main/shop_db` replays the [continuous archive](#021-continuous_archives) to that time in a server apart, on the disk of the original, and runs the consistency checks of PostgreSQL there. It changes nothing on the running server, and proves that a [restore to that time](#051-databases) would arrive.

Omit the archive ID for `latest`. Databases and volumes use local Docker unless you give `--machine`. Volume rehearsals extract the archive into a temporary volume, read it back and compare paths, permissions and contents with the capture. Owners and attributes are not compared, and `checked.uncovered` counts pipes and devices, which are not either. Buckets need room for a temporary bucket on their own server, where each object is read back and compared with the archive. A second rehearsal of the same bucket is refused while one runs. One that was killed leaves its temporary bucket, and the next rehearsal of that data clears it. Use `--live` alone with an app database or key-value address to capture and rehearse on its host without object storage.

PostgreSQL compares the rows and contents of tables outside extensions, large objects and locale with what the capture found at the source, as every restore does before its copy serves. [Reading all rows](../../crates/databases/postgres/README.md#02-recovery) for this takes 6 to 34 minutes of one processor for 500 GB, once at the capture and once in the copy. Noncycling sequences outside extensions must reach their captured positions in the direction of increment. `pg_amcheck` examines supported tables and indexes. Inspect `checked.restored.changed` in JSON for differences in extensions, extension tables, materialized view population and subscriptions. Restore omits subscriptions.

Key-value rehearsals report how many keys loaded. Keys can expire between capture and rehearsal. Rehearsals do not run application code.

With a controller, set `rehearsals.every` in `backup` to rehearse the latest available copies. With a [continuous archive](#021-continuous_archives), it also replays each server to its newest instant with all its databases, and checks every table and index there. That runs on the disk of the server, needs room for a base backup, and waits for base backups and restores of the same server. Databases and volumes use scratch storage on `rehearsals.on` or the first machine that [evaluates alerts](observability.md#043-continuous_evaluation). Rehearsal success and scheduled archive freshness have [separate alerts](observability.md#043-continuous_evaluation).

## [05]-[RECOVERY]

`backup restore` previews replacement. Add `--apply` to plan and run in one command. To run the plan you reviewed, save it with `--out` and pass that file to `apply --plan`. Saving a plan keeps the selected archive IDs, versions and digests but reserves no copies. Use `--json` with `--out` to read the preview on standard output even when the engine seals the saved file.

For self-hosted restores, `--keep-until` sets how long former data stays. Give a future RFC 3339 timestamp or Unix seconds. Without it, recovery adds `keep` of `schedule`, else of `continuous`, to planning time. Allow time for recovery and inspection. An unused plan expires at that deadline. A restore that has begun can always be finished or [given up](#055-giving_up), also after it. Retrying does not extend retention for data already saved.

```sh
zirbana backup restore production main-app-shop-db/shop_db "$ARCHIVE" --out restore.json
zirbana apply --plan restore.json
```

Without a selection, a new `backup restore production` plan uses pending [machine recovery](#054-machine_loss) selections first. When none remain, it selects the latest copies of all covered self-hosted PostgreSQL and key-value databases. A missing archive can block the whole plan.

Plans have a `kind` and a `value`. One plan of `data` holds databases, key-value stores, buckets and volumes alike, or [a whole server](#051-databases) alone. Each of its `entries` names the `data`, the machine or cluster it is `on`, the `archive`, the `owners` that stop, and the `change`. Data from a continuous archive has no `archive`, and its `change` names the recovery. A `hosted` plan orders [a replacement](#052-hosted_databases) at the supplier. An environment has one unfinished restore of data at a time.

To select an archive, name [its data](#011-names_of_data) and then its ID. Adopt an `existing` database before replacing it. Plans name affected resources and compare PostgreSQL inventories or loaded key counts at review time.

Self-hosted restores and machine replacements reserve each source and selected copy in storage. Reservations block `backup prune` and `backup remove` for that source. Keep store lifecycle rules from deleting the [entries of reservations](../../crates/storage/backup/README.md#03-retention) or reserved copies.

Restores record themselves in deployment state first and reserve under their own ID, so their reservations end with them. Machine replacements reserve before they record, and an interruption there can leave [abandoned reservations](#031-expiry).

Pending deletion blocks reservation of that copy. Let deletion finish, then select a surviving copy.

Stop independent writers and relays before recovery. For self-hosted data, recovery stops dependent apps, containers and daemons it finds through declared or recorded dependencies, including workloads that mount a service's named volume directly. It also stops backups and the outbox relay on affected machines, and each relay elsewhere that delivers to a restored database.

Recovery refuses to start if a declared container that writes is already paused. Stop the container or resume it before retrying the restore.

Databases, key-value stores and volumes on a disk or in a cluster load while programs go on, and other commands run beside that. From the stop of the writers until they run again, the restore holds the environment, and `apply`, `rotate` and `backup create` wait or are refused. Programs of a replaced machine that wait for their release hold nothing, so an `apply` can start them too. A machine that is lost meanwhile is left out, with the data on it. When it returns, its server or disk [says how far the restore came](#055-giving_up). Until then `backup create` refuses that data.

### [05.1]-[DATABASES]

If deployment state was lost but data survived, [locate the original machine and volumes](machines.md#073-lost_state). Keep existing service containers and poolers in place. Run `zirbana apply production` with the same service names, engines and mounts.

`apply` reads administrator credentials from an access file on each service volume. A different service or engine in that file blocks reuse. If the file is absent, `apply` looks for a matching project container that mounts that volume.

- PostgreSQL uses the files of its container that name the administrator and the password
- Valkey and Redis use their administrator login file and can start with new credentials if it is missing
- SeaweedFS and RustFS need the encryption key in the container environment and a readable root file

Administrator rotation can prevent subsequent PostgreSQL password logins as `postgres`.

`apply` generates missing app passwords and bucket keys. Refresh connections outside the deployment before reopening traffic.

Review schema compatibility with deployed code. Recovery brings back archived schema and jobs. A later `apply` reconciles declared schema. It also runs the [release tasks](processes.md#04-tasks) of apps with a restored database again, as a migration can be younger than its data. A failover repeats none, as standbys hold the same databases.

PostgreSQL needs at least the major version recorded in each archive and a `pg_restore` that reads directory dumps with Zstandard compression and planner statistics. Rehearsal uses the captured image. Where the target lacks an extension, the copy comes without it, and the preview names it with the tables whose rows stay behind. If a column, function or another object needs it, the restore is refused with their names. Leave the size of the archive, the database size at capture and `max_wal_size` free for each staged copy. The restore reads what it needs from the beginning of the archive, and refuses before it writes anything to the disk of the server.

PostgreSQL restricts new connections and ends existing sessions. Prepared transactions, replication slots or subscriptions on a serving database can block exchange.

PostgreSQL recovery reads relay progress from declared and previously recorded databases. Relays send a restored receiver again what it lost. An unread peer, messages that nobody has any more, receipts that are gone or a queue that lives elsewhere now can stop exchange. Every conflict is reported at once. One of them is yours to accept: jobs of a queue in another database that were sent after the archive was taken. `--unsent <queue>` keeps them without the rows they were sent with. Even matching positions cannot recover application writes after capture or undo [outside effects](jobs-and-streams.md#08-retention_and_removal).

Refusals before the exchange start the paused writers again, and then remove what was loaded. A canceled command leaves the restore as it is, so repeating the same request or saved plan goes on from there. PostgreSQL exchanges names in one transaction per database. A key-value restore restarts its server and replaces all prefixes. Clients reconnect.

Previews say what a key-value server does with the restored keys: it takes writes, refuses them, or drops keys until the others fit its limit. They also name each other backend that borrows the data to write. Nothing here stops the programs of that backend, so stop them there first.

Programs that write to restored data stay away during the exchange, on every machine they run on:
- Copies of apps [go down](processes.md#031-copies) wherever a release or autoscaling put them, also one that is just being started
- Restores wait until the state names no copy, and say for which they wait
- Copies on a lost machine count as ended once the machine is proven off
- Docker starts such copies again at the next boot, before the engine reaches the machine
- While any machine is out of service, the restore therefore replaces the logins of the database or key-value store
- Restores do not wait for the copies of such a machine and end without a failure. Those copies start with the present login once the machine is back
- Former logins end at once, and the machine finds nothing it can sign in with, however long it was away
- Copies start with the new login, and the restore deploys containers and daemons that hold the former one again
- Declared containers, daemons, tasks and scheduled work are stopped, and the same containers and daemons start again afterwards
- When a container of an app still runs although the state names it no longer, the restore is refused with its machine and ID

Once the data stands, or the restore was undone, new copies start with the present address and login of their database. The command waits for them. Those that do not run again are in `unstarted` of the result, and the restore has ended all the same. A controller keeps trying.

Processes in a [cluster](clusters.md) stop and start in the same way, and nothing is replaced before their last pod is gone.

No transaction spans databases. Failure during exchange can leave some copies serving and writers stopped. Resume an unfinished restore with the same request or saved plan, or give it up.

Each entry of `outcomes` in the result has in `verified` the [reported differences](#04-test) of its PostgreSQL database. Recovery reports where former data remains on each server. PostgreSQL leaves former databases closed to connections. Recover any intervening writes you need before removal.

`backup forget production "$RESTORE"` previews removal of that former data together, with the place of each database or store in `retained`. Add `--apply` after its retention ends. Use the restore ID, distinct from each input archive ID.

With a [continuous archive](#021-continuous_archives), one database returns to an instant, such as the minute before a table was dropped:

```sh
zirbana backup restore production main/shop_db --at 2026-12-29T20:39:00Z
```

- When the log is not archived up to that instant yet, such as a minute ago, the running server closes its log file first
- Plans then wait up to a minute for the archive
- Any other instant outside the intervals of `backup list` is refused, and the refusal names them
- Where more than one timeline leads to an instant, choose one with `--timeline`
- Another server replays the log on the disk of the running one. Nobody can connect to it, and it archives nothing
- From there the engine loads the database as a copy, and leaves the contents of the other databases out
- Previews name the base backup, how much log follows at most, and the space for that base backup and the copy
- File systems that share blocks between files, such as XFS and Btrfs, need less space
- Recoveries that would take the last tenth of the free space end and remove what they wrote
- Once the copy stands, everything goes as from an archive: writers stop for the exchange, and relays are compared
- What was written since stays in the former database
- Each entry of `outcomes` says in `reached` where its replay ended
- Meanwhile no base backup of that server is taken, and none expires
- When the base backup of a plan expired before `apply`, another one that leads to the same instant on the same timeline takes its place
- For an instant older than `keep` there is mostly none, and the restore is refused before any program stops

Without `--database`, the whole server returns with all its databases, roles and queues:

```sh
zirbana backup restore production main --at 2026-12-29T20:39:00Z
```

| [INDEX] | [STAGE]      | [WHAT_HAPPENS]                                                                         | [WITHDRAW]                  |
| :-----: | :----------- | :------------------------------------------------------------------------------------- | :-------------------------- |
|  [01]   | `loading`    | Successor replays the log on the volume of the server, which goes on serving           | Removes the successor       |
|  [02]   | `pausing`    | Programs of the server stop, and its queues are compared with those of other databases | Starts them again           |
|  [03]   | `sealing`    | Successor gets the present logins, and the server ends with all its log in the archive | Starts the server again     |
|  [04]   | `resuming`   | Successor takes over address, settings and certificate, and programs start on its data | Ends with the returned data |
|  [05]   | `activating` | Programs that hold a replaced login start again with the new one                       | Leaves out who fails        |
|  [06]   | `ending`     | Archive gets a full base backup of the new timeline, while programs and `apply` go on  | Leaves it to the timer      |

- What was written since is gone for every database of the server. Return one of them to keep the others
- From `pausing` to `resuming`, its machine takes no base backup, as that would sign in at a server that is about to end
- Restores of single databases let a base backup go on, since it copies the running server as a whole and the log follows
- `--unsent <queue>` keeps jobs that were sent after that instant, as for one database
- Former data stays on the volume until `backup forget`, in the directory that `retained` names
- To go back, restore again, to the instant before this restore
- From `resuming` on it goes on by itself. The controller finishes it, or until `ending` the next command that would wait for it
- If somebody starts the former server in `resuming`, it ends once more with its log in the archive. Writes to it there are no part of the return
- If its machine is lost in `resuming`, a [replacement](#054-machine_loss) goes back to the same instant
- When that machine comes back instead, it finishes the exchange first
- `apply` goes on beside the replay in `loading` and the base backup in `ending`
- If an `apply` gives the server other databases during the replay, the restore is undone and has to be planned again

Servers with [standbys](postgresql.md#044-standbys) keep running, and the same command returns the databases that apps declare on them, all in one restore as [above](#051-databases):
- Beside the server that writes, the log is replayed once with the contents of all its databases, and the copy of each is loaded from there
- All programs of the server stop for one exchange, after which every database holds that instant. Standbys follow it like any other write
- Former contents stay as databases beside them until `backup forget`
- Roles, settings and databases that no app declares stay as they are

### [05.2]-[HOSTED_DATABASES]

`backup restore production main` lists supplier backups for a managed PostgreSQL instance. Select a ready backup ID or a time with `--at`. Plans refuse a time the supplier keeps no log for.

```sh
zirbana backup restore production main "$BACKUP" --out restore.json
zirbana backup restore production main --at 2026-12-24T14:05:00Z --apply
```

Planning requires a public endpoint on the source. Allow [operator access](postgresql.md#061-admission) to the replacement too. Stop writers before cutover.

Recovery orders a replacement in the same location. The plan says how the supplier makes it and what it bills, which at RDS includes the time of a restore to `--at`. Before moving any apps, recovery opens an administrator SQL session on that server.

| [INDEX] | [STAGE]     | [APPS_USE]          | [GOES_ON_WITH]                 | [WITHDRAW]                   |
| :-----: | :---------- | :------------------ | :----------------------------- | :--------------------------- |
|  [01]   | `ordering`  | Original            | Same request                   | Deletes what the order made  |
|  [02]   | `preparing` | Original            | Same request                   | Deletes the replacement      |
|  [03]   | `moving`    | One after the other | `apply` or the controller      | Refused, as apps write there |
|  [04]   | `removing`  | Original            | `--withdraw` or the controller | Already under way            |

After the restore, recovery sets size and admitted sources. The replacement keeps the parameters of its source. RDS gets its parameter group with the order. Azure restores with defaults, so recovery sets the changed parameters again and restarts the server when they need it.

Replacements get an administrator of their own. RDS manages the credentials, and recovery reads the login from Secrets Manager. DigitalOcean and Neon draw another password. Cloud SQL and Azure take the one in state, which can be newer than the backup, so their plans need it there.

Suppliers bring back every login of that time, with its password. Recovery ends those that a rotation, a removal or the end of a grant has closed since, before an app learns the new address. Logins that you made by hand stay.

Its queues and streams go back to that moment too, while their partners keep what they have. Before the apps move, recovery compares them as in [any restore](#051-databases). It refuses jobs that would run twice or be lost, with the name of their queue. Repeat the request with `--unsent <queue>` to accept that jobs elsewhere go on without the rows they were sent with.

If the session fails, state still points to the original server. Restore operator access and repeat the same request to reuse the replacement. Once connected, recovery records the new server and applies the environment. That releases each app that signs in there, also where nothing in it changed. An interrupted rollout can leave apps using different servers. Later writes to either server stay there. The restore stays open until every program that uses the server has moved to the new one. Programs that wait for something else, such as an import, hold it open, and those that never used the server do not. Before it finishes, the engine ends the logins of these programs at the former server too, and its administrator still reads the data there.

Plans name [other backends](security.md#051-other_backends) that borrow a database there. The restore does not wait for them. Each goes on at the former server, where what it writes stays, until it applies and uses the new one. Then its login ends on both servers.

Backups can hold databases that were deleted since. The answer names them, and no app uses them until you declare them.

- After a lost reply during ordering, retry with the same source and point
- `backup restore production main --withdraw` gives the restore up and deletes its replacement
- After a failed order, the refusal names the server it left. Remove that one with `destroy --delete` before ordering another
- Leave `adopt` unchanged even when it names the former server
- Both servers incur charges. Use `state inspect` to find `former` and delete it at the supplier once its data is no longer needed
- At Neon, the replacement is a branch that shares the data of the former server, so the former one has to stay
- For an instance under `existing`, restore it at its supplier and declare the new ID

### [05.3]-[VOLUMES_AND_BUCKETS]

`backup restore production volume:uploads "$ARCHIVE"` previews replacement. For volumes and buckets, the plan names the bytes of the archive and the room beside the present contents, and refuses an archive that its whole filesystem could not hold. For a volume it also refuses one that would not fit once the present files are gone.

On a disk, recovery unpacks the archive beside the present files while programs go on, so the disk needs room for both. A restore is refused before it stops anything if a program that it does not stop has these files mounted. Then it stops the containers using that volume, archives its present files and puts the unpacked ones in their place. Once the containers run again, it deletes the former files, as their archive has them. An interruption leaves both whole.

In Docker storage and on a shared filesystem, it stops the containers first, archives the present files and measures the room again, for all these volumes of the restore together. Where they do not fit, it ends there: nothing was cleared, and the programs start again. Otherwise it clears the volume and extracts the files into the recorded mount.

For `bucket:media`, review additions, replacements and removals with the [destination server's conditions](object-storage.md#022-restore_conditions). Adopt an `existing` bucket before replacing its contents. Recovery writes missing and changed objects before removing keys absent from the archive.

Saved plans keep the reviewed operations and conditions. Before queuing a restore, `backup restore --apply` and `apply --plan` report each bucket's conditions on standard error by default. Use `--progress json` for [`bucketRestore` events](../../cli/README.md#03-results) with `address` and `conditions`. Execution proceeds without a prompt. Read the completed report on standard output for the outcome.

Recovery archives former contents before changing the volume or bucket and reserves that copy against pruning during replacement. An interruption can leave stopped containers, and partial contents in a bucket or in a volume that was cleared. Repeat the same restore to finish, or [give it up](#055-giving_up) to choose another archive.

If a restore cannot save the former contents and starts the writers again, recovery refuses the old saved plan. Review a fresh `backup restore` plan. Its new archive ID lets recovery save any writes made since the earlier upload.

During bucket replacement, a retry skips completed changes. Each remaining operation must match the reviewed store type, key, revision and conditions. If another write invalidates the plan, preview the same restore again. The revised plan then takes the place of the earlier one in the record of the restore. When a former copy already exists, applying it saves the changed bucket in a separate archive. Copies that recovery has yet to save keep the deadline of the plan. State a later `--keep-until` with the preview to extend it.

Each entry of the result lists the copies of its former contents in `formerArchives`, oldest first. Use an `id` from there to go back. After the `keepUntil` of a copy, pruning or `backup remove` can delete it.

### [05.4]-[MACHINE_LOSS]

For a [lost machine](machines.md#071-replacement) the environment can order again, keep traffic off the replacement until recovery finishes. Run the first command alone when all data survives on attached disks. For a server you operate over SSH, follow [manual recovery](machines.md#072-manual_recovery).

```sh
zirbana machine replace production machine:worker --apply
zirbana backup restore production --json --out recovery.json
zirbana apply --plan recovery.json
```

Keep the lost services' engines, volumes and resource ownership unchanged. Before ordering a replacement, `machine replace` reserves the latest archive for each lost database, key-value store, bucket and declared volume under [backup coverage](#01-coverage).

Databases of a server with a [continuous archive](#021-continuous_archives) go back to the newest instant of that archive, unless a later copy exists:

```text
main/shop_db goes back to 2026-12-29T20:41:07Z, on timeline 1 of the continuous archive of its server
```

- Previews name this time for each database. What was written after it is lost with the machine
- After the [return of a whole server](#051-databases), its databases go back to the instant asked for, until the archive holds what it wrote since
- Archives of one database count from the end of such a return on
- Selections keep the base backup, the timeline and the end of the log
- New servers archive a cluster of their own beside them, which changes nothing about the selection
- `backup restore production` replays the log once beside the new server and loads all its databases from there
- Restore within `continuous.keep`. After that, expiry can remove the base backup of the selection

Repeat an interrupted `machine replace` with the same archive store, or leave it to the controller. A retry can choose newer copies until state records the selections. A second loss preserves outstanding selections and adds any newly lost sources. Replacement reads archive metadata. Restore reads the bytes and refuses a copy whose version, digest or capture metadata differs from the selection.

Machine replacement can succeed while workloads wait for their data. `machine status` lists that data. Captures skip pending sources and the outbox relay omits their databases.

While machine recovery selections remain, a new `backup restore production` targets those selections alone. To restore one source, name [its data](#011-names_of_data). Omitting the archive ID, giving `latest` or naming the reserved UUID uses the reserved version. Choose another archive or version explicitly before starting the restore to override that selection. An unfinished restore requires the same selection.

Review `scope` in the CLI's JSON preview before applying the saved file. A new plan without a selection uses `machineRecovery` for pending selections and `databases` otherwise. A restore of one source has it under `selected`, and one of all databases of a server with standbys has the server under `server`. Each lost source under `entries` names the replacement of its machine in `reservation`. After a separate restore or another machine replacement, review a new plan for the remaining selections.

Before pausing writers, a new combined restore compares the reviewed selections, destinations and bucket changes with current observations. These reads do not lock the buckets. Recovery exchanges databases first. A later bucket conflict can leave databases restored while volumes or buckets still need work. Resume the combined restore before starting a different one.

Each workload waits for all its data, even after a successful restore of one source. Recovery releases reservations for restored data and skips release and seed tasks.

Recovery starts each affected app on the release that ran before. Keep the image of that release in its repository or on a machine that ran it. [A lost image](releases.md#02-apply) is built again only from the files of the release, and with other files in the checkout that app stays refused while the others start. An app that never ran waits for the next `apply`.

If deployment fails, resume the unfinished restore. After a lost reply, apply the same saved plan. Once all selections clear, a new unqualified restore again targets every covered database.

### [05.5]-[GIVING_UP]

`backup restore production --withdraw` previews giving up the open restore and says in `remains` what becomes of each source. Name the instance for a restore [at a supplier](#052-hosted_databases). Add `--apply` to do it. It works without the archives and after `backup` names another store or none. If the store does not answer, the next `backup prune` releases what it holds for the restore.

| [INDEX] | [OUTCOME]   | [SOURCE_WHEN_YOU_GIVE_UP]              | [AFTERWARDS]                                                                    |
| :-----: | :---------- | :------------------------------------- | :------------------------------------------------------------------------------ |
|  [01]   | `undone`    | Nothing written to it                  | Serves as before, and its loaded copy is gone                                   |
|  [02]   | `restored`  | Exchanged                              | Serves the archive, with its former data beside it or in an archive             |
|  [03]   | `undecided` | In exchange beside its present data    | Server or disk decides: former data serves again, or the exchange is finished   |
|  [04]   | `lost`      | Bucket or cleared volume, half written | Programs stay stopped until a `backup restore`, as for data of a lost machine   |
|  [05]   | `unreached` | On a machine that was lost             | Machine settles it on return, or a [replacement](#054-machine_loss) restores it |

- Programs that need nothing `lost` run again
- Files on a disk that a new machine took over stay `unreached`. The next `apply` makes them whole, and restoring them again gives their archive
- Relays stay stopped where restored and untouched databases disagree about messages, and `unrelayed` names those databases
- Repeat `--withdraw` where a restore cannot end because a program does not start again. It ends without that program, and `apply` starts it
- Commands that still follow the restore end with the reason, and do not begin it again
- Losing, replacing or retiring a machine gives up a restore with data on it
- Once the data was exchanged, the restore ends as it is and only leaves out the programs of that machine
- Machines that return go back into service once each `unreached` database and key-value store on them serves again
- Records of the restore then say `restored` or `undone`
- Restores that are given up or only have programs to start go on by themselves, as the controller finishes them
- Without a controller, the next command that would have to wait for such a restore finishes it

## [06]-[MOVES]

Placement refuses changes that strand data on another machine, instance or supplier. For an offline move, stop writers and take a verified copy before removing the declaration. Apply its removal and release retained data with `destroy --delete`. Declare the new location, apply and recover before reopening writes.

After an [applied rename](definition.md#021-aliases), use the bucket or volume's current address. State keeps its original archive address for new captures, pruning and machine recovery. Review a fresh plan after a rename.

While a resource owns its original archive address, a new resource that reuses the name stays outside coverage. After [state loss](machines.md#073-lost_state), the records in `.volumes` on the disk preserve that exclusion even if you recover the new volume first. Use the renamed volume to rehearse, restore or remove those archives.

Keep the original instance and native database name to locate database archives. A different database identity needs an explicit transfer through the [PostgreSQL](../../crates/databases/postgres/README.md#02-recovery) or [Valkey](../../crates/databases/valkey/README.md#04-copies) library.

## [07]-[COPIES]

Checkouts start with the declared schema and what its seeds write. `copy` starts one with the data of another checkout of the same backend instead:

```sh
zirbana copy ../main
zirbana up
```

`zirbana copy production` takes the newest [sanitized archive](#073-sanitized_archives) of each resource instead, or a [branch](#077-branches) for databases at Neon.

End `up` and `exec` in the checkout that receives the data first. The other one can stay in use. Its data is read as its last `up` or `apply` left it, so edits it has not applied change nothing. When none of its servers run, `copy` starts them until it is done.

- Databases, key-value stores and buckets match by address or [former address](definition.md#021-aliases), whichever server they are on
- `--resource` selects some of them. Plain volumes need it, as writers wait until a volume is read to its end
- Resources that the other checkout lacks start empty. The next `up` brings the copied schema to the one this checkout declares
- Data that this checkout already holds is given up with `--replace` alone
- `--expire 7d` removes all data of this checkout after that time, unless a session uses it. Checkouts with data of their own refuse it
- Later copies of some resources keep the expiry and the choice on scheduled work, unless they state another. One of all starts over

Repeat a `copy` that was interrupted to load everything again. Without that, the next `up` or `exec` finishes one that had loaded everything and gives up any other. Databases then keep what they held before, and key-value stores, buckets and volumes it had begun to write are empty.

### [07.1]-[CUTOFF]

Everything that writes in the other checkout waits until each snapshot exists: app containers, declared containers and daemons, scheduled work, and messages on their way from one database to another. A volume, and a bucket that keeps no versions, are read in full for that. Then it goes on, also when the copy fails or its process is killed. Containers go on by themselves after an hour at most. When one ran before its data was read, for example since a restart of Docker, the copy fails. Clients see a slow answer. The report states how long the wait was, and the first and last moment the data is from. A request on its way at that time can be in one database and missing in the next.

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
const web = machine('web', ssh('203.0.113.7'));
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
- PostgreSQL at a supplier is sanitized on a temporary copy of its server there, so no original row leaves the supplier
- Extensions of a supplier that our image lacks, such as `pg_cron` or `supabase_vault`, are left out
- `backup list`, `backup test` and `copy` name these extensions with the tables whose rows left with them
- When an object of the database needs such an extension, the archive is refused
- Buckets at a supplier and resources bound to an endpoint are outside the coverage, and the report lists them

```sh
zirbana backup create production
zirbana backup create production --sanitized
zirbana backup list production --sanitized
zirbana copy production
```

Databases and key-value stores come from their newest archive and keep its cutoff, so make one before the first sanitized one. One resource is prepared at a time. The machine that serves it needs room for a second copy of the database.

`backup create --sanitized` orders one copy of each server at a supplier for all its databases, changes the rows there, stores the archives and deletes the copy. It needs no machine of the environment, and no archive before it:
- PostgreSQL's programs run in Docker on the computer that runs the command. The supplier admits its public address to the copy while they work
- Neon keeps one list of addresses for a project, so there the source admits that address too
- At AWS, the security groups of the server have to let that address in
- Before the order, the command states how the supplier makes the copy and what a server of its size costs. Copies have one node and no backups
- Reports name the server, its copy and the first and last moment the data can be from
- Azure can bring the copy back for five days after its removal
- When one database fails, the others still get their archives
- Servers without a public endpoint are refused, as this computer could not sign in to their copy
- Before the order, the state names the copy at `operation/instance:<name>`
- After an interruption or a refused deletion, the next `backup create --sanitized`, `backup prune --apply` or `destroy` deletes the copy
- Controllers delete such a copy too, and other changes of the environment go on meanwhile

With `sanitized` in the policy, `apply` installs the timer `backup-sanitized` on each source machine, beside the one for original archives.

Archives of PostgreSQL at a supplier come from the [controller](releases.md#041-controllers) that leads, as it holds the logins of suppliers. It works as `backup create --sanitized` does, with Docker on its machine:
- One temporary copy per server gives the archives of all its databases once the newest scheduled one of any of them is older than `every`
- Archives made on request do not count for that
- Copies may take as long as `within`
- Where the policy states [`branches`](#077-branches), the controller also loads the archives into a new branch, those of machines included
- New branches are due once each database of a server has a new archive, or once one that is not in a branch is older than `every`
- Failures stand in `controller status` under the duty `sanitized-archives`
- State keeps the time of a failed attempt, so the next copy is ordered one `every` later, also by another leader
- After a repair, `backup create --sanitized` makes archives at once, and the duty reports the failure until its next attempt succeeds

Plans refuse `sanitized` for such a server, or beside `branches`, while the environment has no controller, so install one on a machine that exists before you state it. They also name each login a controller does not get: that of the supplier, of the archive store or of `branches`. With `secrets` from the environment, this covers controllers installed without `--credentials`. No plan reads the file of the others, so a login missing there fails the duty.

### [07.4]-[ORDER_OF_SANITIZING]

Databases load into a server without network, and those of a supplier stand on their copy there. Whatever a step leaves behind is removed by a later one:
1. SQL of the team runs. Triggers fire, and one that queues the former row writes original values again
2. `omit` empties its tables, with the rows such a trigger wrote, and restarts their sequences
3. Jobs and messages go, `pg_cron` jobs stop, `pgmq` queues with their archives empty, and subscriptions and foreign logins are dropped
4. Materialized views refresh, and planner statistics are deleted and made again, as they hold the most common values of each column
5. PostgreSQL dumps the result into a new archive, without the settings of the database and its roles, as one can hold the salt of a hash

Names of roles, comments, defaults, function bodies and the texts of `pg_cron` jobs stay, as they are definitions. Large objects stay too, and the report counts them. Remove either in the SQL when it names a person.

Reports name a failed file with its line and SQLSTATE. Errors that are not about definitions withhold their message, because it can quote a row and a scheduled run writes it to the journal of its machine. Run the file against a checkout to read the whole message.

### [07.5]-[ACCESS_TO_SANITIZED_ARCHIVES]

Sanitized archives have a prefix of their own, `<backend>/<environment>/sanitized/`. Give developers and the jobs of previews a login for the store that lists and reads this prefix alone. The engine takes it from their own environment variables or ambient login, never from a secret source of the definition, whose login can open the original archives too.

- `backup create --sanitized` reads the original archive through the computer it runs on, and the timer keeps it on the machine
- From a supplier, sanitized rows alone reach the computer
- Pruning expires what the timer and the controller made by the `keep` of `sanitized`, under the rules of [expiry](#031-expiry)
- Archives made on request stay until you remove them
- They have no object lock, even where `lock` protects the others, so an archive whose SQL had a mistake can be deleted:

```sh
zirbana backup remove production app:shop/database:db "$ARCHIVE" --sanitized
```

### [07.6]-[PREVIEWS_WITH_DATA]

State `data` in the preview policy of [delivery](releases.md#061-previews) to start each new preview from the newest sanitized archives of an environment:

```ts
preview: { environment: staging, lifetime: '7d', data: production },
```

Previews load them once, before their schema is compared and their release tasks run. The plan names each archive with the time of its data. While nobody can read the archives, a new preview releases nothing, and the next delivery looks for them again. Later pushes keep the data, and a resource they add starts with its schema and seeds. When a load is interrupted, the next delivery discards what it began and loads the archives that are newest then.

Schema changes of a pull request are compared once the tables are loaded, so the plan cannot list them. One that needs `allow` ends the deployment there.

Scheduled processes and queues stay off, so no preview repeats what production does by the clock. State `schedules: true` to run them. A changed policy takes effect with the next push.

Jobs of the generated workflow read the archives with the store variables of their [GitHub environments](releases.md#06-delivery). Save the login that reads the sanitized prefix in `<template>-plan` and `<template>`, under the names that the store of `data` uses.

### [07.7]-[BRANCHES]

At Neon, a copy shares the storage of its source, so a preview starts within seconds at any size and loads no rows. State `branches` in the backups of the environment the data comes from, and serve PostgreSQL of the preview template at Neon in the same region:

```ts
const server = neon.postgres({ region: 'aws-eu-central-1', size: { min: 0.25, max: 2 } });
const production = environment('production', web, backups(aws.s3('archives'), { branches: server }));
const staging = environment('staging', trial, { hosted: server });
```

`backup create production --sanitized` stores the archives as before and then loads the newest ones of each PostgreSQL server into a new branch. All databases of that server share one branch. Each new preview gets a branch of its own from it:
- On its first run, it orders an empty server in its own Neon project, as a key for Neon reaches a whole project and must not reach production
- That server runs the major version that wrote the archives, so the region has to offer it
- PostgreSQL's programs load them in Docker on the computer that runs the command
- Plans of a preview name each archive, the time of its data and the branch. The price is that of any server at Neon
- State no `major` for the server of the template, or that of the archives
- With `sanitized`, the controller renews the branches [on that schedule](#073-sanitized_archives), also where machines serve every database
- Previews take the branch that holds most of their databases. The plan names those that start empty
- Servers without a database that states `copies` start empty in a project of their own
- Neon ends the server of a preview with its `lifetime`, and after 30 days at the latest. Closing the request removes it at once
- Nobody can sign in to a database of a branch until its preview draws passwords of its own
- `credential`, `organization` and `admits` of `branches` hold for the servers of previews too, as they stand in that project
- List the addresses of the preview machines and of whoever makes the archives in that `admits`, or leave it out

`zirbana copy production` gives a checkout a branch in the same way, whatever the size of the data. Its apps then reach PostgreSQL at Neon over TLS, and the checkout runs no server for these databases:
- Each branch has an entry in the store, beside the sanitized archives and with the same expiry
- Logins that read this prefix find the branch there, and `backup list --sanitized` shows it as `instance:<name>.branch`
- Branches are ordered with the person's own key for that Neon project, from their environment variables. That project holds sanitized data alone
- Reports state when the data was captured and when Neon ends the branch: after the time in `--expire`, and after 30 days at the latest
- From then on, a server of the checkout holds the database, without that data
- Administrators of the branch get a new password, and the apps use that login
- `up` brings the declared schema to the branch and runs release tasks, as with an [endpoint](definition.md#033-endpoints) in `reconcile`
- `--replace` takes another branch and removes the one before it. The branch of a deleted checkout goes at its end
- When no branch can be had, such as without a key or with queues in the database, the archives are loaded and the report says why

Branches go once a newer one stands and no preview or checkout shares their storage any more. `backup create --sanitized` and `backup prune --apply` look for such branches. Take `branches` out of the policy and run `destroy` to remove the rest and then the empty server.

Before the order, the state names each branch at `services/backup/snapshot:archive-<id>`. When the command is interrupted or an archive does not load, that branch is removed again, by the next run at the latest. The archives stay, and previews go on with the branch before it.

## [08]-[NOT_BUILT]

- Return to an instant from the continuous archive in a store the environment left. `backup restore --at` reads the declared one alone
- Once sanitized archives can start from a continuous archive, `schedule` leaves the databases of these servers out, as both read the whole server
- Online moves must follow changes until writers stop and copies agree. After target writes begin, returning requires transferring those writes
- Across PostgreSQL versions or suppliers, follow rows by logical replication and refresh sequences after stopping writes where supported
- Transfer roles, DDL, large objects and unlogged tables separately. Logical row replication excludes them
- Restore a volume in Docker storage or on a shared filesystem beside its present files. Today it is cleared first
- Until then, an interruption leaves such a volume incomplete until the restore is repeated
- On a shared filesystem, other machines can still see the former files behind a path whose folder was exchanged, so programs need a new folder name
- Say what the first copy of a volume on a shared filesystem waits for. It is made while the programs run, without a time limit or a message
- Files that a machine outside the environment replaces many times a second can hold up that copy without end
- Online volume copies need consistent snapshots. Bucket moves need version and hold mappings when destination IDs differ
- Previews with `data` take it on a machine or at Neon. Templates with PostgreSQL at AWS, Azure, DigitalOcean or Cloud SQL are refused
- Those suppliers share no storage with a copy, so each preview would cost a whole server and load the archives into it
- `connect` leads to no database of a checkout that is on a branch, and `inspect` without an environment does not name the branch
- Compare the file `--credentials` of a controller with the logins its duties need. No plan reads it, so a login missing there fails the duty
- One `apply` that orders the only machine cannot start the schedule of `sanitized` for a supplier or `branches`, as a controller comes after it
- Empty servers for branches keep their major version. Archives of a later one need another server
