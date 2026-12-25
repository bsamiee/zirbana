# [POSTGRESQL]

`zirbana-postgres` runs PostgreSQL 19 with PgBouncer in Docker and brings databases, roles, extensions, settings and tables to what you declare. It archives a database, proves that the archive restores, and puts a restored copy into service. On a server that somebody else runs, it manages databases, roles and extensions.

```toml
[dependencies]
secrecy = "0.10"
tokio = { version = "1", features = ["fs"] }
zirbana-docker = "0.0.0"
zirbana-postgres = { version = "0.0.0", features = ["docker"] }
zirbana-registry = "0.0.0"
```

Feature `docker` adds servers in containers, archives, declared schemas and test databases. Feature `opentelemetry` turns samples of a server into metrics. Feature `client`, on by default, holds sessions with a server. Without it, `installation`, `pgbouncer` and `hazards` still state names, ports, limits, libraries and the kinds of loss a schema change can bring. Feature `schema` adds the JSON Schema of those kinds. The package needs a nightly Rust toolchain, and a server of a provider needs PostgreSQL 17 or later.

## [01]-[SERVER_ON_DOCKER]

Start a server, declare a database with its tables, archive it, prove that the archive restores, and put a restored copy into service:

```rust
#![feature(default_field_values)]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZero;
use std::path::Path;

use secrecy::SecretString;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, Host, Project};
use zirbana_postgres::docker::{Configuration, Container, rehearse};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::schema::{Declaration, read};
use zirbana_postgres::{DatabaseSpec, Endpoints, Server, ServerSpec};
use zirbana_registry::PinnedImage;

async fn operate(image: &str, password: &SecretString, logins: [&SecretString; 3], folder: &Path, archive: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let (project, image) = (Project::new(Namespace::new("example"), "shop"), PinnedImage::parse(image)?);
    let container = Some(Container { docker: &docker, project: &project, name: "main" });
    let endpoints = Endpoints { server: NonZero::new(5432).unwrap(), pooler: NonZero::new(6432), password, container, .. };
    let server = Server { endpoints, owner: "platform", concurrency: NonZero::new(4).unwrap(), .. };
    server.run(&Configuration { image: &image, memory: NonZero::new(8 << 30), .. }).await?;

    let (roles, files, allowed_hazards) = (RoleNames::derived("orders"), read(folder).await?, BTreeSet::new());
    let credentials = [&roles.writer, &roles.reader, &roles.owner].into_iter().cloned().zip(logins).collect::<BTreeMap<_, _>>();
    let (extensions, settings) = (BTreeMap::new(), BTreeMap::new());
    let schema = Declaration { files: &files, allowed_hazards: &allowed_hazards, .. };
    let orders = DatabaseSpec { name: "orders", roles: &roles, extensions: &extensions, settings: &settings, schema: Some(schema.into()), replicas: 2, .. };
    server.reconcile(&ServerSpec { databases: &[orders], logins: &[], recorded: &[] }, &credentials).await?;

    let snapshot = server.dump("orders", &mut tokio::fs::File::create(archive).await?).await?;
    rehearse(&docker, &project.namespace, &snapshot.image, &snapshot, tokio::fs::File::open(archive).await?).await?;
    server.recover(tokio::fs::File::open(archive).await?, "orders_recovered").await?;
    server.switch("orders_recovered", "orders", "orders_before").await?;
    Ok(())
}
```

- `image` names an image by digest that holds PostgreSQL 19 and PgBouncer, such as `ghcr.io/bsamiee/zirbana-postgres:19`
- `logins` are passwords you draw and store, for `orders`, `orders_read` and `orders_owner`. The app signs in as `orders`, through the pooler on port 6432
- `replicas` counts the running copies of your app, by which connections are divided
- `memory` sizes the caches of PostgreSQL. It does not limit the container

`run` and `reconcile` can be repeated, also after an interruption, and do what is left. Ports listen on `127.0.0.1` of the Docker host without TLS.

Show changes before they happen: `reconcile` is `observe`, `plan` and `apply`, which you can call one by one. `Server::needs_restart` says whether `run` would restart the server, which ends every session.

## [02]-[RECOVERY]

`dump` writes one database into a tar archive while clients go on writing. Store the returned `Snapshot` beside it. `rehearse` restores the archive in a server without network and compares it, so call it for each archive you count on.

