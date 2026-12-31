# [POSTGRESQL]

`zirbana-postgres` runs PostgreSQL 19 with PgBouncer in Docker and brings databases, roles, extensions, settings and tables to what you declare. It archives a database, proves that the archive restores, and puts a restored copy into service. On a server that somebody else runs, it manages databases, roles and extensions, and it changes the schema of a database of which you have one login.

```toml
[dependencies]
secrecy = "0.10"
tokio = { version = "1", features = ["fs"] }
zirbana-docker = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-postgres = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["docker"] }
zirbana-registry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

Feature `docker` adds servers and PgBouncer in containers with their routes, archives, declared schemas and test databases. Without it, a plan refuses a declared schema and names the feature. Feature `opentelemetry` turns samples of a server into metrics. Feature `client`, on by default, holds sessions with a server. Without it, `connection` still writes the URL of a [connection](#05-connections), and `installation` and `hazards` state names, ports, libraries and the kinds of loss a schema change can bring. `partitions` states how a partitioned table grows. Feature `schema` adds the JSON Schema of both declarations. The package needs a nightly Rust toolchain, and a server of a provider needs PostgreSQL 18 or later.

Call `statistics::DatabaseSample::observe` through the `Sample` trait with a connection to a hosted or self-hosted database. It reads that database's connections, size and activity counters since their last reset. `ServerSample` reads those of the whole server from PostgreSQL 19:
- `readings` of both hold each number under its OpenTelemetry name, with its unit, instrument, attributes and the time its count began
- `ServerSample::problems` lists what needs attention, such as refused connections, failed archiving or a standby that replays nothing
- `ServerSample::backends` counts sessions by database and role. Without the rights of `pg_read_all_stats`, a login sees the state of its own alone
- Counts of sessions with a hidden state include parallel workers, which no connection limit counts
- `ServerSample::exhausted_roles` names the roles at their connection limit. Without those rights, that can only be the role of the login itself
- `ServerSample::oldest` has the longest open transaction and statement, and is `None` without those rights
- `ServerSample::standby` tells how far a standby is behind and whether its replay is paused. It is `None` on a primary
- `DatabaseSizes` reads the size of every database the login may see. PostgreSQL adds up files for it, so give that a time limit of its own
- With the feature `opentelemetry`, `metrics` turns a sample into metrics

## [01]-[SERVER_ON_DOCKER]

This example starts a server, applies a schema, archives the database, rehearses the archive and then puts its content in the place of the database.

```rust
#![feature(default_field_values)]

use std::collections::BTreeSet;
use std::num::NonZero;
use std::path::Path;

use secrecy::SecretString;
use zirbana_docker::{Docker, Host, Namespace, Project};
use zirbana_postgres::databases::{Acquisition, Contents};
use zirbana_postgres::docker::{Configuration, Container, Evaluation, Restoration, rehearse};
use zirbana_postgres::installation::{PORT, RoleNames};
use zirbana_postgres::schema::{Declaration, Desired, read};
use zirbana_postgres::{Connection, DatabaseSpec, Demand, Hosting, Server, ServerSpec};
use zirbana_registry::PinnedImage;

async fn operate(image: &str, password: &SecretString, logins: [&SecretString; 3], folder: &Path, archive: &Path) -> Result<(), Box<dyn std::error::Error>> {
    const BOUND: NonZero<usize> = NonZero::new(4).unwrap();
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let (shop, image) = (docker.project(&Project::new(Namespace::new("example"), "shop"), BOUND), image.parse::<PinnedImage>()?);
    let administrator = Connection { port: PORT, password, .. };
    let server = Server { administrator, hosting: Hosting::SelfHosted, owner: "platform", concurrency: BOUND, .. };
    let server = Container { docker: &shop, name: "main", .. }.server(server);
    server.run(&Configuration { image: image.clone(), memory: NonZero::new(8 << 30), .. }).await?;

    let (roles, files, allowed_hazards) = (RoleNames::derived("orders"), read(folder).await?, BTreeSet::new());
    let credentials = [&roles.writer, &roles.reader, &roles.owner].into_iter().map(String::as_str).zip(logins).collect();
    let declaration = Declaration { files: &files, allowed_hazards: &allowed_hazards, .. };
    let evaluation = Evaluation { docker: &shop, image: &image };
    let schema = Some(Desired::Declared { declaration, evaluation });
    let acquisition = Acquisition::Create(Contents { schema, .. });
    let orders = DatabaseSpec { name: "orders", roles: &roles, acquisition, demand: Demand { replicas: 2, .. }, .. };
    server.reconcile(&ServerSpec { databases: vec![orders], credentials, .. }).await?;

    let snapshot = server.dump("orders", &mut tokio::fs::File::create(archive).await?).await?;
    rehearse(&shop, &snapshot.image, tokio::fs::File::open(archive).await?).await?;
    let restoration = Restoration::of(&server, "orders").await?;
    restoration.run(&server, tokio::fs::File::open(archive).await?, None).await?;
    Ok(())
}
```

- `image` names an image by digest that holds PostgreSQL 19 and PgBouncer, such as `ghcr.io/bsamiee/zirbana-postgres:19@sha256:…`
- `logins` are passwords you draw and store for each login. The app signs in as `orders`, on port 5432 or through a [pooler](#051-poolers)
- `Demand::replicas` counts the running copies of your app, by which connections are divided
- `memory` sizes the caches of PostgreSQL. It does not limit the container
- `run` lets PostgreSQL compress the whole pages that WAL holds after each checkpoint with Zstandard
- For an image that was built without Zstandard, state another `wal_compression` in `settings`
- `Container::data_directory` is the folder of the server's data, by default the one of the image
- To start the server on other data in the same volume, name its folder in `Container::data_directory`

`run` and `reconcile` can be repeated, also after an interruption, and do what is left. Ports listen on `127.0.0.1` of the Docker host, without TLS until the server has a [certificate](#013-encrypted_connections).

Open sessions take most new settings with the reload that `run` does. A setting such as `log_connections` is read by new sessions alone. `apply` replaces the sessions of the [poolers](#051-poolers) that lack it, each between transactions. After a reload alone, `Instance::renew_sessions` does the same.

`Container::server` returns an `Instance`, which has every operation of its `Server` and those that need the container: `run`, archives, restores and administrators. Pass it wherever a function takes `&Server`. Its sessions go through the Docker host, also over SSH.

`Instance::needs_restart` says whether `run` would restart the server, which ends every session.

`DatabaseSpec::acquisition` says what of a database is yours. Its `Contents` are what you declare inside: extensions, settings and the schema. Settings you leave out are reset, unless `undeclared_settings` is `UndeclaredSettings::Keep`.

To see what `reconcile` would do, call `Server::plan`. The plan keeps the `ServerSpec` it was made from, so `Server::apply` takes the plan alone, and has what it saw in `ServerPlan::observed`. When your specification depends on what the server holds, call `Server::observe` first and pass both to `Server::propose`.

- `ServerPlan::refused` names each database the plan leaves out, with its reasons, such as the role of another owner or a missing password
- Nothing of these databases changes, and `apply` goes on with the others. A role that no database uses stands there itself
- `DatabasePlan` says what one database needs, in the order in which it happens: `changes`, `preparation`, `schema`, then `grants`
- `ServerPlan::roles` has each role and each login that changes, or that an app still needs
- `RolePlan::stage` says when a role changes: `First`, `During` the work on one database, or `Last`
- Roles an adoption brings in change during their database, as their former login ends only once the database is taken over
- `grants` has who gets rights on the tables: apps that read the database of another app, and everybody again once the schema has changed
- `RoleChange` is what a role or login needs, such as a password, the rights and settings of its principal, or its removal
- `ServerPlan::client_changes` has the logins of `ServerSpec::clients` that change in one database
- `DatabaseChange::Grant` has in `former_owners` whoever loses a database through an adoption
- Each of these changes has a sentence for a plan somebody reads
- `ServerPlan::limits` divides the connections of the server among its logins
- `ServerPlan::without` takes out databases you leave for later
- `apply` returns each database, role or login that failed with its error, and the [poolers](#051-poolers) under `Subject::Pooler`
- `apply_with` hands each database to your closure once it and its logins are ready, and the closure says how the database ended
- `Prepared::change_schema` goes on with the schema of that database and reports each step

### [01.1]-[ISSUED_LOGINS]

`IssuedLogin` is a login with the rights of its `Principal` under a name of its own. Other memberships, direct grants and settings of the login go.

- `ServerSpec::issued` lists further logins of your own apps. Rotation gives an app its next password this way
- Logins in `issued` assume their principal and share its connections
- `ServerSpec::clients` lists logins of programs somebody else runs. A `Client` has connections of its own, by the same rule as `DatabaseSpec::demand`
- Clients have the principal `Editor` or `Viewer` of an app. They inherit the rights of that group and cannot become it
- `Client::reader` is a second login of the same program, for its read-only sessions
- `RoleNames::viewer` reads and `RoleNames::editor` changes rows. Nobody signs in as either, and they exist once a client needs them

`reconcile` repairs all of them, and removes a login in `issued` whose principal has left the declaration. Clients stay when their database is retained or only in `recorded`, until you remove them. `issue` serves a login of your own between runs.

`remove_login` takes a login away and hands what it owned to the owner of each database. It refuses new sessions first. `OpenTransactions::Await` waits up to `Server::drain` for open transactions and fails when one stays. `OpenTransactions::End` ends them, as for a client whose access is over. A role that owns a database cannot be removed.

Suppliers restore a server with every login it had, also those that a rotation, an app that left or a grant had ended. Before an app learns the address, call `Server::end_other_logins` with the names your records call valid:

```rust
use std::collections::BTreeSet;

use zirbana_postgres::roles::ValidLogins;
use zirbana_postgres::{PostgresError, Server};

async fn after_a_restore(restored: &Server<'_>, former: &Server<'_>, valid: &ValidLogins<'_>) -> Result<(), PostgresError> {
    let ended = restored.end_other_logins(&valid.users().collect()).await?;
    println!("{ended:?} can no longer sign in");
    former.end_other_logins(&BTreeSet::new()).await.map(drop)
}
```

- It ends all other logins of your own, with their open transactions
- Logins of other owners or made by hand stay, as does the administrator of the `Server`
- With an empty set nobody but that administrator signs in any more, as on a server your apps have left
- Roles stay with what they own, so the next `reconcile` can admit them again
- One that cannot be ended keeps no other from its end. The error names each, and a repeat goes on with them
- It needs no superuser and sets no password. On a server of your own after a failover, [`Instance::restore_logins`](#075-promotion) does both

`LiveState::roles` has each role and login by its name. An `Err` is a role of somebody else, with the `Refusal` for whoever needs it. In a `Role`, `LoginState::Drifted` is a login that has another password than the recorded one, or sessions left after its end. `MembershipMismatch` means that it lacks a direct grant of its principal in the form it needs. A `Role` also lists what it has beyond its declaration: attributes and memberships in `excess`, and `undeclared_databases`, where somebody gave it a right by hand. `reconcile` revokes these. A membership that another administrator granted can stay beyond your reach. `Excess::Membership` then has `is_revocable: false` and names who granted it.

Logins whose name belongs to somebody else are refused before anything changes. One in `issued` leaves its database out of the plan, and one of a client only itself.

`Server::poolers` names the [poolers](#051-poolers) that lead to a server. `issue`, `retire_login`, `remove_login`, `apply` and `reconcile` bring all of them along:
- Poolers take the next logins and limits first, so that no client they close comes back with a former login
- Then they close every client that connected before that under a login that ended, also one that was still signing in
- Clients that never complete their login hold this up until `Server::drain`, and the call fails
- Sessions with former settings of a database or a role are replaced between transactions
- When a transaction outlasts `Server::drain`, its session ends with it, and the next run asks for that database again
- Before a pooler replaces sessions, it waits up to a second for a moment without new ones
- Without that wait, PgBouncer could cut off a login of its own, and refuses clients for a while after that
- PostgreSQL has changed when a pooler refuses. Repeat the call, which finishes with the poolers
- `Server::login_secrets` reads the secrets of logins that exist, on a server of your own
- `retire_login` ends the login of a role, or gives it a standby password, and removes the login that served in its place

Secrets of one role and password are always the same, so clients of a pooler stay connected when a login is written again.

While former copies of an app still run, set `ServerSpec::retirement` to `Retirement::Deferred`. Logins they use then stay, and `ServerPlan::defers` tells whether a later run has something to take.

### [01.2]-[RESERVED_SCHEMAS]

Libraries such as a job queue keep their tables in a schema of their own beside those of the app. Name it in `Server::reserved_schemas`, and `reconcile` leaves the rights there alone. State them with `grant_schema`:

```rust
use std::collections::BTreeMap;

use sqlx::PgConnection;
use zirbana_postgres::Server;
use zirbana_postgres::roles::privileges::{Routines, SchemaGrant};

async fn admit(server: &Server<'_>, connection: &mut PgConnection) -> Result<(), sqlx::Error> {
    let sender = SchemaGrant { tables: &[], sequences: &[], routines: Routines::Named(&["send"]) };
    server.grant_schema(connection, "jobs", &BTreeMap::from([("orders", sender)])).await
}
```

- Roles you name get what their grant states, and `CONNECT` on the database if they lack it
- `PUBLIC` and other roles of `Server::owner` lose every right in the schema. Roles of others keep theirs
- `Routines::Queries` admits functions that are `STABLE` or `IMMUTABLE` and not `SECURITY DEFINER`
- Call it in the transaction that installs the objects, so nobody reaches them in between

### [01.3]-[ENCRYPTED_CONNECTIONS]

For clients on other machines, publish the port of `Instance::spec` at the address they dial, and give the server a certificate for that name or address:

```rust
use std::error::Error;

use secrecy::SecretString;
use zirbana_postgres::docker::{Configuration, Instance, ServerTls};

