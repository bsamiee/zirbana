# [POSTGRESQL]

`zirbana-postgres` runs PostgreSQL 19 with PgBouncer in Docker and brings databases, roles, extensions, settings and tables to what you declare. It archives a database, proves that the archive restores, and puts a restored copy into service. On a server that somebody else runs, it manages databases, roles and extensions.

```toml
[dependencies]
secrecy = "0.10"
tokio = { version = "1", features = ["fs"] }
zirbana-docker = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
zirbana-postgres = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["docker"] }
zirbana-registry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>" }
```

Feature `docker` adds servers in containers, archives, declared schemas and test databases. Feature `opentelemetry` turns samples of a server into metrics. Feature `client`, on by default, holds sessions with a server. Without it, `installation` and `hazards` still state names, ports, libraries and the kinds of loss a schema change can bring. Feature `schema` adds the JSON Schema of those kinds. The package needs a nightly Rust toolchain, and a server of a provider needs PostgreSQL 17 or later.

Call `statistics::DatabaseSample::observe` through the `Sample` trait with a connection to a hosted or self-hosted database. It reads that database's connections, activity counters, size and statistics reset time. `ServerSample` reads cluster-wide statistics from PostgreSQL 19.

## [01]-[SERVER_ON_DOCKER]

This example starts a server, applies a schema, archives the database and rehearses the restore before switching to the restored copy.

```rust
#![feature(default_field_values)]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZero;
use std::path::Path;

use secrecy::SecretString;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, Host, Project};
use zirbana_postgres::docker::{Configuration, Container, rehearse};
use zirbana_postgres::installation::{POOLER_PORT, PORT, RoleNames};
use zirbana_postgres::schema::{Declaration, read};
use zirbana_postgres::{DatabaseSpec, Endpoints, Server, ServerSpec};
use zirbana_registry::PinnedImage;

async fn operate(image: &str, password: &SecretString, logins: [&SecretString; 3], folder: &Path, archive: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let (project, image) = (Project::new(Namespace::new("example"), "shop"), PinnedImage::parse(image)?);
    let container = Some(Container { docker: &docker, project: &project, name: "main" });
    let endpoints = Endpoints { server: PORT, pooler: Some(POOLER_PORT), password, container, .. };
    let server = Server { endpoints, owner: "platform", concurrency: NonZero::new(4).unwrap(), .. };
    server.run(&Configuration { image, memory: NonZero::new(8 << 30), .. }).await?;

    let (roles, files, allowed_hazards) = (RoleNames::derived("orders"), read(folder).await?, BTreeSet::new());
    let credentials = [&roles.writer, &roles.reader, &roles.owner].into_iter().cloned().zip(logins).collect::<BTreeMap<_, _>>();
    let (extensions, settings) = (BTreeMap::new(), BTreeMap::new());
    let schema = Declaration { files: &files, allowed_hazards: &allowed_hazards, .. };
    let orders = DatabaseSpec { name: "orders", roles: &roles, extensions: &extensions, settings: &settings, schema: Some(schema.into()), replicas: 2, .. };
    server.reconcile(&ServerSpec { databases: &[orders], logins: &[], recorded: &[], .. }, &credentials).await?;

    let snapshot = server.dump("orders", &mut tokio::fs::File::create(archive).await?).await?;
    rehearse(&docker, &project.namespace, &snapshot.image, &snapshot, tokio::fs::File::open(archive).await?).await?;
    server.recover(tokio::fs::File::open(archive).await?, "orders_recovered").await?;
    server.switch("orders_recovered", "orders", "orders_before").await?;
    Ok(())
}
```

- `image` names an image by digest that holds PostgreSQL 19 and PgBouncer, such as `ghcr.io/bsamiee/zirbana-postgres:19@sha256:…`
- `logins` are passwords you draw and store for each login. The app signs in as `orders`, through the pooler on port 6432
- `replicas` counts the running copies of your app, by which connections are divided
- `memory` sizes the caches of PostgreSQL. It does not limit the container

`run` and `reconcile` can be repeated, also after an interruption, and do what is left. Ports listen on `127.0.0.1` of the Docker host without TLS.

`issue_login` gives a replacement login the principal's role, connection limit and session defaults. Call `configure_login` after changing those defaults. It removes other role memberships, direct database grants and obsolete settings from that login. PgBouncer reconnects sessions that used the former settings.