`recover` builds a copy beside the live database, on any server of this package. The copy gets its name once row counts and sequences match the archive, so a database of that name is complete. After an interruption, call `recover` again.

`switch` exchanges the names of the copy and the live database in one transaction and ends their sessions. Writes since the archive are in the former database alone, here `orders_before`. Copy those you need, then drop it yourself.

- Archives hold the roles of the database without their passwords. `reconcile` sets them again
- Copies need disk space for a second database. If you give up, drop `recovering <name>`

## [03]-[DECLARED_SCHEMAS]

`schema::read` takes the `.sql` files at the top of a folder, which describe the whole schema. `reconcile` runs them on a temporary server, compares the result with the live database and changes what differs.

What the files lack is dropped, also when somebody made it by hand. For a loss of data, `reconcile` refuses until `allowed_hazards` holds its kind, such as `HazardKind::DropColumn`. Renaming a table or a column in a file gives a new, empty one and drops the old one.

Files cannot write rows, or change grants or settings. Extensions and settings belong in the `DatabaseSpec`. Publications, subscriptions, foreign tables, operators, casts, collations, text search objects and event triggers are refused in files, and those made by hand stay. [Declared schemas](../../../docs/design/postgresql.md#03-declarative_schema) explains losses, locks, the order of statements and what an interrupted change leaves.

## [04]-[EXISTING_DATABASES]

`Server::owner` marks every database and role the package makes. `DatabaseSpec::acquisition` decides about a database without your mark:

| [INDEX] | [ACQUISITION] | [EFFECT]                                                                          |
| :-----: | :------------ | :-------------------------------------------------------------------------------- |
|  [01]   | `Create`      | Refused. This is the default                                                      |
|  [02]   | `Adopt`       | Yours with all objects. Logins get new passwords, former owners lose their rights |
|  [03]   | `Read`        | Your logins get rights on the tables of that moment, nothing else changes         |

State everything you manage in each call. Your logins lose access to databases that `databases`, `logins` and `recorded` do not name for them, and rights that somebody gave them by hand. List databases you managed before in `ServerSpec::recorded`. Those missing from `databases` keep their data and lose their logins. `Server::drop_database` deletes one with its roles, and refuses it without your mark.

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
    let mut fixture = Fixture::lease(docker, project, &Configuration { image, .. }, &orders, Isolation::Shared { lock }).await?;
    let queries = BTreeMap::from([("clock".to_owned(), "SELECT now() AS at".to_owned())]);
    let described = fixture.describe(queries).await;
    fixture.release().await?;
    described
}
```

| [INDEX] | [ISOLATION] | [SERVER]                                                                                  |
| :-----: | :---------- | :---------------------------------------------------------------------------------------- |
|  [01]   | `Shared`    | One in memory for all leases of its lock file, with a database for each. It stays running |
|  [02]   | `Exclusive` | Your own in memory, removed on release                                                    |
|  [03]   | `Durable`   | Your own on a volume with `fsync` on. Both are removed on release                         |

Tests of a restart take `Durable`. `Fixture::stop` ends the server as an orderly shutdown does, `Fixture::crash` kills it, and `Fixture::start` brings it back with what was committed. Read `Fixture::ports` again after `start`, as Docker assigns others. `crash` ends a process and not the machine, so it proves nothing about a lost power supply.

A killed process leaves its database, or its server and volume, behind. Set an `Owner` on the `Project` and hold `Docker::reaper` for its scope, and Docker removes them when the process is gone.

### [05.1]-[STATEMENT_DESCRIPTION]

`describe` returns the types of parameters and columns of a statement without running it. A column counts as nullable unless its table declares `NOT NULL` and the statement cannot add a null. To describe statements in a database of your own, call `statements::describe` as the login that will run them.

## [06]-[LOSSES_AND_LIMITS]

- Without its volume, a server starts empty. Store the number from `docker::identity` and state it as `Server::system`, and `run` refuses any other cluster
- PostgreSQL takes the administrator's password when the volume is created. To change it, run `ALTER ROLE` first, then pass the new one
- Archives hold one moment each. Nothing restores to a time between them, and nothing replicates or fails over
- Extensions such as `pg_cron` load at the start of the server. Pass `parameters` of `Installation::requested` as `Configuration::settings`
