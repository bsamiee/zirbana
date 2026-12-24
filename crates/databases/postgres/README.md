# [POSTGRESQL]

`zirbana-postgres` runs PostgreSQL 19 with PgBouncer on Docker and reconciles its databases, roles, extensions, settings and schemas with a declaration. It captures a database, rehearses its recovery and puts a recovered copy into service. Without the `docker` feature, the same administration works against any server you can reach.

```toml
[dependencies]
zirbana-postgres = { version = "0.0.0", features = ["docker"] }
```

## [01]-[SERVER_ON_DOCKER]

Start a server, declare the `orders` database, capture it, restore the archive beside the original and put the restored copy into service.

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::num::NonZero;
use std::path::Path;

use secrecy::SecretString;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, Host, Project};
use zirbana_postgres::docker::{Configuration, Container, rehearse};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::{DatabaseSpec, Endpoints, Server, ServerSpec};
use zirbana_registry::PinnedImage;

async fn operate(image: &PinnedImage, password: &SecretString, logins: &BTreeMap<String, &SecretString>, archive: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let project = Project::new(Namespace::new("example"), "shop");
    let container = Some(Container { docker: &docker, project: &project, name: "main" });
    let endpoints = Endpoints { server: NonZero::new(5432).unwrap(), pooler: NonZero::new(6432), password, container, .. };
    let server = Server { endpoints, owner: "platform", concurrency: NonZero::new(4).unwrap(), .. };
    server.run(&Configuration { image, memory: NonZero::new(8 << 30), .. }).await?;

    let (roles, extensions, settings, recorded) = (RoleNames::derived("orders"), BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let orders = DatabaseSpec { name: "orders", roles: &roles, extensions: &extensions, settings: &settings, schema: None, replicas: 2, .. };
    server.reconcile(&ServerSpec { databases: &[orders], logins: &[], recorded: &recorded }, logins).await?;

    let snapshot = server.dump("orders", &mut tokio::fs::File::create(archive).await?).await?;
    rehearse(&docker, &project.namespace, &snapshot.image, &snapshot, tokio::fs::File::open(archive).await?).await?;
    server.recover(tokio::fs::File::open(archive).await?, "orders_recovered").await?;
    server.switch("orders_recovered", "orders", "orders_before").await?;
    Ok(())
}
```

`logins` holds a password for `orders`, `orders_read` and, with a declared schema, `orders_owner`. `run` reloads settings PostgreSQL can change in place and restarts the server for the rest.

- `Configuration::memory` sizes shared buffers, the cache estimate and maintenance memory where `settings` states none
- `Configuration::settings` holds server parameters. Name extensions that start with the server in `shared_preload_libraries`
- `Server::containers` returns container definitions for a caller with its own Docker plan
- `Server::needs_restart` names the container a change restarts. `Server::reload` applies the rest in place
- `Server::observe`, `plan` and `apply` are the steps of `reconcile`
- `Server::apply` runs a callback once roles and databases are ready, before schemas change
- Sessions use a forwarded port when Docker is reached over SSH

## [02]-[RECOVERY]

`dump` writes a tar archive and returns the `Snapshot` that describes it. Keep both. The archive holds the data, planner statistics, extension versions, database settings and grants, and the roles the database uses without their passwords.

- `rehearse` restores into an isolated server started with the captured settings, compares the inventory and runs `pg_amcheck`
- `recover` restores beside the original under a new name. Existing roles keep their attributes, and missing roles are created without a password
- `recover` drops an incomplete copy. When the restored inventory differs, it returns `PostgresError::Restore` and keeps the copy
- `switch` ends the sessions of both databases and exchanges their names in one transaction
- After a `switch`, the former database stays under the third name
- PostgreSQL creates `pg_cron` in the database `cron.database_name` states. Recover such a database on another server under its original name

## [03]-[DISPOSABLE_DATABASES]

`Fixture::lease` starts a server in memory and returns a database with the declared extensions, settings and schema. `Isolation::Shared` keeps the server for later leases and copies each database from a template. `Isolation::Exclusive` removes the server on release. Release a shared server by removing its project.

`Fixture::describe` returns the parameters and columns of named SQL statements as the application role.

## [04]-[ADMINISTRATION]

`Endpoints` states a server's host, TLS, database and administrator. Set `superuser` to false and omit `pooler` for a server a provider runs. `zirbana_postgres::Server` marks each role and database with the owner you pass and refuses unmarked ones.

- `DatabaseSpec::extensions` map a name to a version, or to none for the server's default. Plans list their dependencies
- `DatabaseChange::RefreshCollation` rebuilds text indexes after an operating system change alters their sort order
- `ServerSpec::pooled_connections` returns how many connections each database leaves to a provider's pool
- `Endpoints::reconnect_pooler` retires server connections and returns whether they drained in time
- `schema::comparison` reconciles a schema given as statements, with no other program
- `Server::repack` rewrites a table while it serves traffic. `Server::vacuum_priorities` lists the tables autovacuum will visit first
- `roles::privileges::SchemaGrant` grants, revokes and reads a role's privileges in one schema
- `statistics` samples the server and `pgbouncer::PoolerSample` its pools. The `opentelemetry` feature maps both to metrics

Writers read, change and maintain tables, so they can refresh a materialized view. Readers select and call functions that neither write nor run with their owner's rights.

## [05]-[DECLARED_SCHEMAS]

`DeclaredSchema` holds a folder of SQL. On Docker, planning applies the folder to a temporary server and compares both catalogs with pgschema.

- Plans order changes across schemas and refuse each data loss that is not allowed
- Storage parameters, column storage, compression and statistics targets, replica identity, clustering and function cost follow the declaration
- Rules and `NOT ENFORCED` checks are refused by name
- `DeclaredSchema::lock_timeout` bounds each lock wait, including during concurrent index builds. It defaults to 3 seconds
- After an interrupted concurrent build, the next plan reads the catalog and includes any required index repair

## [06]-[STATEMENT_DESCRIPTION]

`statements::describe` reads parameter and result types for one statement using PostgreSQL Parse and Describe. Use an application session with its database, role, and search path. For generation, use a dedicated direct connection with `statement_cache_capacity(0)` and set `statement_timeout` and `lock_timeout`. Parsing can acquire locks and invoke type input functions for literals. PostgreSQL can refuse execution based on privileges, parameter values or database state.

```rust
use sqlx::PgConnection;
use zirbana_postgres::statements::{describe, DescribeError, Description};

async fn describe_search(connection: &mut PgConnection) -> Result<Description, DescribeError> {
    describe(
        connection,
        "search_messages",
        "SELECT similarity(message, $1) AS score FROM messages",
    )
    .await
}
```

With `pg_trgm` and a `text` message column, PostgreSQL reports `pg_catalog.text` for `$1` and `pg_catalog.float4` for `score`. Parameters and columns retain their positions, including duplicate column labels. Types give catalog schema and name, resolving domains to their base types. `Column::is_nullable` is false for a column its table declares `NOT NULL`, unless the statement can add nulls through an outer join, grouping sets, `MERGE`, `OLD` or `NEW`.