Pass each `(principal, issued_name, password)` to `Server::issued_logins` to inspect replacements separately from their principals. The result is keyed by issued name and omits missing logins. `RoleState::MembershipMismatch` means the login lacks a direct grant to inherit and assume its principal without administering it.

To preview the changes that `reconcile` would make, call `Server::observe` and `Server::plan` before `Server::apply`. `Server::needs_restart` says whether `run` would restart the server, which ends every session.

`Server::pooler_capacity` returns the file descriptor budget of a configured Docker pooler without opening its console. When observing only the database endpoint, use that budget for `LiveState::open_files` before dividing connections.

## [02]-[RECOVERY]

`dump` writes one database into a tar archive while clients go on writing. Store the returned `Snapshot` beside it. `rehearse` restores the archive in a server without network and compares it, so call it for each archive you count on.

`archived_database` reads the required `ArchiveReader`, source database size in bytes, inventory and database comment from the archive. The directory archive needs `pg_restore` with Zstandard and statistics support. Recovery requires at least the PostgreSQL major version recorded at capture. Archives without a reader declaration cannot be opened.

Set `Server::system` to the destination cluster's identifier to bind observation, reconciliation, capture, recovery, database removal and login rotation to that cluster. An explicit recovery identity must also match the destination. The archive can come from a different cluster.

For other SQL work, `Server::with_cluster(database, target, run)` runs the callback on the session that matched both `Server::system` and the optional `target`. With neither identifier supplied it opens an ordinary administrator session.

`recover` builds a copy beside the live database. It compares row counts and available content fingerprints before naming the copy. A noncycling sequence can be ahead of the archive in its direction of travel. The comparison excludes extension-owned sequences. Read `VerifiedRestore::changed` for differences in extensions, their supplied rows, materialized views and subscriptions. Compare `archived_database` with `Server::inventory` to review the proposed changes.

`switch` exchanges the names of the copy and the live database in one transaction and ends their sessions. Writes since the archive are in the former database alone, here `orders_before`. Copy those you need, then drop it yourself.

For a resumable exchange, record the identity from `recovery_identity` before calling `stage_recovery`. The provisional database receives that OID at creation. The prepared copy carries the supplied marker and stays closed to application logins. Use `discard_staged_recovery` to dismiss an interrupted staging attempt using the same identity and marker.

Use `admit_exchange` to find attachments that prevent a swap. `restore_connections` changes access to the database of a given OID. `replace` exchanges the names and keeps the former database offline. `discard_recovery` removes the specified copy by name and OID.

- Archives hold the roles of the database without their passwords. `reconcile` sets them again
- Copies need disk space for a second database

## [03]-[DECLARED_SCHEMAS]

`schema::read` takes the `.sql` files at the top of a folder, which describe the whole schema. `reconcile` runs them on a temporary server, compares the result with the live database and changes what differs.

After a statement fails, `PostgresError::SchemaApply` retains the statement and its error. For a declared schema, `remaining` holds the changes a fresh catalog comparison found or the reason the comparison failed. Earlier transactions and concurrent index operations can already have taken effect.

What the files lack is dropped, also when somebody made it by hand. For a loss of data, `reconcile` refuses until `allowed_hazards` holds its kind, such as `HazardKind::DropColumn`. Renaming a table or a column in a file gives a new, empty one and drops the old one.

Changing a stored generated column to an ordinary column keeps its values through PostgreSQL 19's [`DROP EXPRESSION`](https://www.postgresql.org/docs/19/sql-altertable.html#SQL-ALTERTABLE-DESC-DROP-EXPRESSION). A type change still requires `HazardKind::AlterColumnType`. Virtual columns have no stored values to keep.

For an app rollback, pass `schema::Desired::Applied` with the release's declaration digest. The server compares that digest and the live catalog with the last successful application. A missing catalog fingerprint or a changed definition prevents rollback. This choice leaves the SQL folder alone. The server still reconciles settings and extensions from `DatabaseSpec`.