async fn encrypt(server: &Instance<'_>, configuration: Configuration, chain: String, key: SecretString) -> Result<(), Box<dyn Error>> {
    let tls = ServerTls { chain, key, plaintext: ["10.8.0.0/24".parse()?].into() };
    Ok(server.run(&Configuration { tls: Some(tls), ..configuration }).await?)
}
```

- `chain` and `key` are PEM. The server loads the first certificate and each later one without a restart, and open sessions go on
- It answers with TLS then, and refuses every other connection before it asks for a password
- Programs on the Docker host and in the Docker networks of the server can go on without TLS
- `PoolerConfiguration::client_tls` does the same for a [pooler](#051-poolers) that has clients on other machines
- Networks in `plaintext` can do without TLS too. Name those that encrypt by themselves, such as a mesh
- Clients connect with `Tls::Authority`, which checks the name or address they dial
- Members that [replicate](#07-replication) the server state the authority of the others in `Membership::tls`
- In rootless mode, and for IPv6 clients of a network without IPv6, Docker replaces the address of a client by its own
- Clients with the address of Docker all look like programs on the Docker host

`Configuration::settings` takes other settings of TLS, such as `ssl_min_protocol_version`, for PostgreSQL.

## [02]-[RECOVERY]

`dump` writes one database into a tar archive while clients go on writing. `rehearse` restores the archive in a server without network, compares it and checks every table and index, so call it for each archive you count on. The image it takes is that of the source, or a later one.

Archives begin with a manifest, so `ArchivedDatabase::read` needs no more than their first kilobytes:

| [INDEX] | [FIELD]                     | [HOLDS]                                                                                                  |
| :-----: | :-------------------------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `snapshot`                  | Database, cluster, image and settings it comes from, its moment, and extensions left out                 |
|  [02]   | `major`                     | PostgreSQL version that a restore needs at least                                                         |
|  [03]   | `bytes`, `compressed_bytes` | Size of the database at its source, and of the archive                                                   |
|  [04]   | `inventory`                 | Rows and contents of tables, large objects, sequence positions, locale, extensions, views, subscriptions |

Restores judge an archive by its manifest before anything else reaches the server. They refuse one that needs a later PostgreSQL, that gives data to a role of another owner, or that leaves less than `max_wal_size` free. `ArchivedDatabase::admission` answers in advance, with the space the restore takes and the [extensions](#026-missing_extensions) the copy comes without. `dump` first writes to the disk of the Docker host, and gives up before that has less than `max_wal_size` left. Archives do not hold a checksum of themselves, so keep one with your store.

Set `Server::system` to the destination cluster's identifier to bind observation, reconciliation, capture, recovery, database removal and login rotation to that cluster. A `Restoration` stays with the cluster it was made on. The archive can come from a different cluster.

For other SQL work, `Server::with_cluster(database, run)` runs the callback on a session that matched `Server::system`. Without that identifier it opens an ordinary administrator session.

`recover` builds a copy beside the live database, under a name you choose, to read it or to compare it. To replace a database by its archive, use a [`Restoration`](#021-restorations).

Both name the copy only once it has what the source had, and so does `rehearse`:
- Each table has the same number of rows, and the sum over their hashes is the same
- Rows that differ in one character change the sum, and their order does not
- Generated columns are computed again and take no part
- Large objects are as many and as long, with the same sum over their contents
- Locale and positions of sequences are the same. Sequences of extensions are left out
- Noncycling sequences can be ahead of the archive in their direction of travel

`VerifiedRestore::changed` lists what the server decides: versions of extensions and the rows they supply, materialized views and subscriptions. To review a restore, compare the inventory of `Admission::archive` with `Instance::inventory` of the live database.

Each inventory reads all rows once, so a capture reads them twice, and a restore reads the copy once after it is loaded. For 500 GB of tables, scaled up from tables of up to 1 GB that one server read from memory:

| [INDEX] | [ROWS]               | [ONE_PROCESS] | [THREE_PROCESSES] |
| :-----: | :------------------- | :-----------: | :---------------: |
|  [01]   | 170 bytes, with JSON |  34 minutes   |    12 minutes     |
|  [02]   | 10 kB of text        |   6 minutes   |     6 minutes     |

Disks that read 500 MB per second take 17 minutes for them in any case. Captures compute beside the dump in one session, which PostgreSQL gives 2 more processes by default (`max_parallel_workers_per_gather`). Copies are read table by table in as many sessions as `Server::concurrency`, and in 4 by `rehearse`. While a [`Restoration`](#021-restorations) compares its copy, the former database serves.

- Archives hold the roles of the database without their passwords. `reconcile` sets them again
- Recovery uses roles that exist already as they are, if their comment is that of the archive or names `Server::owner`. It refuses others
- Copies need disk space for a second database

### [02.1]-[RESTORATIONS]

With a `Restoration`, the content of an archive takes the place of a database. The former one stays beside it until you forget it. `Restoration::of` reads which database serves and how many connections it takes. Save the value before the first call:

```toml
[dependencies]
serde_json = "1"
```

```rust
use std::error::Error;
use std::path::Path;

use tokio::fs;
use zirbana_postgres::docker::{Instance, Restoration};

async fn restore(server: &Instance<'_>, archive: &Path, saved: &Path) -> Result<(), Box<dyn Error>> {
    let restoration = Restoration::of(server, "orders").await?;
    fs::write(saved, serde_json::to_vec(&restoration)?).await?;
    let copy = restoration.run(server, fs::File::open(archive).await?, None).await?;
    println!("{} rows in {} tables and views", copy.verified.rows, copy.verified.relations);
    Ok(())
}
```

`run` is all of it for one database. Its steps are calls of their own on the same value:

| [INDEX] | [CALL]    | [EFFECT]                                                                      | [ANSWER]       |
| :-----: | :-------- | :---------------------------------------------------------------------------- | :------------- |
|  [01]   | `admit`   | Refuses what would stop `install`, such as a replication slot of the database |                |
|  [02]   | `stage`   | Loads the archive into a closed copy beside the database                      | `RestoredCopy` |
|  [03]   | `close`   | Refuses clients and ends their sessions, within `Server::drain`               |                |
|  [04]   | `install` | Closes the database and gives its name to the copy                            | `RestoredCopy` |
|  [05]   | `reopen`  | Lets clients to the copy, or before `install` back to the former data         |                |
|  [06]   | `undo`    | Drops the copy and reopens the database, if it still exists                   |                |
|  [07]   | `forget`  | Drops the former database                                                     |                |

Every call looks on the server first how far the restoration came and does what is left, so it can be repeated after an interruption. The value you saved is enough to go on:
- `stage` returns at once where the copy is complete or serves already, without reading the archive
- `staged` does the same without an archive, and refuses where no copy is complete, as `close` and `install` do
- `undo` refuses when the copy serves, as an interrupted `install` can have reached the server
- `forget` refuses while the former database still serves
- When you no longer know how far a restoration came, call `settle`
- `settle` undoes a restoration whose copy does not serve yet, and finishes the `install` of one whose copy does
- When `close` or `install` fails, the database takes connections as before. After an interruption, `reopen` or `undo` opens it

Restore databases that belong together in this order: `stage` and `admit` all, `close` all, `install` all, then `reopen` them. Run one restoration of a database at a time, as a closed database does not say who closed it.

- Until `install`, read the copy under `copy_name` as a superuser. Nobody else can connect to it
- After it, read the former database under `former_name` in the same way. Writes since the archive are there alone
- `stage` can take a [`Preparation`](#023-sanitized_archives), which changes the copy before it counts as staged
- `RestoredCopy` is the report of the restore and of its preparation
- That report is the comment of the copy, and later that of the former database
- When somebody overwrites the report, a copy is loaded again, and a restoration that serves already goes on without it
- Restored databases keep the mark of their archive if that names `Server::owner`
- Otherwise they get a new mark where the former database had yours, and `reconcile` compares their schema from the beginning
- Roles that came with the archive stay after `undo`
- Where commits wait for a standby, `stage`, `install` and `reopen` do so too, so a failover finds the restore on the server it promotes
- Programs that load the rows do not wait for a standby

### [02.2]-[SNAPSHOTS]

`dump` fixes the moment of the archive and writes it in one call. `Instance::snapshot` passes a `Dump` to a closure as soon as the moment is fixed. While a snapshot is open, [maintenance](#08-maintenance) and changes of the declared schema wait, as a table rewritten after it would look empty. To archive more than one database at one moment, pause their writers, open each snapshot, resume the writers and call `Dump::write`. `Dump::snapshot` holds the time.

`Connection::load` loads an archive into a new database of a server without a container, such as one at a supplier. Its administrator needs `CREATEDB` and `CREATEROLE`, and the programs run in a container of `Docker`. It creates the missing roles of the archive without passwords and marks the database as yours. An interrupted call leaves part of the database behind, so load into a server you can discard.

### [02.3]-[SANITIZED_ARCHIVES]

`sanitize` makes an archive for people who may not see the original rows. It restores an archive in a server without network, runs your SQL there and dumps the result:

```rust
use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use tokio::fs::File;
use zirbana_docker::ProjectClient;
use zirbana_postgres::docker::{ArchivedDatabase, Preparation, sanitize};

async fn sanitized(docker: &ProjectClient, archive: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let sql = "UPDATE customer SET email = format('customer%s@example.com', id), phone = NULL;";
    let preparation = Preparation {
        sanitize: BTreeMap::from([("customers.sql".into(), sql.as_bytes().to_vec())]),
        omit: ["audit.*".to_owned()].into(),
        statements: Vec::new(),
    };
    let image = ArchivedDatabase::read(&mut File::open(archive).await?).await?.snapshot.image;
    let (_, prepared) = sanitize(docker, &image, File::open(archive).await?, &preparation, &mut File::create(output).await?).await?;
    prepared.cleared.iter().for_each(|cleared| println!("{cleared}"));
    Ok(())
}
```

Steps run in this order, so nothing an earlier one leaves behind reaches the archive:

| [INDEX] | [STEP]       | [EFFECT]                                                                                           |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------- |
|  [01]   | `sanitize`   | Files run in name order as the superuser, so row-level security hides nothing and triggers fire    |
|  [02]   | `omit`       | Tables that match a pattern lose their rows, also those a trigger wrote                            |
|  [03]   | Outside      | `pg_cron` jobs stop, `pgmq` queues with their archives empty, subscriptions and foreign logins go  |
|  [04]   | `statements` | Your own statements run. Each returns JSON lines, which `Prepared::replies` holds                  |
|  [05]   | Derived data | Materialized views refresh, and planner statistics are deleted and made again                      |
|  [06]   | Settings     | Settings of the database and its roles stay out of the archive, as one can hold the salt of a hash |

- Each file is a script for `psql` without its backslash commands
- One session runs all files, so a temporary table of the first is there for the second
- Large objects stay as they are, and `Cleared::LargeObjects` counts them. Remove them with `lo_unlink`
- `Cleared::Unmatched` names a pattern that no table matches
- Definitions stay: names of roles with rights, comments, defaults, function bodies and the texts of `pg_cron` jobs
- When SQL fails, the error states its file, line and SQLSTATE. Messages stay for errors about definitions alone, as others can quote a row
- Leave room on the host for the dump and for a second copy of the database
- Labels work as well: request the extension `anon` for the database, and state `SELECT anon.anonymize_database();` as the SQL

Servers of a provider have no archive of yours, and their administrator is no superuser. `ServerCopy::sanitize` reaches such a server from a container on the Docker host and changes the rows on the server itself, so the original ones never leave the provider. It overwrites the database it connects to. Point it at a [copy of the server](../managed-databases/README.md#041-copies) that the provider made for this, state in `captured` which moment that copy holds, and delete it afterwards.

On such a copy, the administrator first takes membership in the roles that own objects there, as far as it may grant them. A policy that would hide rows from it is an error, never a smaller update.

`Restoration::stage` applies a `Preparation` to the copy of a [restoration](#021-restorations), as for a preview that starts with data of production.

### [02.4]-[CONTINUOUS_ARCHIVING]

Archives of `dump` hold one moment each. With `Configuration::archiving`, the server sends every segment of its WAL to an object store through pgBackRest, and `back_up` adds base backups from which that WAL can be replayed:

```toml
[dependencies]
jiff = "1"
url = "2"
```

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::time::Duration;

use jiff::Timestamp;
use secrecy::SecretString;
use zirbana_postgres::docker::{Configuration, Instance};
use zirbana_postgres::pgbackrest::{AccessKey, Archive, Archiving, Policy, Repository, Service, StanzaLock, UriStyle};
use zirbana_registry::PinnedImage;

async fn archive(instance: &Instance<'_>, image: PinnedImage, id: SecretString, secret: SecretString, lock: &impl StanzaLock) -> Result<(), Box<dyn Error>> {
    let (day, week) = (Duration::from_hours(24), Duration::from_hours(7 * 24));
    let repository = Repository {
        endpoint: "https://s3.eu-central-1.amazonaws.com".parse()?,
        bucket: "archives".to_owned(),
        service: Service::S3 { region: "eu-central-1".to_owned(), uri_style: UriStyle::Host, key: Some(AccessKey { id, secret, token: None }) },
        path: "production".to_owned(),
        authority: None,
        passphrase: None,
    };
    let policy = Policy { objective: Duration::from_mins(5), every: day, full: week, keep: 2 * week };
    let archiving = Archiving { stanza: lock.stanza().clone(), repository, policy, .. };
    instance.run(&Configuration { image, archiving: Some(archiving.clone()), .. }).await?;
    instance.back_up(&archiving, lock, None).await?;

    let archive = instance.archive(&archiving.stanza, &Archive::default()).await?;
    for interval in archive.intervals() {
        println!("timeline {} from {} until {}", interval.timeline, interval.instants.start(), interval.instants.end());
    }
    archive.problems(&policy, Timestamp::now()).for_each(|problem| println!("{problem}"));
    Ok(())
}
```

