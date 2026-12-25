# [BACKUP_AND_MOVEMENT]

Zirbana archives the PostgreSQL databases and key-value stores that run on your machines. It archives no bucket and no database at a provider, and no command moves data to another machine or supplier. [`backup restore`](#051-hosted_databases) returns a database server at a provider to a backup that provider holds. An environment without `backups` archives nothing, and its plan does not mention that.

```ts
import { app, backend, backups, environment, machine, node, postgres, ssh } from 'zirbana';
import { aws } from 'zirbana/aws';

const shop = app('shop', node('./web'), { resources: { db: postgres() } });
const web = machine('web', ssh({ host: '203.0.113.7' }));
const archives = backups(aws.s3('archives'), { schedule: { every: '6h', keep: '7d' } });

export default backend('shop', shop, environment('production', web, archives));
```

`backups` takes an existing bucket or container of a [store](definition.md#05-stores).

## [01]-[COVERAGE]

| [INDEX] | [DATA]                                                 | [ARCHIVED]        | [OTHERWISE]                                                   |
| :-----: | :----------------------------------------------------- | :---------------- | :------------------------------------------------------------ |
|  [01]   | Database on a machine, its queues, settings and grants | Yes               |                                                               |
|  [02]   | Roles it uses                                          | Without passwords | Deployment state holds passwords                              |
|  [03]   | Database at a provider                                 | No                | Backups of that provider, by [command](#051-hosted_databases) |
|  [04]   | `kv()`, with the expiry of its keys                    | Yes               |                                                               |
|  [05]   | `bucket()`                                             | No                | Copy with any S3 client                                       |
|  [06]   | `cache()` and files inside containers                  | No                |                                                               |

An archive of a key-value store holds its whole server, so apps that an [`instance`](../SHAPE.md#012-environments) puts on one server share an archive. It has the name `0`, the number of the one database there, and no logins.

Each archive holds one database at one moment, and archives of different databases have no moment in common. A lost disk takes every write since the last archive, up to `every` and the time of one run. Nothing restores to a moment between archives.

## [02]-[RUNS]

With `schedule`, `apply` installs a systemd timer on each machine that hosts a covered database or key-value store. It runs there without your computer. New databases, schedules and credentials reach the timer with the next `apply`.

- First run comes with the next slot of the timer. Run `zirbana backup create production` for an archive at once
- State an `every` in whole minutes that divide a day, or whole hours that divide a week. No restart would keep another interval, such as `36h`
- Slots are fixed in UTC
- Slots missed while the machine was off run once after it starts
- Runs take one database after another and end after `within`, or after `every` where it is omitted. Databases they did not reach get no archive
- Each archive of a database needs free disk for a compressed copy in Docker's storage and another in `/var/tmp`, or the folder in `TMPDIR`. One of a key-value store needs the second alone
- Key-value stores fork to write a copy, so memory grows by what apps change meanwhile

`apply` copies the credential variables of the store to the machine. Use a credential that does not expire. If none of them is set, the machine signs in to AWS, Google or Azure as itself, and not as your computer.

`backup create` puts that second copy on the computer that runs it. Each command captures the databases again, also after one that was interrupted. If that one had finished its upload, its archive stays beside the new one. If the store it used is gone, the next command stops and prints the `state settle` command that closes the old request.

## [03]-[FAILURE_AND_RETENTION]

When a database fails, its former archives stay and the run continues with the next database. Nothing repeats the failed one before the next slot. Only the journal of that machine records the failure, as no plan, metric or alert reports it. Look at the age of the newest archive, and read the journal when it is too old.

```sh
zirbana backup list production
zirbana connect machine:web production -- sudo journalctl --unit zirbana.shop.production.backup.service --lines 50
```

Its unit is `zirbana.<backend>.<environment>.backup`, and `zirbana daemon status daemon:backup production` prints its state. `backup list` also says until when the lock of an archive holds.

Age decides what goes, and never a count, as many archives in a short time would push out the older ones. After a scheduled run saved an archive of a database, it deletes those of the schedule captured more than `keep` before it. When you lower `keep`, the plan says `data: deleted`.

- Newest scheduled archive always stays. While runs fail, nothing is deleted, however old the last archive is
- Archives of `backup create` stay until you remove them, and that command deletes none
- `backup list` marks each archive as `scheduled` or `on request`
- Age ends when the store received the new archive, if its capture time is later. A machine with a clock that runs ahead deletes nothing too early

Runs of the timer remove what earlier runs left half uploaded, and `backup create` does so for an interrupted command. Neither can at [Google and Azure](../../crates/storage/backup/README.md#04-stores). Azure removes it after a week, and Google with a lifecycle rule alone.

Archives that cannot be read are not deleted, for example after a copy without their metadata, or when the store refuses to describe one. `backup list` names them beside the others with the reason, and each run reports a failure until you repair or remove them. If the store refused, look at the rights of its login first, as the archive can be whole.

- Without a schedule, nothing is deleted. The same holds once the database or its schedule leaves the definition
- `backup remove production <service> <database> <id>` shows one archive, readable or not, and deletes it with `--apply`
- Without a description from the store, a bucket with versions hides the archive and keeps its content
- It refuses an archive under a lock, and one of a [protected](definition.md#022-protection) database, key-value store or server. Lift the protection first
- Archives carry no lock, so the credential on a machine can delete them. Set a default retention on the bucket to prevent that

## [04]-[TEST]

`backup test` restores an archive into a server without network and removes that server afterwards. Without an archive ID, it takes the newest.

```sh
zirbana backup test production main-app-shop-db shop_db
zirbana backup test production main-app-shop-db shop_db 019b5b0c-6f0e-7c4e-9d0e-3f8d2c7b1a55 --machine machine:web
zirbana backup test production kv-app-shop-cart 0
zirbana backup test production --live app:shop/database:db
```

Tests use Docker on your computer, or on the machine you name. `--live` captures the running database and tests that copy without storing it.

Passing proves that the archive is undamaged and loads into the server image it came from. Row counts of each table, large objects, sequence positions and locale match the moment of capture, and `pg_amcheck` finds no broken table or index. Extensions, materialized views and subscriptions that differ are listed below the result, and under `restored.changed` with `--json`. The test compares counts and no values, and it does not start your app. No schedule runs it.

For a key-value store, passing proves that the checksum of the copy matches and that the server loads every key in it. The result states their number. No number at the source is compared, as apps go on writing during the capture.

## [05]-[RECOVERY]

No command puts an archive of a database on a machine back into service. The library does, with [`recover` and `switch`](../../crates/databases/postgres/README.md#02-recovery). Run a program like this one on the machine that hosts the database:

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::num::NonZero;
use std::path::Path;
use std::sync::Arc;

use secrecy::SecretString;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_backup::{ArchiveFormat, Repository, S3, Subject};
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, Host, Project};
use zirbana_object_storage::ObjectStorage;
use zirbana_postgres::docker::Container;
use zirbana_postgres::{Endpoints, Server};

async fn recover_shop(storage: ObjectStorage, id: Uuid, port: NonZero<u16>, password: &SecretString) -> Result<(), Box<dyn Error>> {
    let format = ArchiveFormat { content_type: "application/octet-stream", metadata_name: "snapshot" };
    let archives = Repository::new(Arc::new(S3 { storage, bucket: "archives".into() }), "shop/production/backups/".into(), format);
    let shop = Subject { service: "main-app-shop-db".into(), name: "shop_db".into() };
    let archive = archives.find(&shop, id).await?.ok_or("no archive has this ID")?;
    let file = NamedTempFile::new()?;
    archives.open(&archive, file.reopen()?).await?;

    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let project = Project::new(Namespace::new("zirbana"), "shop.production");
    let container = Some(Container { docker: &docker, project: &project, name: &shop.service });
    let server = Server { endpoints: Endpoints { server: port, password, container, .. }, owner: "zirbana", concurrency: NonZero::new(4).unwrap(), .. };
    server.recover(tokio::fs::File::open(file.path()).await?, "shop_db_recovered").await?;
    server.switch("shop_db_recovered", "shop_db", "shop_db_before").await?;
    Ok(())
}
```

`docker port zirbana.shop.production.main-app-shop-db 5432` prints the port. The password is `POSTGRES_PASSWORD` in the environment of that container, which `docker inspect` shows.

- `recover` builds the copy beside the live database, which keeps serving
- `switch` ends open sessions and exchanges the names. App logins and passwords stay as they are
- Writes since the archive are in `shop_db_before` alone. Copy what you need, then drop it by hand
- Schema of the archive comes back with it. If it is older than the definition, the next `apply` changes it
- `destroy --delete` keeps the volume while that database is on it, as nobody recorded it

Without the library, unpack the archive with `tar`. `pg_restore` of PostgreSQL 19 reads the folder `postgres-snapshot/data`.

When the disk itself is lost, [give the old volume up](machines.md#07-loss) and start an empty database. Recover the archive beside it and switch before users return.

### [05.1]-[KEY_VALUE_STORES]

An archive of a key-value store replaces everything on its server. Open it as above, for the subject with service `kv-app-shop-cart` and name `0`, then pass the file to `recover` of the [Valkey package](../../crates/databases/valkey/README.md#03-copies):

```rust
let copy = tokio::fs::File::open(file.path()).await?;
Engine::Valkey.recover(&docker, &Namespace::new("zirbana"), "zirbana.shop.production.kv-app-shop-cart", copy).await?;
```

The server restarts, and apps reconnect with the logins they have. Its former data stays in `/data/replaced` of the same volume until the next recovery.

### [05.2]-[HOSTED_DATABASES]

`backup restore` returns a hosted PostgreSQL server to a backup of its supplier, or to a time. It orders a new server and moves the apps over, and the old one stays.

```sh
zirbana backup restore production main
zirbana backup restore production main 2026-12-24T03:00:00Z --out restore.json
zirbana backup restore production main --at 2026-12-24T14:05:00Z --apply
```

Without a backup or a time, it lists what the supplier holds. With one, it prints the plan and orders nothing before `--apply`, or `apply --plan` with the saved file.

- New server has the size, standby and admitted sources the old one has at that moment. At Azure the standby follows after the restore
- State then names the new server, and the command applies the whole environment. Logins and passwords stay, and apps restart with the new address
- Writes since the chosen moment are on the old server alone. Stop the apps first if they must not write to it any more
- Nothing deletes the old server, and both are billed. The command prints its ID, and `state inspect` shows it as `former`. Delete it at its supplier
- Repeat the same command after an interruption or a lost reply. It continues with its first order and buys no second server. If the server is ready and only the apps are left, run `apply`
- Failed copies stay at the supplier, and the next restore names them until you delete them
- Backups the supplier does not hold, a backup that is not ready and a time to come are refused in the plan. Whether its log reaches a past time, the supplier says when it receives the order
- Servers under `existing` are refused. Restore them at their supplier, and state the new ID

The definition does not change, also not one with `adopt` and the ID of the old server.

## [06]-[MOVES]

Servers with a volume stay on their machine, those of databases, buckets and key-value stores alike. Placement keeps them there, and `plan` refuses a `place` rule, an `instance` or a `hosted` supplier that would put their data elsewhere.

To move data, copy it out, take the app out of the definition, apply and delete the data with `destroy --delete`. Then put the app back in its new place, apply and copy the data in. The app is offline from before the copy until the end. For a database or key-value store on a machine, that is `backup create` and the recovery above. For a bucket, use an S3 client, which leaves versions and locks behind.

## [07]-[NOT_BUILT]

- Recovery to a chosen time keeps a base copy while any WAL or increment needs it. A gap in the WAL ends the recoverable range until the next one
- Production data gets a backup by default, on another machine if there is one. The plan names a disk, host or site they share
- Until the target accepts writes, a move is undone by letting the source write again. Afterwards, only a transfer back undoes it
- PostgreSQL moves between versions or suppliers use logical replication. Equal versions on your machines use a base copy and WAL
- Logical replication leaves out roles, large objects and unlogged tables. They are copied while writers are stopped