Files cannot write rows, or change grants or settings. Extensions and settings belong in the `DatabaseSpec`. Publications, subscriptions, foreign tables, operators, casts, collations, text search objects and event triggers are refused in files, and those made by hand stay. [Declared schemas](../../../docs/design/postgresql.md#03-declarative_schema) explains losses, locks, the order of statements and what an interrupted change leaves.

## [04]-[EXISTING_DATABASES]

`Server::owner` marks every database and role the package makes. `DatabaseSpec::acquisition` decides about a database without your mark:

| [INDEX] | [ACQUISITION] | [EFFECT]                                                                          |
| :-----: | :------------ | :-------------------------------------------------------------------------------- |
|  [01]   | `Create`      | Refused. This is the default                                                      |
|  [02]   | `Adopt`       | Yours with all objects. Logins get new passwords, former owners lose their rights |
|  [03]   | `Read`        | Your logins get rights on the tables of that moment, nothing else changes         |

State every active database and login in each call. List previously managed databases and roles in `ServerSpec::recorded`. Databases missing from `databases` keep their data and lose their logins. List any additional former login names in `ServerSpec::recorded_logins` so reconciliation can disable them even when no current database lists them. The default list is empty. `Server::drop_database` deletes a database with its roles and refuses it without your mark.

For a server of a provider, state its host, port and administrator in `Endpoints`, with `superuser: false` and without `pooler` and `container`. The default is no TLS, so pass the certificate authority as `Tls::Verified`. Archives and declared schemas are refused there.

## [05]-[TEST_DATABASES]

`Fixture::lease` returns an empty database on a server in Docker, or one with the tables of `FixtureDatabase::schema`. This function reads the types of a query from it:

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::path::Path;

use zirbana_docker::{Docker, Project};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{Configuration, Fixture, FixtureDatabase, Isolation};
use zirbana_postgres::statements::Description;
use zirbana_registry::PinnedImage;

async fn types_of_a_query(docker: &Docker, project: &Project, image: &PinnedImage, lock: &Path) -> Result<Vec<(String, Description)>, PostgresError> {
    let orders = FixtureDatabase { name: "orders", .. };
    let mut fixture = Fixture::lease(docker, project, &Configuration { image: image.clone(), .. }, &orders, Isolation::Shared { lock }).await?;
    let queries = BTreeMap::from([("clock".to_owned(), "SELECT now() AS at".to_owned())]);
    let described = fixture.describe(queries).await;
    let released = fixture.release().await;
    let descriptions = described?;
    released.map(|()| descriptions)
}
```

| [INDEX] | [ISOLATION] | [SERVER]                                                                                  |
| :-----: | :---------- | :---------------------------------------------------------------------------------------- |
|  [01]   | `Shared`    | One in memory for all leases of its lock file, with a database for each. It stays running |
|  [02]   | `Exclusive` | Your own in memory, removed on release                                                    |
|  [03]   | `Durable`   | Your own on a volume with `fsync` on. Both are removed on release                         |

Tests of a restart take `Durable`. `Fixture::stop` ends the server as an orderly shutdown does, `Fixture::crash` kills it, and `Fixture::start` brings it back with what was committed. Read `Fixture::ports` again after `start`, as Docker assigns others. `crash` ends a process and not the machine, so it proves nothing about a lost power supply.

Killed processes leave their database, or their server and volume, behind. Set an `Owner` on the `Project` and hold `Docker::reaper` for its scope, and Docker removes them when the process is gone.

### [05.1]-[STATEMENT_DESCRIPTION]

`describe` returns the types of parameters and columns of a statement without running it. A column counts as nullable unless its table declares `NOT NULL` and the statement cannot add a null. To describe statements in a database of your own, call `statements::describe` as the login that will run them.

## [06]-[LOSSES_AND_LIMITS]

- Without its volume, a server starts empty. To refuse that in `run`, store the number from `docker::identity` and state it as `Server::system`
- Archives hold one moment each. Nothing restores to a time between them, and nothing replicates or fails over
- Extensions such as `pg_cron` load at the start of the server. Pass `parameters` of `Installation::requested` as `Configuration::settings`

On Docker, call `Server::issue_administrator` with a new login to let both administrators connect through PostgreSQL and PgBouncer. Move clients, then call `Server::retire_administrator` as the successor. Retiring the built-in `postgres` administrator clears its password and keeps the role for local work. After retirement, `Container::administrator` can recover the current login from the primary even when the pooler is absent.

On managed servers that let you set the administrator password, call `Server::change_password` to change it without changing the login name. After a lost reply, retry with the same password.