- `Archiving::stanza` names the server in the store. Keep it when the server moves, and give every server its own
- `Policy::objective` is the most time whose changes you may lose. Segments close after half of it, which leaves the other half for the upload
- Call `back_up` as often as you like, such as every hour
- `back_up` takes a base backup once `Policy::every` has nearly passed since the newest one, and returns `None` before
- Once `Policy::full` has passed since the last full backup, `back_up` copies the whole server, and otherwise what changed
- To take a backup at once, state its `BackupKind`
- On its first call, `back_up` creates the stanza. `prepare_archive` does that alone
- Both have the server archive the history of a timeline that began while it archived nothing, as after a failover
- Both wait up to 30 seconds while the archiver of the server holds the stanza
- Until the stanza exists, the server keeps its WAL and logs that it cannot archive
- When a new, empty server took the place of a lost one, the stanza goes on with it. Backups and WAL of the former cluster stay until they expire
- On a standby `back_up` does nothing and returns `None`, so a timer can stand on every member
- Drop the call to end pgBackRest in the container. It ends as well when the calling process is killed
- Archiving starts with a restart of the server. A changed login, authority or policy takes effect without one
- WAL stays on the server until it is archived, and can fill its disk while the store is out of reach
- `docker::sample::<RecoveryPoint>` reads how old the newest change in the archive is, which is 0 on an idle server
- `postgresql.archiver.recovery_point.age` is the metric of that age
- Segments take 16 MiB however little was written. With an objective of 5 minutes, that is up to 9 GiB a day while the store is away
- Servers that stopped on a full disk need free space first, as PostgreSQL archives nothing before its crash recovery ends
- Above a limit (`archive-push-queue-max`), pgBackRest can drop WAL. The library sets none, as the server would count dropped segments as archived
- PostgreSQL counts WAL it received from another writer as archived, so a promoted server leaves out what the lost one had not sent
- [Members](#077-members) keep that WAL and archive it once they write
- On a server of your own, `replication::archive_again` archives that WAL from a position on
- Servers that come out of a recovery archive the history of their timeline as soon as they run

`back_up`, `prepare_archive` and `expire` rewrite the same files in the store, and pgBackRest locks inside one container alone. An expiry on another machine would remove a base backup that ends meanwhile. So each of them takes a `StanzaLock`, a proof that nobody else changes the stanza:
- Programs on one machine take `LocalLock::acquire` with a folder they share. It fails with `WouldBlock` while another one has the lock
- Programs on different machines implement `StanzaLock` for a lease in a store they all reach, and drop the call when they lose it
- Make one change under a lock at a time, also within one program
- After a dropped call, await `Docker::finished` before you give the lease back
- WAL of the server needs no lock

`Service::Google` and `Service::Azure` take the place of S3. At Azure, `endpoint` is the address of the account (`https://shop.blob.core.windows.net`) and `bucket` the container, and at Google `endpoint` is `https://storage.googleapis.com`. Without a key, pgBackRest uses the login of the machine at each of them. State `authority` for a server with a certificate of your own, and `passphrase` to encrypt everything before it leaves the server. The archive cannot be read without that passphrase, and it cannot change later.

With the feature `accounts`, `Repository::in_bucket` takes a [`Bucket`](../../cloud/accounts/README.md) that you opened with any login of its supplier. It refuses a login that ends or that pgBackRest cannot use, such as a session token.

`Repository<Secret>` serializes for any `Secret` that does, such as the name of a variable. With `SecretString`, the default, it does not. `try_map` turns one into the other.

#### [02.4.1]-[INTERVALS]

`Archive` holds what is in the store: clusters, the WAL of each timeline as ranges without a gap, the history files, and base backups with image, size and the settings a recovered server needs. A base backup made without this package has neither image nor settings. `intervals` derives from it to which instants you can return:

| [INDEX] | [FIELD]      | [MEANING]                                                                                         |
| :-----: | :----------- | :------------------------------------------------------------------------------------------------ |
|  [01]   | `instants`   | First moment a base backup is consistent, to the last one known to be stored                      |
|  [02]   | `positions`  | Same as LSN. Replay that stops before the last one missed something. It can go on in that segment |
|  [03]   | `timeline`   | Timeline that was written at these instants                                                       |
|  [04]   | `followed`   | Timeline to replay along. It is a later one when that holds the last WAL before the fork          |
|  [05]   | `is_current` | Whether the server that answered still writes it                                                  |
|  [06]   | `backups`    | Base backups from which replay reaches it, oldest first                                           |

- Everything written until the end of `instants` is stored. An instant after it is refused, also when no change followed
- While the server answers, it says itself until when that holds. Otherwise the end is the last commit or rollback in the WAL
- `Instance::archive_through` closes the WAL file the server writes, and waits until everything up to an instant is stored
- Before you return to a moment of the last minutes, call `Instance::archive_through`
- All instants are on the clock of the server that wrote them. The clock of the store counts for nothing
- Intervals end where a segment is missing or stored in different versions. The next one starts with the first base backup after the gap
- Promotion of a standby and recovery to a former instant begin a timeline. Its interval starts with the first record of its own
- Intervals of different timelines overlap when a former writer went on after a promotion. `Target::resolve` then asks for the timeline
- `problems` names a server that archives nothing, gaps, missing history files, damaged backups and those that should have expired
- `Problem::Elsewhere` is a segment the server counts as archived and the store does not have, as after a change of bucket on one side
- Once the newest base backup is older than one and a half times `Policy::every`, `problems` names that too

Pass the `Archive` of the last review as the second argument, and save the new one for the next review. pgBackRest asks the store once for every 256 segments, which are some 750 requests for 30 days of a server with 100 GB of WAL a day. With the former archive, `archive` asks for the folders alone, then for the oldest and the newest one of each timeline. What a lost server had confirmed stays known too. Pass `Archive::default()` for the first review, and now and then to notice segments that somebody deleted in the middle.

`Reader` does the same for programs without Docker. It takes a closure that runs a command where pgBackRest and the programs of PostgreSQL are installed.

#### [02.4.2]-[EXPIRY]

Nothing expires by itself. `ArchiveClient` needs no server. It runs pgBackRest in a container of its own, with a login that no database server knows:

```rust
#![feature(default_field_values)]

use zirbana_docker::ProjectClient;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::ArchiveClient;
use zirbana_postgres::pgbackrest::{Archiving, StanzaLock};
use zirbana_registry::PinnedImage;

async fn expire(docker: &ProjectClient, image: &PinnedImage, archiving: &Archiving, lock: &impl StanzaLock) -> Result<(), PostgresError> {
    let client = ArchiveClient { docker, image, archiving, .. };
    client.expire(lock).await?.iter().for_each(|backup| println!("removed {}", backup.label));
    Ok(())
}
```

- Pass the `Archiving` of the server with the deletion login in its `Repository`. Stanza, path, policy and passphrase have to be the same
- Each instant within `Policy::keep` can be reached, as the newest full backup older than that stays, with everything after it
- Expiry in pgBackRest counts over all clusters of the stanza. Backups of a former one go once the new one has a full backup of that age
- WAL in front of the oldest remaining backup goes with the backups that needed it
- `Archive::expiring` lists what an expiry would remove, without asking the store
- When the oldest backup that stays has damaged pages, pgBackRest removes nothing and `expire` fails with `Fault::Damaged`
- After an interruption, call `expire` again
- `expire` keeps one full backup for good
- For a server that is gone, `remove` deletes the whole archive of its stanza. Nothing may archive to a stanza you remove
- `stanzas` lists the stanzas the repository holds
- `archive` of the client reads the store when the server is gone. No interval is current then
- `verify` reads and checks every segment and base backup, and fails with `Fault::Damaged`. It downloads the whole archive, so run it rarely
- With a base backup, `verify` checks that one, those it builds on and all WAL. Missing segments are left to `problems`

#### [02.4.3]-[RIGHTS]

Servers use one login for their WAL and their base backups. These are the rights of each operation, below the `path` of the repository:

| [INDEX] | [OPERATION]                  | [IN_ARCHIVE_STANZA] | [IN_BACKUP_STANZA]     |
| :-----: | :--------------------------- | :------------------ | :--------------------- |
|  [01]   | WAL of the server            | Read, write         | None                   |
|  [02]   | `prepare_archive`, `back_up` | Read, write         | Read, write and delete |
|  [03]   | `expire`                     | Read, delete        | Read, write and delete |
|  [04]   | `archive`, recovery          | Read                | Read                   |

Stores name them differently:

| [INDEX] | [RIGHT] | [AMAZON_S3]                     | [GOOGLE_CLOUD_STORAGE]                        | [AZURE_BLOB_STORAGE] |
| :-----: | :------ | :------------------------------ | :-------------------------------------------- | :------------------- |
|  [01]   | Read    | `s3:ListBucket`, `s3:GetObject` | `storage.objects.list`, `storage.objects.get` | `blobs/read`         |
|  [02]   | Write   | `s3:PutObject`                  | `storage.objects.create`                      | `blobs/write`        |
|  [03]   | Delete  | `s3:DeleteObject`               | `storage.objects.delete`                      | `blobs/delete`       |

Actions of Azure begin with `Microsoft.Storage/storageAccounts/blobServices/containers/`. Google Cloud Storage asks for the right to delete before it [replaces an object](https://docs.cloud.google.com/storage/docs/access-control/iam-json). There, `prepare_archive` needs it for `archive/<stanza>/archive.info` and `archive.info.copy`, and archiving for the `.history` files it repeats.

Logins for base backups can delete everything in `backup/<stanza>/`, and the right to write replaces WAL at S3 and Azure. Rights keep a stolen login away from other stanzas only. What it deletes and replaces has to stay in the bucket:
- On Amazon S3, turn on versioning with a default retention of Object Lock. `pgbackrest --repo-target-time` then reads the bucket as it was
- On Google Cloud Storage, [soft delete](https://docs.cloud.google.com/storage/docs/soft-delete) keeps deleted and replaced objects for up to 90 days
- On Azure, turn on versions with [soft delete](https://learn.microsoft.com/en-us/azure/storage/blobs/soft-delete-blob-overview)
- On Azure, leave permanent delete off
- Give neither login a right on versions or on the settings of the bucket
- Expired backups cost storage until their former versions leave. State a lifecycle rule for these
- At S3, state one for unfinished uploads too. pgBackRest leaves them behind when it is killed

### [02.5]-[RECOVERY_TO_AN_INSTANT]

From its [continuous archive](#024-continuous_archiving), a server can return to the minute before a mistake. `Target::resolve` finds the base backup and the timeline that lead there. It is a pure function, and only the `Recovery` it returns can start one. This function brings one database back:

```rust
use std::error::Error;
use std::path::Path;

use jiff::Timestamp;
use tokio::fs;
use zirbana_postgres::docker::{Instance, Restoration};
use zirbana_postgres::pgbackrest::{Archive, Archiving, Target};

async fn undo_a_drop(server: &Instance<'_>, archiving: &Archiving, before: Timestamp, saved: &Path) -> Result<(), Box<dyn Error>> {
    let target = Target::Instant { at: before, timeline: None };
    let recovery = target.resolve(&server.archive(&archiving.stanza, &Archive::default()).await?)?;
    let restoration = Restoration::of(server, "orders").await?;
    fs::write(saved, serde_json::to_vec(&(&restoration, &recovery))?).await?;
    let copies = server.stage_recovered(&[&restoration], archiving, &recovery, None).await?;
    copies.iter().flat_map(|copy| &copy.recovered).for_each(|end| println!("reached {end}"));
    restoration.install(server).await?;
    Ok(restoration.reopen(server).await?)
}
```

`stage_recovered` starts a second server from the archive, sends the rows of each database into a closed copy beside the one that serves, and removes that server. One replay serves every restoration you name. From there each is a [restoration](#021-restorations) like any other. Repeated on the saved values, it returns the copies it has and replays the archive for the others alone.

- `Target::Newest` takes everything the archive holds. `Target::Position` ends before the first change after a [position](#071-reads_after_writes)
- `Unrecoverable` names the instants of each timeline when a target lies outside of them, or on more than one. State the `timeline` then
- `RecoveryEnd` prints as a sentence for whoever decides: where replay ended, on which timeline, with which last transaction
- Its `reached` is `EndOfWal` when no transaction ended after the target. For a `Position`, that means the archive ends before it
- Any failure of the store ends the recovery with an error. It never passes for the end of the WAL
- When the base backup of a saved `Recovery` expired, another one that leads to the same target along the same timeline takes its place
- Unlogged tables are empty, sequences can be up to 32 ahead, and rows of a prepared transaction stay out
- Pass an `Archiving` whose login may only read, if you have one. Stanza, path and passphrase have to be the same

`Container::with_recovered` gives a closure of yours the recovered server, to look at it, to `verify` tables and indexes or to `dump` a database. That server publishes no port, archives nothing and runs neither scheduled jobs nor subscriptions. When the closure ends, fails or is canceled, the server goes with its folder. The next recovery on the volume removes what a killed program left.

- Name databases, and the files of all others stay empty. Without a name, all are there
- Each is the database with that name at the instant, whatever it was called before
- Its WAL is still that of the whole server
- On a Docker host without the volume of the server, everything stands in the container and goes with it

During such a recovery, the server goes on. These are the costs beside one of 500 GB:

| [INDEX] | [FILESYSTEM]                   | [FROM_ITS_DISK]   | [FROM_THE_STORE]                    | [SPACE]                 |
| :-----: | :----------------------------- | :---------------- | :---------------------------------- | :---------------------- |
|  [01]   | Clones files, as XFS and Btrfs | Present data once | Files changed since the backup, WAL | What changed since then |
|  [02]   | Any other                      | Nothing           | Base backup, WAL                    | Databases you recover   |

Recoveries end by themselves once nine tenths of the space that was free are taken, and remove their folder. So the server beside them never runs out of space for that reason. Enlarge the disk then, or recover on another Docker host. Servers with tablespaces are refused, as both would write into the same folder.

#### [02.5.1]-[SUCCESSORS]

`Successor` is a server recovered to an instant that takes the place of the one it came from, or of one that was lost. Save the value before the first call:

```rust
use std::error::Error;
use std::path::Path;

use tokio::fs;
use zirbana_postgres::docker::{Configuration, Instance, Successor};
use zirbana_postgres::pgbackrest::{LocalLock, Recovery};
use zirbana_postgres::roles::ValidLogins;

async fn replace(
    server: &Instance<'_>,
    recovery: Recovery,
    configuration: &Configuration,
    logins: &ValidLogins<'_>,
    lock: &LocalLock,
    saved: &Path,
) -> Result<String, Box<dyn Error>> {
    let successor = Successor::of(server, recovery).await?;
    fs::write(saved, serde_json::to_vec(&successor)?).await?;
    let recovered = successor.run(server, configuration, logins, lock).await?;
    println!("reached {}", recovered.end);
    recovered.logins.passwordless.iter().for_each(|login| println!("{login} needs a password"));
    Ok(successor.directory())
}
```

Use the returned folder as `Container::data_directory` from then on. No server starts on the former one again. `run` takes these steps, which are calls of their own on the same value:

| [INDEX] | [CALL]    | [EFFECT]                                                     | [ANSWER]          | [REPEATED]                      |
| :-----: | :-------- | :----------------------------------------------------------- | :---------------- | :------------------------------ |
|  [01]   | `stage`   | Recovers into a new folder, while the server goes on         | `RecoveryEnd`     | Goes on with the files it has   |
|  [02]   | `prepare` | Sets logins and settings there, then stops the server        | `RecoveredServer` | Does nothing                    |
|  [03]   | `install` | Starts the container on the new folder. There is no way back |                   | Applies the configuration again |
|  [04]   | `archive` | Archives the new timeline, with a full backup on it          |                   | Does what is left               |
|  [05]   | `forget`  | Removes the former data                                      |                   | Does nothing                    |
|  [06]   | `undo`    | Removes the folder, and starts the server `prepare` stopped  |                   | Does nothing                    |

Each step refuses where the one before it is missing, and `undo` once the successor serves.

`install` takes a closure that starts the container, such as `async |next| next.run(&configuration).await`. A program that makes its containers itself does that there.

Nothing serves from the end of `prepare`, when the server stops, until `install` returns. Before that, `prepare` has started the successor once, so what keeps it from starting is found while the server still runs.

- How far the successor came stands in a record on the volume. Each step reads it first, and settles an exchange of containers that was cut
- When the former server ran again after `prepare`, `install` refuses, and `prepare` stops it once more and archives what it wrote
- `Instance::successors` lists every successor on the volume with its `SuccessorProgress`, also one whose saved value is lost
- `with_recovered` reads the recovered data before it serves, and `with_former` what it replaced
- `prepare` leaves the successor with the [`ValidLogins`](#075-promotion) you pass
- Logins somebody made by hand keep the password they have on the former server
- `logins.passwordless` names those the former server does not know, or all of them when it gave no answer
- `logins.ended` names your own that were valid then and are not now
- `logins.withheld` names clients whose role did not exist then
- `postgresql.auto.conf`, `pg_hba.conf` and the other files of settings are those of the former server too, if it left them
- `prepare` refuses when the end of the WAL is on the disk of the former server alone, as after a crash, and starts that server again if it ran
- `UnarchivedWal::Abandon` goes on without it. What the archive accepts is sent there in both cases
- `prepare` also refuses when another server has begun the timeline of the successor meanwhile. `undo` it and recover again
- To see the former state again after `install`, recover to an instant on the former timeline
- Standbys of the former server cannot follow the successor. Make them again
- Logical replication slots are gone, unlogged tables are empty, and a prepared transaction of that instant holds its locks until you end it
- Subscriptions go on where their publisher stands, without the rows between

### [02.6]-[MISSING_EXTENSIONS]

Databases of a provider have extensions that your image can lack, such as `pg_cron`, `supabase_vault` and `aws_s3`. Archives and copies come without them as long as nothing in the database needs them:
- `Connection::dump` and `ServerCopy::sanitize` leave out what the image they are given lacks
- Restores and `rehearse` leave out what their server lacks
- Extensions that require a missing one go with it
- `Snapshot::excluded` names each with its version, and with the tables whose rows left with it, such as `cron.job` with the jobs of `pg_cron`
- `Admission::archive` is the archive as its server can hold it. `snapshot.excluded` there and `VerifiedRestore::excluded` name those of both
- Extensions left out of an archive stay away on every server, as their rows are not there

When an object of the database needs a missing extension, nothing is read or loaded. `PostgresError::Extensions` lists every such object: columns, defaults, indexes, constraints, functions, triggers, views, policies, types that hold one of the extension, and what stands in a schema the extension made.

PostgreSQL records no dependency for the text of a function. One that calls `cron.schedule` in its body comes along, and fails when somebody runs it.

`Connection::dump` archives a database of a provider for your own servers. It reads through a container of the image, takes roles along as `dump` does, and leaves the settings of the provider there.

## [03]-[DECLARED_SCHEMAS]

`schema::read` takes the `.sql` files at the top of a folder, which describe the whole schema. `Server::plan` runs them on a temporary server from the image in `Evaluation` and compares the result with the live database. It rehearses the difference on a copy without rows. `DatabasePlan::schema` holds the proposal, and `apply` [runs it](#034-runs).

| [INDEX] | [PROPOSAL]                | [STATES]                                                                                          |
| :-----: | :------------------------ | :------------------------------------------------------------------------------------------------ |
|  [01]   | `steps`                   | Statements in order, each with its `effects`. Renames open before the others and close after them |
|  [02]   | `effects()`               | What all steps block, and whether they scan, build, fill or rewrite how many bytes                |
|  [03]   | `space`                   | Disk that rewrites and fills need at most at one time, and tables with indexes to build           |
|  [04]   | `hazards`, `dispositions` | Losses, and what becomes of each object the files lack                                            |
|  [05]   | `compatibility`           | Which releases in `needed_versions` still work afterwards                                         |
|  [06]   | `has_changes()`           | Whether it runs a statement, or records files the database does not know                          |
|  [07]   | `partitions`              | Partitions that the run creates, with their statements                                            |
|  [08]   | `limitations`             | What a former name loses, and tables whose partitions take too many locks                         |
|  [09]   | `fired_triggers`          | Triggers of the app that fire for each row a run fills                                            |

Plans are refused when the copy or one of its steps fails, as nobody knows what they would block, and when a server of your own has less free disk than `space` needs. A plan you saved is measured again when you apply it. PostgreSQL cannot tell the size of an index before it is built, so leave room for those.

What the files lack is dropped, also when somebody made it by hand. For a loss of data, the plan is refused until `allowed_hazards` holds it, such as `Hazard { kind: HazardKind::DropColumn, path: "public.orders.fax".to_owned() }`. Without an entry in `Declaration::renames`, another name in a file gives a new, empty object and drops the old one. Releases that still run stay usable when `Declaration::needed_versions` holds the `Declaration::digest` of their files. For those in `Declaration::former_versions`, the database keeps no object and remembers only what they use, so that it can say later whether they still work.

Changing a stored generated column to an ordinary column keeps its values through PostgreSQL 19's [`DROP EXPRESSION`](https://www.postgresql.org/docs/19/sql-altertable.html#SQL-ALTERTABLE-DESC-DROP-EXPRESSION). A type change still requires `HazardKind::AlterColumnType`. Virtual columns have no stored values to keep.

When nothing declares a schema this time, as in the rollback of an app, pass `schema::Desired::Unchanged`. Tables stay as they are, and `reconcile` still brings settings, extensions and rights to what you declare. `Server::schema_compatibility` says beforehand which releases can work with these tables. A database that is gone is refused then, as nothing would fill it. Pass `Desired::Restored` if an archive brings its tables next, and it is created empty with all roles of a declared schema.

Files cannot write rows, or change grants or settings. Extensions and settings belong in the `Contents`. Publications, subscriptions, foreign tables, operators, casts, collations, text search objects and event triggers are refused in files, and those made by hand stay. A plan is refused when it takes away what one of them, or a view of another schema, depends on. [Declared schemas](../../../docs/design/postgresql.md#03-declarative_schema) explains losses, locks, the order of statements and what an interrupted change leaves.

### [03.1]-[TWO_DATABASES]

`Catalog::read` describes any database you can connect to, and `Catalog::changes` compares it with another, without a `Server` of this package. `needed` holds what each release still in service can name, as `Catalog::interface` returned it when that release was applied. `Interface` implements `Serialize` and `Deserialize`.

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::error::Error;

use sqlx::PgConnection;
use zirbana_postgres::schema::catalog::{Catalog, Interface, Scope};
use zirbana_postgres::schema::changes::{Changes, Retention};

async fn compare(live: &mut PgConnection, declared: &mut PgConnection, needed: &BTreeMap<String, Interface>) -> Result<Changes, Box<dyn Error>> {
    let (live, declared) = (Catalog::read(live, &Scope { .. }).await?, Catalog::read(declared, &Scope { .. }).await?);
    Ok(live.changes(&declared, &Retention { versions: needed, .. })?)
}
```

| [INDEX] | [FIELD]         | [HOLDS]                                                                                    |
| :-----: | :-------------- | :----------------------------------------------------------------------------------------- |
|  [01]   | `steps`         | Statements in order. Those of `Mode::Transaction` and `Mode::Build` run in one transaction |
|  [02]   | `hazards`       | Losses, by kind and object. `Changes::unapproved` returns those outside a set you allow    |
|  [03]   | `dispositions`  | What becomes of each object the second database lacks, and which versions keep it          |
|  [04]   | `compatibility` | What each version in `needed` meets afterwards                                             |

- Objects a version names stay with all they need. Constraints that would refuse a row of the new schema are dropped at once
- Differences that cannot be applied return a `Conflict` with the objects at fault
- After an interruption, compare again. `changes` starts from what the database holds and needs no approval that the first comparison did not name
- Before a rollback, ask `Interface::compatibility`. `Incompatible` has what prevents it
- `Compatible` lists in `widened` what the release can live with: values it did not declare, or a renamed sequence of a column
- `widened` also names each key, check or foreign key that is lost or refuses less
- `Scope::partitioned` names tables whose partitions another program makes and drops

### [03.2]-[SCHEMA_OF_A_LIBRARY]

`schema::installation` manages a schema your library keeps in the databases of its users. `SchemaObjects` holds its SQL. `install` creates it once, `is_current` checks it, `reconcile` updates or repairs it, and `plan` returns the statements either would run. A comment on the schema records what was installed, so tables the user adds there stay.

| [INDEX] | [PRIVILEGES]       | [EFFECT]                                                                |
| :-----: | :----------------- | :---------------------------------------------------------------------- |
|  [01]   | `Default`          | Rights follow the default privileges of the owner                       |
|  [02]   | `WithheldRoutines` | `PUBLIC` cannot call the routines                                       |
|  [03]   | `PublicRoutines`   | Everybody can call the routines, and the owner alone reaches the tables |
|  [04]   | `Owner`            | Owner alone reaches the schema                                          |

Rights are set in the transaction that creates the objects. A schema with wider grants counts as changed.

Programs that start at once wait for the one that installs. `lock_timeout` bounds each wait for a table in use, as queries queue behind that one.

### [03.3]-[RENAMES_AND_BACKFILLS]

`State::read` takes the catalog of a database with the `Records` of its releases. `State::due` says what this database needs so that former and new names work side by side, from the declared catalog, its `Renames` and the versions still needed. Run `Due::before`, then `State::changes` of a state you read again, then `Due::after`. After an interruption, `due` returns the steps that are left.

- `Records` are kept in the schema `schema_versions`. Install it with `versions::SCHEMA.reconcile`
- While you change a database, hold `versions::LOCK`
- `Records::settle` stores what a release can name once its schema is applied, and forgets releases you no longer need
- `Due::judgements` are statements for a copy of the schema, in a transaction you roll back
- PostgreSQL refuses a judgement when `up`, `down` or the defaults cannot serve both releases
- `Due::limitations` names what a release loses under a former name

`Backfill` runs a step of `Mode::Backfill`. It also fills any column of a large table under load, renamed or not:

```rust
use core::time::Duration;

use sqlx::PgConnection;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::backfill::Backfill;
use zirbana_postgres::schema::changes::Fill;
use zirbana_postgres::schema::versions;

async fn fill(connection: &mut PgConnection) -> Result<(), PostgresError> {
    versions::SCHEMA.reconcile(connection).await?;
    let columns = [Fill { column: "cents".to_owned(), expression: "amount * 100".to_owned() }];
    let mut backfill = Backfill::new("public.orders", &columns, Duration::from_secs(3));
    backfill.run(connection, Duration::from_mins(10), |batch| println!("{batch:?}")).await
}
```

Writes wait for a batch up to the time given to `new`. `run` goes on for as long as rows get filled. Once nothing has moved for the time given to it, `PostgresError::Filling` says what stood in the way last, and the next call goes on at the same position. The closure gets each `Batch`: the bytes of the table and its partitions that were read, or what the next one waits for, with the session behind it. `Backfill::advance` runs a single batch, and answers `None` once all rows are filled. Other columns or expressions for the same table begin at its first block. Columns of a rename that both releases write already stay as they are. Expressions read columns of their own row, give the same value each time, and name functions and types with their schema. Rows written meanwhile need a trigger that computes the column, as each pass ends at the size the table had when it began. [Backfills](../../../docs/design/postgresql.md#038-backfills) explains what moves rows and how they are found.

### [03.4]-[RUNS]

`Declaration::limits` bounds how long anybody waits for a change:

| [INDEX] | [LIMIT]        | [DEFAULT]  | [BOUNDS]                                                                            |
| :-----: | :------------- | :--------- | :---------------------------------------------------------------------------------- |
|  [01]   | `lock_timeout` | 3 seconds  | Whole transaction that changes definitions, and so the time a query waits behind it |
|  [02]   | `patience`     | 1 minute   | Time a whole run waits for sessions that hold a lock it needs                       |
|  [03]   | `standstill`   | 10 minutes | Time in which a backfill fills no row                                               |

Queries go on between attempts. Scans and rewrites have `lock_timeout` for each lock, then block their table for as long as they work. `effects()` names those before you apply them. Concurrent index builds, validations and new materialized views block nobody and wait without a limit.

- `PostgresError::SchemaApply` has the statement and its error, the sessions in the way as `blockers`, and the steps not done as `remaining`
- `PostgresError::Filling` ends a run whose backfill stood still for `standstill`, with what was in the way as `obstruction`
- Backfills that move take as long as they need
- After `Filling`, the next run goes on at the position of the backfill
- Steps that ended stay. Apply the same plan again or make another one: both go on at the step the database has reached
- After a change by somebody else, the plan is refused and nothing runs. A plan applied again after it ended changes nothing
- Both connections of a run need a session of their own. Give a pooled database the address of its server
- Index builds that fail leave no invalid index. Those whose session was killed leave one, which the next run drops

Without a `Server`, open a `schema::execution::Session` on a pair of connections to the database and pass it the steps of [your own comparison](#031-two_databases). It gives both the settings a run needs, whatever the database or the role state. `Session::run` has the same limits, attempts and errors:

```rust
#![feature(default_field_values)]

use sqlx::PgConnection;
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::changes::Changes;
use zirbana_postgres::schema::execution::{Event, Limits, Session};

async fn change(owner: &mut PgConnection, observer: &mut PgConnection, changes: &Changes) -> Result<(), PostgresError> {
    let session = Session::open(owner, observer, Limits { .. }, &|progress| match progress.event {
        Event::Started => println!("{} of {}: {}", progress.position, progress.total, progress.step),
        Event::Batch(batch) => println!("{batch:?}"),
        Event::Blocked(sessions) => sessions.iter().for_each(|session| println!("waits for {session}")),
        Event::Completed => (),
    });
    session.await?.run(&changes.steps).await
}
```

`Prepared::change_schema` reports each `Progress`. `Event::Blocked` has the sessions a statement waits for once half of `lock_timeout` is over, and again when others take their place.

Store the `Proposal` that somebody approves, and state it as `Review::Changes` in `Declaration::reviewed`. The next plan takes its steps from there and compares nothing. It holds the state of the database behind each step, so an interrupted run goes on where it stopped. Plans are refused once the files or the database differ from the review, or a release needs the database that would not work with it. Objects that an adoption left to somebody else can change in the meantime. `Review::Files` approves the files of a database that did not exist, and `Review::Unchanged` refuses every step.

## [04]-[EXISTING_DATABASES]

`Server::owner` marks every database and role the package makes. `DatabaseSpec::acquisition` decides about a database without your mark:

| [INDEX] | [ACQUISITION] | [EFFECT]                                                                          |
| :-----: | :------------ | :-------------------------------------------------------------------------------- |
|  [01]   | `Create`      | Refused. This is the default                                                      |
|  [02]   | `Adopt`       | Yours with all objects. Logins get new passwords, former owners lose their rights |
|  [03]   | `Contents`    | Schema, extensions and settings [follow your declaration](#041-one_login) alone   |
|  [04]   | `Read`        | Your logins get rights on the tables of that moment, nothing else changes         |
|  [05]   | `Retain`      | Nothing changes. Its logins count when connections are divided                    |

`Create`, `Adopt` and `Contents` hold what you declare inside the database. The others have no place for it.

State every active database and login in each call. List previously managed databases and roles in `ServerSpec::recorded`. Databases missing from `databases` keep their data and lose their logins. List any additional former login names in `ServerSpec::recorded_logins` so reconciliation can disable them even when no current database lists them. The default list is empty. `Server::drop_databases` deletes the databases of a `ServerSpec` with their roles and issued logins, and refuses one without your mark. It ends the sessions there. For those your administrator may not end, such as a superuser's, it waits up to `drain`.

For a server of a provider, state the login it gave you as `Server::administrator` and `Hosting::Managed`. Archives need an `Instance`. `Hosting::SelfHosted` is for a server whose superuser you are.

`Adopt` also takes a database over from another app of yours, with everything the former app made there:
- `former_owners` of the `DatabaseChange::Grant` in its plan names who loses objects and rights, before anything changes
- Roles with rights of their own on a table or schema keep them, and get `CONNECT` and `USAGE` where they had these through `PUBLIC` alone
- Everybody else who came in through `PUBLIC` stays outside
- Roles that already have one of your names become yours if they serve this database alone
- Superusers, and roles that own something or hold rights in another database, are refused as `Refusal::ForeignRole` with their `uses`
- At a provider, a database is refused as `Refusal::ForeignOwner` when the administrator cannot act for one of its owners
- Adoptions that were cut go on with the next run. The comment on the database holds its former owner until then
- What a superuser installed in one of `Server::reserved_schemas` stays with that superuser
- Objects that your files do not name stay. Plans list them as `Disposition::Excluded`, and none drops them until a folder has declared them once

### [04.1]-[ONE_LOGIN]

`Acquisition::Contents` changes a database of which you have one login alone. It needs Docker for the temporary server, and nothing on the server of the database. The login owns what it changes:

```rust
#![feature(default_field_values)]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZero;
use std::path::Path;

use zirbana_docker::ProjectClient;
use zirbana_postgres::databases::{Acquisition, Contents, UndeclaredSettings};
use zirbana_postgres::docker::Evaluation;
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::schema::{Declaration, Desired, read};
use zirbana_postgres::{Connection, DatabaseSpec, Hosting, PostgresError, Server, ServerSpec};
use zirbana_registry::PinnedImage;

async fn change(docker: &ProjectClient, image: &PinnedImage, login: Connection<'_>, folder: &Path) -> Result<(), PostgresError> {
    let (files, allowed_hazards, roles) = (read(folder).await?, BTreeSet::new(), RoleNames::single(login.user));
    let declaration = Declaration { files: &files, allowed_hazards: &allowed_hazards, .. };
    let schema = Some(Desired::Declared { declaration, evaluation: Evaluation { docker, image } });
    let acquisition = Acquisition::Contents(Contents { undeclared_settings: UndeclaredSettings::Keep, schema, .. });
    let orders = DatabaseSpec { name: login.database, roles: &roles, acquisition, .. };
    let server = Server { administrator: login, hosting: Hosting::Managed, owner: login.user, concurrency: NonZero::<usize>::MIN, .. };
    server.reconcile(&ServerSpec { databases: vec![orders], credentials: BTreeMap::from([(login.user, login.password)]), .. }).await
}
```

- `image` has the major version of the server. Extensions it lacks are left out, and named when the files need them
- `RoleNames::single` says that one login is writer, reader and owner. No role, right, comment or owner changes
- `DatabasePlan::preparation` has the statements for extensions and settings. They run first, in one transaction behind the lock of the schema
- `Server::apply` runs these and the steps of `DatabasePlan::schema`, and nothing else
- Plans name each object that belongs to another role, and refuse a standby
- Tables with `FORCE ROW LEVEL SECURITY` hide rows from their own owner. Plans that fill their columns need a login with `BYPASSRLS`
- Backfills see neither standbys nor the archive of such a server, so they do not wait for them

## [05]-[CONNECTIONS]

`Connection` holds what a program needs to reach a database: host, port, TLS, login and database name. The defaults are `postgres` on `127.0.0.1` without TLS. This function gives an app its URL and tries the login first:

```toml
[dependencies]
url = "2"
```

```rust
#![feature(default_field_values)]

use std::num::NonZero;

use secrecy::SecretString;
use url::Host;
use zirbana_postgres::connection::{Connection, Tls};

async fn url_of_an_app(authority: String, password: &SecretString) -> Result<String, Box<dyn std::error::Error>> {
    let (host, tls) = (Host::parse("orders.example.com")?, Tls::Authority(authority));
    let orders = Connection { host: &host, port: NonZero::new(25060).unwrap(), tls: &tls, user: "orders", password, database: "orders", .. };
    orders.with_session(async |_| Ok(())).await?;
    Ok(orders.url("/etc/ssl/orders.pem")?.into())
}
```

- `url` takes the path at which the app finds the certificate authority
- `Tls::Authority` is for an authority that signs more than one server
- With `Tls::Authority`, `verify-full` applies, so the certificate has to name the host or address you connect to
- `Tls::Server` is for an authority that signs this server alone, as Cloud SQL makes for each instance
- With `Tls::Server`, `verify-ca` applies, as that authority already proves which server answers
- `Tls::PublicRoots` is for a certificate of a public authority. `psql`, Psycopg and Postgres.js read `sslrootcert=system` in its URL
- `sqlx` takes `system` for a file name. Remove that parameter for it, and `verify-full` alone checks against public roots
- `options` are for `sqlx`, which checks the certificate against the text in `authority`. `psql` returns the command and its password variable
- Sessions are refused while `PGOPTIONS` or another variable is set that would change them
- Set `address` to connect somewhere else than `host`, such as to the local end of a tunnel. The certificate still has to be that of `host`
- `Pool::connection` turns a direct connection into the one through a [pooler](#051-poolers), or a pool that a provider named for a database and login
- `Pool::Shared` is a pooler at another address than the server, for programs that have none beside them
- Name the database by its `Access` there, as in `orders~tx`

### [05.1]-[POOLERS]

`pgbouncer::Pooler` is a PgBouncer beside the programs that use it, and `Container::pooler` names one on each machine. They connect to it on their own machine, and it holds the connections to the server. This function starts one for a server on the same Docker network:

```rust
#![feature(default_field_values)]

use std::num::NonZero;
use std::time::Duration;

use secrecy::SecretString;
use url::Host;
use zirbana_docker::ProjectClient;
use zirbana_postgres::Server;
use zirbana_postgres::docker::{Container, PoolerConfiguration};
use zirbana_postgres::installation::PORT;
use zirbana_postgres::pgbouncer::{PoolerLimits, Routes};
use zirbana_registry::PinnedImage;

async fn pool(server: &Server<'_>, docker: &ProjectClient, image: PinnedImage, console: &SecretString, limits: PoolerLimits) -> Result<(), Box<dyn std::error::Error>> {
    let pooler = Container { docker, name: "main", .. }.pooler(NonZero::new(6432).unwrap(), console);
    let logins = server.login_secrets(&["orders", "orders_read"]).await?;
    let routes = Routes::fixed(["orders"], &Host::parse("main")?, PORT);
    pooler.run(&PoolerConfiguration { logins, limits, routes, .. }, pooler.spec(image)?, Duration::from_secs(30)).await?;
    Ok(())
}
```

`connection::Access` writes the names each database has there. `current_database()` is `orders` behind all of them:

| [INDEX] | [NAME]      | [POOL_MODE] | [LEADS_TO]                  | [USE]                                                        |
| :-----: | :---------- | :---------- | :-------------------------- | :----------------------------------------------------------- |
|  [01]   | `orders`    | Session     | Writer                      | `LISTEN`, `SET`, advisory locks and other state of a session |
|  [02]   | `orders~tx` | Transaction | Writer                      | Queries and short transactions                               |
|  [03]   | `orders~ro` | Transaction | Standby, or else the writer | Code that must not write                                     |

- Database names have up to 58 bytes, without quotes and `~`
- Clients of `orders` keep a connection of the server from their first query until they leave. All others share connections between transactions
- `UserLimits::pool_size` limits the connections of transactions. Sessions are limited by `UserLimits::connections` alone, which counts both
- Connections nobody uses end after 10 seconds, those of `orders` soon after their client left
- `logins` are those of the programs on that machine and nobody else. `password` belongs to the console of PgBouncer alone
- Take secrets from `login_secrets`. PgBouncer checks its clients with the text PostgreSQL stores, and signs in with it too
- `PoolerConfiguration::tls` is how PgBouncer reaches the servers. Its clients come over `127.0.0.1` or the Docker network, without TLS
- For clients on other machines, state `client_tls`, which is the [`ServerTls`](#013-encrypted_connections) of a server
- PgBouncer cannot recognize the networks of its container by itself. Until `run` has read them, a new one admits its own host alone without TLS
- `Pooler::spec` describes the container. Change it before you pass it to `run`, as for labels or another address
- `Container::console_password` draws a password for a new PgBouncer, and reads that of one you have
- `Container::console` gives the password with the port of a PgBouncer that runs
- `run` leaves each database where a [router](#053-router) leads it, unless your routes have a later timeline
- `run` adds the databases the pooler lacks and drops those you leave out

Every operation can be repeated, also after an interruption. Each reads what the pooler does and changes what differs. Programs that change one pooler at the same time take turns, so no login or limit is lost:

| [INDEX] | [CALL]    | [EFFECT]                                                                                              |
| :-----: | :-------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | `run`     | Sets logins, limits and TLS as a whole. Logins it does not name lose their clients                    |
|  [02]   | `route`   | Leads each name where `Routes` says, and tells whether all sessions on former servers have ended      |
|  [03]   | `observe` | Reads limits, routes and logins                                                                       |
|  [04]   | `sample`  | Reads the pools: active and waiting clients, connections, the longest wait, and names that are paused |

`run` returns the ID of the container once nobody holds more connections than the new limits allow. State `renews_sessions` for a pooler that was left out of `Server::poolers` during a change, so that it replaces its sessions between transactions too.

To give each machine a pooler of its own, name all poolers in `Server::poolers`, each with its `consumers`. These are the programs on that machine, by the login they write with. A pooler takes a new login only where the one it stands for has limits, so machines without that program leave it out. Without `consumers`, a pooler serves every login, and keeps the limits of those your specification does not name.

### [05.2]-[CHANGE_OF_SERVER]

`Routes` is one value: where each name leads and whether its requests go on. To restart a server, drain it before and open it after. Clients of `orders~tx` notice a pause:

```rust
use std::time::Duration;

use zirbana_postgres::docker::{Configuration, Instance};
use zirbana_postgres::pgbouncer::{Pooler, Routes, Traffic};
use zirbana_postgres::PostgresError;

async fn restart(server: &Instance<'_>, configuration: &Configuration, pooler: &Pooler<'_>, routes: &Routes) -> Result<(), PostgresError> {
    let patience = Duration::from_secs(30);
    let is_drained = pooler.route(&routes.clone().with_traffic(Traffic::Draining), patience).await?;
    println!("{}", if is_drained { "nobody is cut off" } else { "transactions longer than 30 seconds are cut off" });
    server.run(configuration).await?;
    pooler.route(routes, patience).await?;
    Ok(())
}
```

- `Traffic::Draining` lets running transactions finish, ends sessions of `orders` between transactions and lets new requests wait
- `Traffic::Paused` lets new requests wait and leaves open sessions alone, as for a server that may come back
- Requests wait up to 120 seconds. Clients of a session that ended get an error and connect again
- PgBouncer refuses requests at once after a connection to the server failed, unless the name is paused. So pause before a server stops
- `route` pauses a name while it changes its server, so no request meets a server that is gone
- `Routes::timeline` guards against an old value
- Where the pooler follows a timeline, `route` refuses routes without one, or with a lower one of the same cluster
- After the last standby left, no router leads any more. Pass the timeline of the server to `route` then

### [05.3]-[ROUTER]

`Router` leads the pooler of its machine to the server that writes, and readers to its [standbys](#077-members). It keeps one connection to each member and reads it once a second, five times a second while nobody writes:

```rust
use std::collections::BTreeMap;
use std::time::Duration;

use secrecy::SecretString;
use zirbana_postgres::PostgresError;
use zirbana_postgres::connection::Tls;
use zirbana_postgres::docker::{MemberAddress, Router};
use zirbana_postgres::pgbouncer::Pooler;
use zirbana_postgres::replication::{MemberName, Timeline};

async fn lead(pooler: &Pooler<'_>, timeline: Timeline, members: BTreeMap<MemberName, MemberAddress>, password: SecretString, tls: Tls) -> Result<(), PostgresError> {
    let databases = BTreeMap::from([("orders".to_owned(), Some(Duration::from_secs(10)))]);
    let router = Router { timeline, members, databases, user: "router".to_owned(), password, tls };
    let Err(unusable) = router.run(pooler, |turn| match turn {
        Ok(turn) => println!("{:?}, silent: {:?}", turn.routing.writers(), turn.silent.keys()),
        Err(lost) => println!("the pooler is away: {lost}"),
    })
    .await;
    Err(unusable)
}
```

- `timeline` has the system identifier of the cluster and the number of the last promotion you recorded, which is 1 before the first
- `Router` never follows a server on a lower timeline, also when that one alone answers
- When `Pooler::route` or `Pooler::run` leads the pooler to a later timeline, the router leaves those routes alone and goes on from that timeline
- `run` ends when you drop it, and the pooler stays as it is
- Its next `run` waits until every member has answered or failed, then goes on from there. It opens names left paused once somebody writes
- `databases` has the greatest age of a standby that readers of each database accept. With `None`, `orders~ro` leads to the writer
- `MemberAddress::distance` prefers one standby over another, such as the one on the same machine
- While no server writes, requests of `orders` and `orders~tx` wait, and standbys serve `orders~ro` as long as their age allows
- Servers without standbys are the only member of their router. All requests wait while such a server restarts, and go on once it writes again
- After a promotion, a standby serves readers only once it has replayed what the new writer had when it opened, its [logins](#075-promotion) among it
- While more than one server writes on a timeline, all requests wait, as nobody can tell which data is right
- `Router` hears at once when a server closes its connection, and connects again before it takes the server for gone
- It notices a server that vanishes without a word within 3 seconds
- On a machine that is cut off with a former writer, requests still go there. Only the [fence](#074-election) of the election stops that writer
- Once that machine is back, its router finds the later timeline and leads requests to the new writer
- `Server::issue_service_login` makes its login with `Service::Routing`, which reads statistics and nothing else
- Neither the log nor `pg_stat_statements` shows the queries of that login
- `Router` is a serializable value with its password in it. Store it like one

For a planned switchover, `Server::with_poolers_drained` on the writer asks all routers to drain their poolers, also those you cannot reach, and runs your closure when they are done or your limit is over. Stop the writer in the closure and promote the standby. If the closure returns without a stop, the routers open their poolers again.

Your closure gets an `Undrained`. `routers` has the addresses of those that have not let go, and `transactions` counts what is open past the poolers. A router that has not asked for 3 seconds is named and not waited for.

Programs notice a change of the writer like this:

| [INDEX] | [NAME]      | [PLANNED]                                             | [WRITER_DIES]                                                   |
| :-----: | :---------- | :---------------------------------------------------- | :-------------------------------------------------------------- |
|  [01]   | `orders`    | Sessions end between transactions. Connecting waits   | Sessions end. Connecting waits for the new writer               |
|  [02]   | `orders~tx` | Requests wait. Transactions beyond your limit are cut | Open transactions fail, and requests until the name is paused   |
|  [03]   | `orders~ro` | Nothing, unless it leads to the writer                | Standbys answer as long as their age allows. Then requests wait |

- Once the router has paused `orders~tx`, its requests wait for the new writer
- Any `COMMIT` or single statement that fails while its answer is due may have taken effect. Ask the new writer before you repeat it
- When the machine of the writer vanishes, open transactions learn of it after 10 seconds
- Waiting ends after 120 seconds with the error `query_wait_timeout`

### [05.4]-[SHARED_CONNECTIONS]

`ConnectionLimits::divide` gives each login of a `ServerSpec` its part of `max_connections`, and `ConnectionLimits::pooler` what the PgBouncer of one machine gets of it. `ServerPlan::limits` holds the first of them:

```rust
use std::collections::{BTreeMap, BTreeSet};

use zirbana_postgres::databases::Subject;
use zirbana_postgres::pgbouncer::Pooler;
use zirbana_postgres::{PostgresError, Server, ServerPlan};

async fn share(server: &Server<'_>, plan: &ServerPlan<'_>, [web, edge]: [Pooler<'_>; 2]) -> BTreeMap<Subject, PostgresError> {
    let [orders, all] = [BTreeSet::from(["orders"]), BTreeSet::from(["orders", "reports"])];
    let poolers = [Pooler { consumers: Some(&orders), ..web }, Pooler { consumers: Some(&all), ..edge }];
    Server { poolers: &poolers, ..*server }.apply(plan).await
}
```

- `consumers` names the programs that may run on each machine, by the login they write with. Nothing is divided again when their copies move
- `Demand::replicas` and `surge` count the copies that run at once, wherever they stand
- `Demand::poolers` counts the machines that may have one. It is `0` where programs connect without a pooler of yours
- Without a pooler, each copy has a session of its reader too
- Each copy has one session
- Connections for transactions count for as many machines as can have a copy at once, and for one more that copies have just left
- Every pooler may open the sessions of all copies, as they can all come to its machine. The role of the login limits them together
- `apply` lowers the limits of the poolers, waits until those connections are closed, changes the roles and raises limits last
- When a pooler does not take its lower limits, roles keep the connections they have, and everything else goes on. The next run lowers both
- What is left goes to transactions, by the copies of each login
- `ServerSpec::other_sessions` are those of nobody it names: one per router, one per other member that asks, and those of a backup
- `ConnectionLimits::copies` is the number of copies the server has sessions for, by the login they write with, so a scheduler can keep to it
- `unserved` tells at which copy the sessions run out, and `required` the least `max_connections` that serves all

Roles reach their limit when copies leave more than one machine at once, or a copy opens more than one session. PostgreSQL then refuses the next connection. Requests wait where their pool has another one, and fail at once with `too many connections for role` where it has none. Connections on a machine without copies end within 10 seconds, and those of a machine that vanished within 11.

## [06]-[TEST_DATABASES]

`Server::copy` makes the databases of a `ServerSpec` from templates, each with its own owner, writer and reader. The first copy of a declaration builds its template through `reconcile`. PostgreSQL clones the files for all others, so many tests can each have a database with every table. This function reads the types of a query from one:

```rust
#![feature(default_field_values)]

use secrecy::SecretString;
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::statements::{Descriptions, describe};
use zirbana_postgres::{Connection, DatabaseSpec, PostgresError, Server, ServerSpec};

async fn types_of_a_query(server: &Server<'_>, password: &SecretString) -> Result<Descriptions, PostgresError> {
    let roles = RoleNames::derived("orders_test");
    let databases = vec![DatabaseSpec { name: "orders_test", roles: &roles, .. }];
    let copies = ServerSpec { databases, credentials: roles.iter().map(|role| (role, password)).collect(), .. };
    server.copy(&copies).await?;
    let login = Connection { user: &roles.writer, password, database: "orders_test", ..server.administrator };
    let statements = [("clock".to_owned(), "SELECT now() AS at".to_owned())];
    let described = login.with_session(async |connection| describe(connection, statements).await).await;
    let dropped = server.drop_databases(&copies).await;
    let descriptions = described?;
    dropped.map(|()| descriptions)
}
```

`Configuration::storage` says what a server on Docker keeps:

| [INDEX] | [STORAGE]  | [KEEPS]                                                                                         |
| :-----: | :--------- | :---------------------------------------------------------------------------------------------- |
|  [01]   | `Durable`  | Everything it committed, on a volume. This is the default                                       |
|  [02]   | `Unsynced` | What it committed while its container exists, also after a kill. Losing the machine can lose it |
|  [03]   | `Memory`   | Everything until the container stops. Its files are in memory                                   |

`Unsynced` suits tests of a restart, and `Memory` all others. Killed test processes leave their databases or server behind. Set an `Owner` on the `Project` and hold `Docker::reaper` for its scope, and Docker removes the server when the process is gone.

### [06.1]-[STATEMENT_DESCRIPTION]

`describe` returns the types of the parameters and columns of statements without running them, on a connection of the login that will run them. Each statement is a pair of its name and its SQL. After one that PostgreSQL rejects, `describe` goes on, and `Descriptions::rejections` has its name, line, column and error. A failure of the session ends the call and names the statement at which it happened. Set `statement_timeout` and `lock_timeout` on the connection to bound each statement.

Arrays, domains, enumerations, composites and ranges are cases of `Type` with what each refers to. `numeric` has precision and scale where a column, a domain or a cast declares them. `Type::is_nullable` tells whether a value of the type can be null, which a domain can refuse, for parameters and the elements of arrays. `Type::base` is the type below every domain.

`Column::is_nullable` is `false` only where no row can hold a null. PostgreSQL records in the analyzed statement which outer joins and grouping sets can null a column, so `o.id` of `orders o LEFT JOIN customers c` stays required and `c.name` does not.

- Table columns are required if they declare `NOT NULL`, also through subqueries, recursive queries, `MERGE` and `RETURNING`
- Columns of a `UNION` are required if both of its sides require them
- Constants, `count`, row numbers, ranks, `EXISTS`, `IS NULL`, `IS DISTINCT FROM`, arrays and rows are required
- Casts and collations keep what holds for their value. `CASE` needs a required value in every branch, `coalesce`, `greatest` and `least` in one
- Columns of views and foreign tables are nullable, as PostgreSQL enforces no `NOT NULL` there
- `coalesce` over a `NOT NULL` column of a foreign table is nullable, as PostgreSQL 19 drops the arguments after that column
- Results of other functions and of operators are nullable
- `describe` reads each analyzed statement from a temporary function. It rolls back what each one did, also in a transaction you opened
- Without the right to create one, in a read-only transaction, on a standby and for commands such as `SHOW`, every column is nullable

## [07]-[REPLICATION]

`replication` works over ordinary connections on servers that stream to each other, wherever they run. On Docker, [members](#077-members) also make, start and rejoin such servers.

PostgreSQL writes each change to its write-ahead log (WAL) before it acknowledges a commit. A standby is another server that receives this log, flushes it to its own disk and replays the changes. It answers queries and takes no writes. When the writer is lost, one standby is promoted and writes from then on.

| [INDEX] | [WORD]   | [MEANING]                                                                                                    |
| :-----: | :------- | :----------------------------------------------------------------------------------------------------------- |
|  [01]   | LSN      | Position in the WAL, such as `0/05012A40`. It grows with every change                                        |
|  [02]   | Timeline | Number that rises with each promotion. The same LSN on another timeline can be another change                |
|  [03]   | Fork     | LSN at which a timeline began. WAL of the former timeline behind it is missing on all who follow the new one |
|  [04]   | Member   | One of the servers, writer or standby, under a name of its own                                               |
|  [05]   | Voter    | Standby whose flush can count before the writer acknowledges a commit                                        |
|  [06]   | Fence    | Whatever keeps a former writer from writing again: its power cut, its server stopped, its network taken away |

### [07.1]-[READS_AFTER_WRITES]

Standbys answer from the past. To see a write of your own there, call `install` once on the writer, take its position after the commit and wait for it on the standby:

```rust
use std::error::Error;
use std::time::Duration;

use sqlx::PgConnection;
use zirbana_postgres::replication::{Isolation, Position};

async fn orders_after_a_write(writer: &mut PgConnection, standby: &mut PgConnection) -> Result<i64, Box<dyn Error>> {
    sqlx::query("INSERT INTO orders DEFAULT VALUES").execute(&mut *writer).await?;
    let position = Position::current(writer).await?;
    let count = "SELECT count(*) FROM orders";
    match position.wait(standby, Isolation::ReadCommitted, Duration::from_millis(200)).await {
        Ok(mut transaction) => Ok(sqlx::query_scalar(count).fetch_one(&mut *transaction).await?),
        Err(_) => Ok(sqlx::query_scalar(count).fetch_one(writer).await?),
    }
}
```

- `Position` is text such as `7431804457120934401-2-0/05012A40`: system identifier, timeline and LSN
- Positions fit a cookie, a header or the payload of a job
- `wait` returns the read-only transaction it ran in. Read through that one, as a pooler can give the next transaction to another server
- `Unreached` says why this server cannot answer: it did not replay the write in time, belongs to another cluster or timeline, or failed
- `install` puts the functions that both calls use into the schema `wal_positions` of a database
- After an update, repeat `install` as the superuser. On a server of your own, `reconcile` does so for its databases
- Any login may call `wal_positions.current()` and `wal_positions.is_reached(position)`, from any language. Archives leave that schema out
- On the writer itself, `wait` returns at once, so a program needs no second path where no standby exists
- PostgreSQL compares LSNs without their timeline. `wait` compares both, so a write that a failover lost is never taken for present

### [07.2]-[PACE_AND_ARCHIVE]

`is_followed` tells a program that writes much, such as a backfill, whether to go on after a position. Every connected standby has replayed it, no slot of an absent standby keeps WAL from before it, and the archiver has stored each complete segment in front of it. After a failed attempt of the archiver, the answer is `false` until it succeeds again.

`archived_through` is the time until which the archive has everything, also from former writers whose WAL this server archives. Once everything is archived, that is now, also on a server that has been idle for days. An open transaction or a commit after the last checkpoint can hold the answer back until the next checkpoint. When PostgreSQL has forgotten its last archived segment, the answer can be early by up to `archive_timeout`, and never late. Without an archiver there is no such time.

[`Archive::problems`](#024-continuous_archiving) lists the gaps of an archive. `archive_again` tells the archiver to send the WAL of its line from a position on once more, as far as the server still has it. It reloads the configuration, which wakes the archiver at once. PostgreSQL keeps that WAL and repeats the attempt until the store takes it. pgBackRest skips a segment that is stored with the same contents.

`is_followed`, `archived_through` and `archive_again` need a connection to the writer. `archive_again` takes a superuser, and the others the rights of `pg_monitor`.

### [07.3]-[QUORUM]

Each member streams under its name as `application_name`, and has it as `primary_slot_name` too. A `Policy` names the standbys that vote for a writer and how many of them flush a commit before the writer acknowledges it. `Policy::synchronous_standby_names` is the setting for that writer. Give every member the setting it needs as a writer from the start, so a promoted one acknowledges nothing alone.

`Policy::enforce` changes the policy of a running writer and returns the `Quorum` that then holds:

```rust
use std::collections::BTreeSet;
use std::time::Duration;

use sqlx::PgConnection;
use zirbana_postgres::PostgresError;
use zirbana_postgres::replication::{MemberName, Policy, Quorum};

async fn one_of(voters: BTreeSet<MemberName>, recorded: Option<&Quorum>, writer: &mut PgConnection) -> Result<Quorum, Box<dyn std::error::Error>> {
    let configure = async |names: &str| {
        println!("write synchronous_standby_names = '{names}' and reload");
        Ok::<_, PostgresError>(())
    };
    let record = async |quorum: &Quorum| {
        println!("save {quorum:?}");
        Ok(())
    };
    Ok(Policy::new(voters, 1)?.enforce(recorded, writer, Duration::from_secs(30), configure, record).await?)
}
```

- `record` saves what an election may rely on. It gets a weaker quorum before `configure` runs, and a stronger one once PostgreSQL keeps to it
- After a reload, PostgreSQL still acknowledges commits alone for a moment. `enforce` waits until the standbys have flushed all of them
- When `enforce` fails, the last recorded quorum still holds. Repeat it with that one
- When the writer runs with a weaker setting than was recorded, `enforce` first records that nothing is known, then proves the quorum again
- After a promotion the former quorum says nothing. Pass it on, and `enforce` starts again for the new timeline
- One caller at a time can change the quorum, and another one is refused. Connect all to the same database, as the lock holds within one
- Logins, limits, grants and settings that this library writes do not wait for a standby, so an absent one blocks none of them
- After a failover, write logins, limits, grants and settings again
- Everything else waits like an app, such as a retired login, a dropped role or a restored database that takes its place

Some commits can be on a single voter. Before a copy replaces its data, save the quorum that does without it:

```rust
use zirbana_postgres::PostgresError;
use zirbana_postgres::replication::{MemberName, Nonvoter, Quorum};

fn replace(member: MemberName, recorded: Option<Quorum>) -> Result<(), PostgresError> {
    let recorded = recorded.map(|quorum| quorum.without(&member));
    println!("save {recorded:?}");
    let nonvoter = Nonvoter::new(member, recorded.as_ref())?;
    println!("make {} again", nonvoter.member());
    Ok(())
}
```

- `Quorum::without` needs no answer from the writer, whose setting stays as it is
- `Nonvoter` exists only while the saved quorum does not rely on that member. Another process can read it from a file
- Once the member streams again, `enforce` proves the whole quorum anew
- Let no copy in the making stream under the name of a voter, as PostgreSQL would count it as one. `join` copies without a name

### [07.4]-[ELECTION]

After the writer is lost, `Election::hold` finds the standby that lacks the least, or says why nobody can take over:

```rust
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::time::Duration;

use sqlx::PgConnection;
use zirbana_postgres::PostgresError;
use zirbana_postgres::replication::{Election, Fence, Former, Member, MemberName, Promotion};
use zirbana_postgres::statistics::Sample;

struct PoweredOff<'operator> {
    member: &'operator MemberName,
}

impl Fence for PoweredOff<'_> {
    fn member(&self) -> &MemberName { self.member }
}

async fn fail_over(
    lost: &MemberName,
    former: Former<'_>,
    standbys: &mut BTreeMap<MemberName, PgConnection>,
    restore_logins: impl AsyncFnOnce(&MemberName) -> Result<BTreeSet<String>, PostgresError>,
) -> Result<Promotion, Box<dyn Error>> {
    let (fence, minute) = (PoweredOff { member: lost }, Duration::from_secs(60));
    let ask = async || {
        let mut answers = BTreeMap::new();
        for (name, connection) in standbys.iter_mut() {
            answers.insert(name.clone(), Member::observe(connection).await);
        }
        answers
    };
    let election = Election::hold(&fence, former, 0, minute, ask).await?;
    println!("{} takes over and loses {}", election.member(), election.loss());
    let connection = standbys.get_mut(election.member()).ok_or("no connection to the elected member")?;
    let (promotion, ended) = election.promote(&fence, connection, minute, async |promotion: &Promotion| restore_logins(&promotion.member).await).await?;
    println!("{} writes, and {ended:?} can no longer sign in", promotion.member);
    Ok(promotion)
}
```

1. Make sure that the former writer can no longer write, for example by cutting its power
2. `hold` asks each standby, at least once, until it has read all its WAL or your time is over. Whoever has not read it neither votes nor wins
3. Whoever holds the most WAL wins, if that loses no more bytes than the limit, which is `0` here
4. `promote` makes it the writer, then runs your closure before any router opens its pooler

`Fence` is a type of yours that stands for the proof of step 1 and names the member it holds. Each call borrows it, and nothing stores it. Answers from before the fence would be worthless, as the writer could have acknowledged another commit since.

`Former` holds what you recorded of the lost writer while it ran:

| [INDEX] | [FIELD]     | [SOURCE]                                                                                                                 |
| :-----: | :---------- | :----------------------------------------------------------------------------------------------------------------------- |
|  [01]   | `last`      | `Member::last_positions` of an earlier observation of the writer or a standby. `LastPosition::latest` picks the best     |
|  [02]   | `quorum`    | What `Policy::enforce` recorded last                                                                                     |
|  [03]   | `ancestors` | `Member::ancestors` of the writer. A standby that has yet to follow its timeline can take over only if its fork is known |

For a writer that was shut down, `LastPosition::of_shutdown` takes the final position from the output of `LC_ALL=C pg_controldata`. It refuses one that crashed. On Docker, `ReplicatedServer::shutdown_checkpoint` reads it from the stopped server. `Member::observe` needs a superuser, or a login that `Server::issue_service_login` made with `Service::Replication`.

`Election::loss` says what is missing on the elected member:

| [INDEX] | [LOSS]    | [KNOWN_FROM]                                                                                       |
| :-----: | :-------- | :------------------------------------------------------------------------------------------------- |
|  [01]   | `Nothing` | Enough voters to know every acknowledged commit, or the last position of a writer that was stopped |
|  [02]   | `Exactly` | Same sources, where the elected member lacks a part                                                |
|  [03]   | `AtLeast` | Last position somebody saw. What the writer wrote afterwards is unknown                            |

With a limit of 0, only `Nothing` is allowed, so a silent writer without a quorum is never replaced. With a higher limit, the bytes missing up to the last known position count. A voter counts once it stands on the timeline of the lost writer. After a session with `synchronous_commit = local`, commits can be lost that no quorum knows of.

| [INDEX] | [ERROR]       | [MEANING]                                                              | [NEXT]                                       |
| :-----: | :------------ | :--------------------------------------------------------------------- | :------------------------------------------- |
|  [01]   | `NoCandidate` | Each member has its `Objection`, such as a paused replay or a loss     | Remove the reason, or allow the loss         |
|  [02]   | `Writing`     | Another member can write, and no fence holds it                        | Fence it too                                 |
|  [03]   | `Superseded`  | Somebody promoted a member that did not answer, and it may still write | Fence that one and elect its successor       |
|  [04]   | `Promoted`    | Somebody promoted a member that lacks more than the limit allows       | Allow the loss to go on with it, or fence it |
|  [05]   | `Outdated`    | Elected member moved before its promotion                              | Elect again                                  |
|  [06]   | `Held`        | Writing [member](#0771-starting) or another election holds a member    | Look at who writes                           |

`ElectionError::is_transient` says whether a repeat can succeed by itself, such as when a member did not answer or still reads its log. `began` in `Superseded` is where the timeline of the promoted member began. Once a writer that holds members is dead, its hold ends within `silence`.

### [07.5]-[PROMOTION]

- Save the `Election` before you promote. After an interruption, prove the fence again and call `promote` with the saved one
- `promote` goes on with a promotion that has begun, also by hand. It runs your closure again and returns the same `Promotion`
- Connect to the database `postgres`. `promote` holds the elected member there until your closure is over, so no last writer starts meanwhile
- From its first moment as the writer until then, [routers](#051-poolers) read `Activity::Leaving` there and keep their poolers closed
- Poolers open whatever the closure returns, so try again inside it
- Inside the closure, do not call `with_poolers_drained` on the new writer, as it would wait for `promote`
- When your program dies in the closure, its session ends and the poolers open. Repeat the promotion to run the closure again
- Allow more time than the end of the recovery takes. Past it, `promote` fails, and poolers open once the member writes
- `promote` releases every advisory lock of its session when it returns. After you drop its future, repeat it on the same connection or close that one
- Members that never heard of the last timeline begin the one after it, so timelines never share a number
- `promote` refuses a server that names itself differently in `primary_slot_name`, as the address of a member can lead to another one
- `Promotion::end` is the fork. WAL of the former writer behind it is on no other member
- Once `promote` returns, the server takes writes. Its checkpoint follows by itself
- `pg_promote` needs a superuser
- When a promotion breaks off for good, `ReplicatedServer::turn` lets that member replay again. A pause that somebody else made stays

Commits that were lost can have issued a login or ended one. In the closure, leave the new writer with exactly the logins your records call valid:

```rust
#![feature(default_field_values)]

use std::collections::BTreeSet;

use secrecy::SecretString;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::Instance;
use zirbana_postgres::roles::{ClientLogin, Login, ValidLogins};

async fn restore_logins(writer: &Instance<'_>, administrator: Login<'_>, app: &SecretString, guest: &SecretString) -> Result<BTreeSet<String>, PostgresError> {
    let valid = ValidLogins {
        administrator,
        roles: vec![Login { user: "orders", password: app }],
        clients: vec![ClientLogin { login: Login { user: "reports", password: guest }, principal: "orders_viewer".into(), acts_as_principal: false }],
        ..
    };
    writer.restore_logins(&valid).await
}
```

- `restore_logins` works inside the container, so it needs none of the logins the server still knows
- `roles` sign in themselves
- Clients with `acts_as_principal` assume their principal, like [`ServerSpec::issued`](#011-issued_logins), also when that role no longer signs in
- All other clients inherit the rights of their principal alone, like `ServerSpec::clients`
- `services` are the logins of members and routers
- During a rotation, state the former login of a `Service` beside the next, as members change theirs one after the other
- Logins of your own that are in no field end at once, with their open transactions, so nobody waits for them. Logins somebody made by hand stay
- Sessions of `roles` and `clients` whose password changes end too, as they signed in with a former one
- `roles` the server does not know were lost with their databases
- Lost roles and clients without their principal are left out, and named in the error once all others are back
- After such an error, reconcile the lost databases, then repeat the call
- One transaction holds all changes and waits for no standby, so repeat the call after an interruption
- New clients of another program have no limit on their connections until the next `reconcile`

On Docker, `Instance::promote` does both. It takes the saved election, your fence and the valid logins:
- It signs in as `administrator`, or as `former_administrator` where the standby has not heard of the change of its password yet
- `Promoted::promotion` stands although `Promoted::logins` is an error, as the server writes by then
- `promote` repeats a failed attempt at the logins once. When `Promoted::logins` is still an error, call `restore_logins` again

### [07.6]-[ROUTES]

`Routing` decides from the readings of all members where a router sends writes and reads. It holds no connection:

```rust
use std::collections::BTreeMap;
use std::time::Duration;

use zirbana_postgres::replication::{Activity, BootTime, MemberName, Reading, Routing};

fn route(routing: Routing, readings: BTreeMap<MemberName, Reading>, near: &MemberName) -> Routing {
    let routing = routing.observe(readings);
    if let [(writer, Activity::Writing)] = routing.writers()[..] {
        let reader = routing.reader(Duration::from_secs(10), BootTime::now(), |name| name != near).unwrap_or(writer);
        println!("writes to {writer}, reads to {reader}");
    }
    routing
}
```

- `Reading::observe` asks one member, with a login that has the rights of `pg_read_all_stats`. It notes the time before it asks
- Leave a silent member out of the map
- Readings are left out that come from another cluster or name another member than the one you asked for
- `Routing` never returns to a timeline lower than one it has seen. Save `Routing::timeline`, and start from it after a restart
- Start a new router with the timeline of the last promotion you recorded. From number `0`, it follows a former writer if that one answers first
- With more than one name in `writers`, all of these servers write on the same timeline. Send none of them anything
- Standbys are as old as the time since the writer passed their position, on your clock. While no writer answers, they all grow older
- `BootTime` goes on while the machine sleeps, which `Instant` does not on Linux. A standby is not young again because the router slept
- `reader` picks among the standbys below an age you accept, and prefers the least distance. It picks none while more than one server writes

### [07.7]-[MEMBERS]

On Docker, the `Membership` in its `Configuration` joins a server to others. It names the server, where the others answer, and the login all of them use for replication:

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::error::Error;
use std::time::Duration;

use zirbana_docker::ProjectClient;
use zirbana_postgres::PostgresError;
use zirbana_postgres::connection::Tls;
use zirbana_postgres::docker::{Configuration, Instance, ReplicatedServer, Turn};
use zirbana_postgres::replication::{Address, MemberName, Membership, Nonvoter, Policy};
use zirbana_postgres::roles::{Login, Service, ServiceLogin};

fn membership(name: MemberName, others: BTreeMap<MemberName, Address>, Login { user, password }: Login<'_>, authority: String) -> Membership {
    let (user, password) = (user.to_owned(), password.clone());
    Membership { name, others, user, password, tls: Tls::Authority(authority), policy: Policy::default(), .. }
}

async fn add_standby(docker: &ProjectClient, writer: &Instance<'_>, standby: &Instance<'_>, configuration: Configuration, membership: Membership) -> Result<(), Box<dyn Error>> {
    let login = Login { user: &membership.user, password: &membership.password };
    writer.issue_service_login(ServiceLogin { service: Service::Replication, login }).await?;
    let server = ReplicatedServer::new(&standby.container(), membership.clone());
    if let Some(Turn::Empty) = standby.run(&Configuration { membership: Some(membership), ..configuration }).await? {
        let nonvoter = Nonvoter::new(server.membership.name.clone(), None)?;
        server.join(docker, &nonvoter, Duration::from_secs(600), async |_, _| Ok::<_, PostgresError>(())).await?;
    }
    Ok(())
}

async fn attend(docker: &ProjectClient, server: &ReplicatedServer, nonvoter: Option<&Nonvoter>) {
    server
        .attend(docker, Duration::from_secs(5), nonvoter, async |turn| match turn {
            Ok(turn) => println!("{} {turn}", server.name),
            Err(failure) => eprintln!("{failure}"),
        })
        .await
}
```

- `run` makes the container of a new standby, and `join` its data. That comes from a base backup of the writer's timeline, else from the writer
- For a server without `others`, `run` starts a new cluster on an empty volume, unless you state `Server::system`
- `run` refuses to restart a writer while another member is silent, as the writer would wait for that one afterwards
- Docker never starts a member by itself. Run `attend` in a process on each machine. Dropping it leaves the server running
- With a [`Nonvoter`](#073-quorum), `attend` copies the data of a member that has none, or that lacks changes nobody else has any more
- `ReplicatedServer` serializes with the password of its login, so that such a process can read it from a file
- `Turn` prints what the server does. `Turn::is_settled` tells when it writes or streams, and `Turn::lacks_data` when only a new copy helps
- State the same settings for all members, so that a promotion alone needs no restart
- Settings need no restart at the value they have, but one that leaves the file does
- `MemberName::unused` derives a name from that of a machine, and adds a number if another member has it
- Standbys stream from whoever writes. After a promotion they change over without being told
- Other machines have to reach each `Address`, and so does the container. `run` publishes the port on `127.0.0.1` alone
- Addresses at which a member with another name answers count as silent
- `Membership::policy` holds the standbys that vote for this server while it writes. [`Policy::enforce`](#073-quorum) says when to change it
- Members are asked from the machine of the `ProjectClient` you pass, so `join` and `run` work from a computer that reaches this machine alone
- `Membership::silence` is how long a connection may stay without an answer. A silent standby or client delays no stop and no promotion for longer

Members trust their list of `others`:
- Elect only who stands in `others` of every former writer. One that comes back would not ask the new writer otherwise, and write too
- Name a new standby in `others` once it has its data. A last writer waits for each name, also for one that never existed

Members have these settings in a file beside the configuration of the server, and `postgresql.auto.conf` stays free of them. The names `primary_conninfo`, `primary_slot_name`, `recovery_target_timeline`, `restore_command` and `synchronous_standby_names` are reserved in `Configuration::settings`.

#### [07.7.1]-[STARTING]

`ReplicatedServer::turn` is one round of `attend`. It observes the server, asks the others and judges what follows. `Verdict` says so with its reason, and `Verdict::mode` how the server runs then:

| [INDEX] | [MODE]      | [SERVER]                                           | [NEXT]                                                              |
| :-----: | :---------- | :------------------------------------------------- | :------------------------------------------------------------------ |
|  [01]   | `Following` | Standby. It starts whatever the others say         | Its promotion                                                       |
|  [02]   | `Waiting`   | Last writer after a restart, open for reads alone  | Writes once all others have answered, none writes and none is ahead |
|  [03]   | `Writing`   | Writer                                             | Stops once another member stands on a later timeline or writes too  |
|  [04]   | `Diverged`  | Has commits that others lack, open for reads alone | [`join`](#0772-rejoining), or its [election](#074-election)         |

- Last writers go on with their timeline, so a recorded [quorum](#073-quorum) survives a power cut. Only elections begin a new one
- `Verdict::Undecided` is that of a server nobody is ahead of. It has the `Objection` to each member that is silent or can still move
- Last writers wait until no such `Objection` is left
- While a member writes, `attend` holds a lock at all others. `Election::promote` needs the same one, so whoever comes second waits
- That lock ends with its session, also when the program or the machine dies
- Members that will never return hold it back too. Leave them out of `Membership::others` of all that remain, or elect a writer
- When your records say that nobody was elected, one `turn` with a `Membership` without the silent members lets the writer go on
- When a last writer is `Verdict::Behind` a standby, its disk was set back to an earlier state. Elect that standby
- `Turn::Started` has the reason why the server ended before, such as a full disk
- `Turn::Busy` means that another program changes the data of this member. Programs can call `run`, `turn` and `join` at the same time
- Keep the `WriterLocks` you pass to `turn` for the next one

Streaming standbys also prepare a later failover:
- Each keeps a slot for every other member. After a promotion the others lack no WAL, and a former writer is rewound without an archive
- Slot `unarchived_wal` keeps what the archive of the writer lacks
- Once the standby writes, its next `turn` has its archiver send that WAL and drops the slot
- Slots keep WAL up to half of what the disk has left for it, so neither an absent member nor a silent archive fills the disk of a standby
- Allow a slot for each other member and one more in `max_replication_slots`, which is 10 by default
- `Server::release_wal` drops the slot of a member that has left for good. Call it at each of the others
- Each saves the last position it hears from the writer, so `Member::last_positions` still has it after a restart of the standby
- PostgreSQL dates that position anew whenever it restarts its receiver
- Until the writer answers again, the position has the time of its last commit on the standby instead
- `Member::silence` tells how long a standby has not heard its writer, by its own clock, and zero while it streams and hears it
- Behind a proxy, PostgreSQL can wait without a limit on a connection its writer has closed
- `turn` ends a connection that was silent for twice `Membership::silence`, and PostgreSQL opens another
- Silence alone proves no failure, as a standby can break off by itself
- Sessions of retired and dropped logins end, as replay alone leaves them open. Open transactions get 30 seconds

Behind a writer, a standby is `Turn::Streaming` or `Turn::CatchingUp`. `Turn::Outdated` means that the writer and the archive both lack what it needs next. Call `join` for it. An invalidated slot is made again when the writer or the archive still has that WAL.

Change `user` and `password` of a `Membership` only once every member has replayed the new login. Members that refuse a login count as silent, and a last writer waits for them.

`DataDirectory::judge` holds this rule for programs that run their servers without Docker. State the end of the WAL a stopped writer has, such as `pg_waldump --stats` prints, and not its last checkpoint.

#### [07.7.2]-[REJOINING]

`join` brings a member back to following, whatever its volume holds. A former writer can have commits that no other member has, so it asks you first:

```rust
use std::error::Error;
use std::time::Duration;

use zirbana_docker::ProjectClient;
use zirbana_postgres::docker::{Divergence, Joined, OfflineServer, ReplicatedServer};
use zirbana_postgres::replication::Nonvoter;

async fn rejoin(docker: &ProjectClient, former: &ReplicatedServer, nonvoter: Nonvoter) -> Result<(), Box<dyn Error>> {
    let report = async |divergence: &Divergence, server: OfflineServer<'_>| {
        for commit in &divergence.commits {
            println!("{} changed {:?}", commit.at, commit.tables);
        }
        let orders = server.read::<serde_json::Value>("shop", "SELECT to_json(orders) FROM orders WHERE created > now() - interval '1 hour'").await?;
        println!("orders of the last hour: {orders:?}");
        Ok::<_, Box<dyn Error>>(())
    };
    match former.join(docker, &nonvoter, Duration::from_secs(600), report).await? {
        Joined::Following => println!("it followed already"),
        Joined::Copied(origin) => println!("copied from {origin:?}"),
        Joined::Rewound(()) => println!("rewound"),
        Joined::Replaced { reason, .. } => println!("copied, as it could not be rewound: {reason}"),
    }
    Ok(())
}
```

- While the closure runs, the former writer runs apart from the network and open for reads alone. Its error leaves everything as it is
- Save what you need of the report inside the closure. Once it returns, the commits listed are gone from this server
- `Commit::tables` includes tables made after the divergence
- `Commit::unnamed_files` counts files whose table was dropped or rewritten since
- `Divergence::fork` is the last position both had. Without one, no commits are listed
- [`Nonvoter`](#073-quorum) proves that no quorum relies on the data to be replaced
- Without a connection to the writer, `join` fails and the data stays. When the rewind itself is impossible, the data is copied
- Copies are made beside the old data, so a standby answers meanwhile. Without room for both, the old data goes first
- After an interruption, the next `turn` completes a copy that had begun to replace the data, and starts the server with it
- Standbys whose recovery does not end within the given time are copied again

### [07.8]-[LIMITS_OF_STANDBYS]

PostgreSQL refuses to start a standby whose `max_connections`, `max_locks_per_transaction`, `max_prepared_transactions`, `max_wal_senders` or `max_worker_processes` is lower than its writer had when it wrote the WAL to replay. The control file of the standby says how much that is, and `turn` starts the server with no less, whatever its `Configuration` states.

- Raise a limit on the standbys first, one after the other, and then on the writer
- Standbys below what their log asks for pause their replay
- `turn` then restarts such a standby, also when the writer is gone, so an election can choose it
- Lower a limit with `run` on all members. This restarts the writer alone, and `SettingChanges::after_replay` names what a standby still has to lower
- Once `Standby::replayed` is past the writer's restart, stop the container of that standby. The next `turn` starts it with the lower limit
- Stop one standby after the other, as each restart ends its sessions and can hold up commits that wait for it
- Lowering a limit restarts each member once. When other settings of the start change as well, each standby restarts twice
- Standbys promoted before that keep the higher limit until their next restart

## [08]-[MAINTENANCE]

`Server::maintain` does for one database what autovacuum leaves undone. Call it at any interval. It reads what is due from the database itself, so a call after an interruption goes on where the last one stopped.

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;

use zirbana_postgres::installation::{Fraction, QualifiedName};
use zirbana_postgres::maintenance::{Policy, Repacking};
use zirbana_postgres::partitions::Partitioning;
use zirbana_postgres::{PostgresError, Server};

async fn maintain(server: &Server<'_>, partitions: &BTreeMap<QualifiedName, Partitioning>, free_bytes: Option<u64>) -> Result<(), PostgresError> {
    let repacking = Repacking { unused_space: Fraction::HALF, free_bytes };
    let policy = Policy { partitions, repacking: Some(repacking), .. };
    let report = server.maintain("orders", &policy, async |_, _| true).await?;
    report.done.iter().for_each(|step| println!("{step}"));
    report.left.iter().for_each(|remainder| eprintln!("{remainder}"));
    Ok(())
}
```

1. Create the partitions that each table in `partitions` needs next
2. Detach partitions past `keep`, refresh the materialized views that read their table, and drop them
3. Analyze partitioned tables whose partitions have newer statistics
4. With `repacking`, rewrite tables whose unused space is above `unused_space` and at least one WAL segment, also those in `Server::reserved_schemas`

Your closure, the last argument, sees every step beforehand, with the report so far. Return `false` to leave a step for a later call, for example a `Repack` outside a maintenance window. No step waits for a lock longer than `lock_timeout`. What was due and not done is in `report.left`, and the other steps go on. `Remainder::is_transient` tells what ends by itself, such as a long query, from what somebody has to change. `Remainder::Obstructed` names what keeps a table or view from its step, such as a view without a unique index, and steps that need the failed or obstructed one wait with it.

Steps 2 to 4 hold an advisory lock of the database, which a change of its schema takes as well. When somebody waits for that lock, the call cancels its present step within about a second and ends, with `Remainder::Locked` in the report. Partitions are created before the lock and beside it.

`Server::advance` takes the same arguments and does what cannot wait for the next `maintain`, so call it as often as a table fills its partitions. It does step 1, then goes on with the [backfills](#034-runs) a change of the schema left open, under the same lock and with the same courtesy. It reports `Action::Fill` for each table it worked on, and nothing where all rows are filled. The next change closes them.

`Partitioning` reads `{ "every": "1 month", "keep": "12 months" }` for a time and `{ "every": 1000000 }` for a number. Times take whole hours, days and weeks or whole months and years, in UTC. The table states the range of one column of type `timestamptz`, `timestamp`, `date`, `uuid` (version 7), `smallint`, `int` or `bigint`. [Partitions](../../../docs/design/postgresql.md#036-partitions) explains their bounds and what blocks a retirement.

- State `free_bytes` in `Repacking` for a server outside a container. In one, the call measures it before each rewrite
- While the free space is unknown, no table is rewritten
- Repacking needs the extension `pgstattuple`, which the call installs in the schema `schema_versions`
- `report.left` says when the server does not offer that extension
- Repeatable reads that began before a table was repacked see it as empty. Run no dump beside a call that repacks
- Without the rights of a superuser, the administrator takes the role of the owner of the database for these steps
- `Server::repack` rewrites one table, on request in the order of an index
- `Server::outdated_indexes` lists indexes to rebuild after an update of their extension
- Reports name each table that autovacuum left above twice its threshold

## [09]-[LOSSES_AND_LIMITS]

- Without its volume, a server starts empty. To refuse that in `run`, store the number from `docker::identity` and state it as `Server::system`
- Standbys share the major version of their writer. Members with tablespaces outside the data directory are not supported
- Extensions such as `pg_cron` load at the start of the server. Pass `parameters` of `Installation::requested` as `Configuration::settings`

On Docker, call `Instance::issue_administrator` with a new login to let both administrators connect. Move clients, then call `Instance::retire_administrator` as the successor. Until then, state the former login as `Configuration::former_administrator`, so that containers made again accept both. Retiring any administrator also clears the password of the built-in `postgres`, unless `postgres` is the successor. The role stays for local work. `Container::administrator` reads the present login from the container.

On managed servers that let you set the administrator password, call `Server::change_password` to change it without changing the login name. After a lost reply, retry with the same password.
