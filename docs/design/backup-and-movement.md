# [BACKUP_AND_MOVEMENT]

Zirbana archives the PostgreSQL databases that run on your machines. It archives no bucket, no key-value store and no database at a provider, and no command moves data to another machine or supplier. An environment without `backups` archives nothing, and its plan does not mention that.

```ts
import { app, backend, backups, environment, machine, node, postgres, ssh } from 'zirbana';
import { aws } from 'zirbana/aws';

const shop = app('shop', node('./web'), { resources: { db: postgres() } });
const web = machine('web', ssh({ host: '203.0.113.7' }));
const archives = backups(aws.s3('archives'), { schedule: { every: '6h', keep: 28 } });

export default backend('shop', shop, environment('production', web, archives));
```

`backups` takes an existing bucket or container of a [store](definition.md#05-stores). `plan` and `apply` then list each covered database, and each hosted database, key-value store and bucket left out. Schedules need at least one covered database, or the plan stays unresolved.

## [01]-[COVERAGE]

| [INDEX] | [DATA]                                    | [ARCHIVED]             | [OTHERWISE]                                           |
| :-----: | :---------------------------------------- | :--------------------- | :---------------------------------------------------- |
|  [01]   | Database on a machine, queues and streams | Yes                    |                                                       |
|  [02]   | Its settings, grants and extensions       | Yes                    |                                                       |
|  [03]   | Roles it uses                             | Yes, without passwords | Deployment state holds passwords                      |
|  [04]   | Settings of its server                    | For `backup test`      | Definition holds them                                 |
|  [05]   | Database at a provider                    | No                     | Backups of that provider, which no command restores   |
|  [06]   | `kv()`                                    | No                     | By [library](../../crates/databases/valkey/README.md) |
|  [07]   | `bucket()`                                | No                     | Copy with any S3 client                               |
|  [08]   | `cache()` and files inside containers     | No, and not listed     |                                                       |

Each archive holds one database at one moment, and archives of different databases have no moment in common. With a lost disk goes every write since the last archive, up to `every` and the time of one run. Nothing restores to a moment between archives.

## [02]-[RUNS]

With `schedule`, `apply` installs a systemd timer on each machine that hosts a covered database. It runs there without your computer. New databases, schedules and credentials reach the timer with the next `apply`.

- First run comes with the next slot of the timer. Run `zirbana backup create production` for an archive at once
- State an `every` in whole minutes that divide a day, or whole hours that divide a week, such as `6h`, `24h` or `7d`
- Other intervals, such as `36h` or `2d`, are refused, as no restart would keep them. Slots are fixed in UTC
- Slots missed while the machine was off run once after it starts
- Databases of a machine follow one another
- Runs end after `within`, or after `every` where it is omitted. Databases they did not reach get no archive
- Each archive needs free disk for a compressed copy in Docker's storage and another in `/var/tmp`, or the folder in `TMPDIR`

`apply` copies the credential variables of the store to the machine. Use a credential that does not expire. If none of them is set, the machine signs in to AWS, Google or Azure as itself, and not as your computer.

`backup create` takes an archive now, with or without a schedule. That second copy is then on the computer that runs the command. Each command captures the databases again, also after one that was interrupted. If that one had finished its upload, its archive stays beside the new one. If the store it used is gone, the next command stops and prints the `state settle` command that closes the old request.

## [03]-[FAILURE_AND_RETENTION]

When a database fails, its former archives stay and the run continues with the next database. Nothing repeats the failed one before the next slot. Only the journal of that machine records the failure, as no plan, metric or alert reports it. Look at the age of the newest archive, and read the journal when it is too old.

```sh
zirbana backup list production
zirbana connect machine:web production -- sudo journalctl --unit zirbana.backup-shop.production.service --lines 50
```

Its unit name ends in `<backend>.<environment>`. `backup list` prints service, database, archive ID, moment of capture and size, newest first. For a locked archive it adds until when the lock holds.

After each new archive of a database, all but its newest `keep` archives are deleted. Archives of `backup create` count too, so many of them push out scheduled ones. Runs of the timer remove what earlier runs left half uploaded, and `backup create` does so for an interrupted command. Neither can at [Google and Azure](../../crates/storage/backup/README.md#06-stores). Azure removes it after a week, and Google with a lifecycle rule alone.

An archive that cannot be read, for example after a copy without its metadata, counts as none of them and is not deleted. `backup list` names it, and each run reports a failure until you delete it at the store. While it can be newer than the newest readable one, `backup test` needs an archive ID.

- Databases with failing runs lose no archive
- Without a schedule, nothing is deleted. The same holds once the database or its schedule leaves the definition
- No command deletes an archive. Delete it at the store, under `<backend>/<environment>/backups/<service>/`
- Archives carry no lock, so the credential on a machine can delete them. Set a default retention on the bucket to prevent that
- Archives under such a retention stay past `keep`, until a run after their hold ends

## [04]-[TEST]

`backup test` restores an archive into a PostgreSQL server without network and removes that server afterwards. It changes neither archive nor live database. Take service and database from `backup list`, and an archive ID for another one than the newest.

```sh
zirbana backup test production main-app-shop-db shop_db
zirbana backup test production main-app-shop-db shop_db 019b5b0c-6f0e-7c4e-9d0e-3f8d2c7b1a55 --machine machine:web
zirbana backup test production --live app:shop/database:db
```

Tests use Docker on your computer, or on the machine you name. `--live` captures the running database and tests that copy without storing it.

Passing proves that the archive is undamaged and loads into the server image it came from. Row counts of each table, large objects, sequence positions and locale match the moment of capture, and `pg_amcheck` finds no broken table or index. Extensions, materialized views and subscriptions that differ are listed below the result, and under `restored.changed` with `--json`. The test compares counts and no values, and it does not start your app. No schedule runs it.

## [05]-[RECOVERY]

No command puts an archive back into service. The library does, with [`recover` and `switch`](../../crates/databases/postgres/README.md#02-recovery). Run a program like this one on the machine that hosts the database:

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
    let format = ArchiveFormat { content_type: "application/x-tar", metadata_name: "snapshot" };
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

- `recover` builds the copy beside the live database, which keeps serving. It refuses a server without room for both
- `switch` ends open sessions and exchanges the names. App logins and passwords stay as they are
- Writes since the archive are in `shop_db_before` alone. Copy what you need, then drop it by hand
- Schema of the archive comes back with it. If it is older than the definition, the next `apply` changes it
- `destroy --delete` keeps the volume while that database is on it, as nobody recorded it

Without the library, unpack the archive with `tar`. `pg_restore` of PostgreSQL 19 reads the folder `postgres-snapshot/data`.

When the disk itself is lost, `apply` refuses to start an empty server in place of the recorded volume. The [CLI guide](../../cli/README.md#049-machine_gone) has the steps that give the old volume up and start an empty database. Recover into it before users return.

## [06]-[MOVES]

Servers with a volume stay on their machine, those of databases, buckets, key-value stores and caches alike. Placement keeps them there, and `plan` refuses a `place` rule, an `instance` or a `hosted` supplier that would put their data elsewhere.

To move data, copy it out, take the app out of the definition, apply and delete the data with `destroy --delete`. Then put the app back in its new place, apply and copy the data in. The app is offline from before the copy until the end. For a database on a machine, that is `backup create` and the recovery above. For a bucket, use an S3 client, which leaves versions and locks behind. No operation of a deployment loads a copied key-value store, so your app has to write those keys again.

## [07]-[NOT_BUILT]

- Recovery commands restore beside the original and exchange names. The original stays, as it holds writes the archive lacks
- Key-value archives come from `copy_dataset`, which reads a live server and keeps the expiry of each key
- Recovery to a chosen time uses pgBackRest base copies and WAL, beside the archives above
- Base copies stay while any WAL or increment needs them. A gap in the WAL ends the recoverable range until the next base copy
- Credentials on a machine create archives and delete none, so whoever takes over the machine cannot delete its archives
- Production data gets a backup by default, on another machine if there is one. The plan names a disk, host or site they share
- Moves prepare the target, copy, follow later writes, stop writers, compare, switch and keep the source
- Until the target accepts writes, a move is undone by letting the source write again. Afterwards, only a transfer back undoes it
- PostgreSQL moves between versions or suppliers use logical replication. Equal versions on your machines use a base copy and WAL
- Logical replication leaves out roles, large objects and unlogged tables. They are copied while writers are stopped
