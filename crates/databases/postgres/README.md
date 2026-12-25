# [POSTGRESQL]

`zirbana-postgres` runs PostgreSQL 19 with PgBouncer on Docker and reconciles its databases, roles, extensions, settings and schemas with a declaration. It captures a database, rehearses its recovery and puts a recovered copy into service. One `Server` covers a server you reach directly and one in a container. Running a server, archives and declared schemas need the `docker` feature.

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

    let (roles, extensions, settings) = (RoleNames::derived("orders"), BTreeMap::new(), BTreeMap::new());
    let orders = DatabaseSpec { name: "orders", roles: &roles, extensions: &extensions, settings: &settings, schema: None, replicas: 2, .. };
    server.reconcile(&ServerSpec { databases: &[orders], logins: &[], recorded: &[] }, logins).await?;

    let snapshot = server.dump("orders", &mut tokio::fs::File::create(archive).await?).await?;
    rehearse(&docker, &project.namespace, &snapshot.image, &snapshot, tokio::fs::File::open(archive).await?).await?;
    server.recover(tokio::fs::File::open(archive).await?, "orders_recovered").await?;
    server.switch("orders_recovered", "orders", "orders_before").await?;
    Ok(())
}
```

`logins` holds a password for `orders`, `orders_read` and, with a declared schema, `orders_owner`. `run` reloads settings PostgreSQL can change in place and restarts the server for the rest.

- `Configuration::memory` sizes shared buffers, the cache estimate and maintenance memory where `settings` states none
- `Installation` derives preloaded libraries, background worker databases and replication settings from the extensions each database requests
- `Server::containers` returns container definitions for a caller with its own Docker plan
- `Server::needs_restart` names the container a change restarts, or a stopped one whose settings changed
- `Server::reload` checks the new file, applies it in place, retires older pooled sessions and restores the former file on failure
- `Server::reconcile` runs `observe`, `plan` and `apply`. They return unreadable, refused and failed databases by name and finish the others
- Sessions use a forwarded port when Docker is reached over SSH

## [02]-[RECOVERY]

`dump` writes a tar archive and returns the `Snapshot` that describes it. Keep both. The transaction on the server ends before the archive is transferred. The archive holds the data, planner statistics, extension versions, database settings and grants, and the roles the database uses without their passwords.

- `rehearse` restores into an isolated server started with the captured settings, compares the inventory and runs `pg_amcheck`
- `recover` restores beside the original. The copy takes its name after its rows, large objects, sequences and locale match
- Interrupted recoveries never leave a database under that name. Repeating `recover` starts over. `Docker::remove_expired` clears their containers
- `recover` refuses a name that exists, a server without room for the copy and a role that another owner manages
- `recover` creates missing roles without a password. Existing roles keep their attributes and memberships
- `VerifiedRestore::changed` lists differing extensions, materialized views whose refresh failed and subscriptions, which `recover` leaves out
- `switch` ends the sessions of both databases and exchanges their names in one transaction
- Direct sessions opening during a `switch` can be refused once. Pooled sessions can be refused for about a second
- Repeating a finished `switch` is refused, and the refusal lists the databases the server holds
- `switch` refuses while the serving database has a replication slot or a subscription, as either would follow the retired database
- After a `switch`, the former database stays under the third name. It holds each write the archive lacks
- Databases holding `pg_cron` recover through `contrib_regression`, the one other name `pg_cron` accepts
- Failed runs of `recover` remove the copy and the roles they created. Repeating an interrupted one finishes both

## [03]-[DISPOSABLE_DATABASES]

`Fixture::lease` starts a server in memory and returns a database with the declared extensions, settings and schema. `Isolation::Shared` keeps the server for later leases of the same package version, and copies each database from a template without connection limits. Copies of one declared schema share its owner role. `Isolation::Exclusive` removes the server on release. Release a shared server by removing its project.

`Fixture::describe` returns the parameters and columns of named SQL statements as the application role.

## [04]-[ADMINISTRATION]

`Endpoints` states a server's host, TLS, database and administrator. Set `superuser` to false and omit `pooler` for a server a provider runs. `Tls::Verified` takes the provider's certificate authority as PEM text and verifies the server's certificate and host name. `zirbana_postgres::Server` marks each role and database with the owner you pass and refuses unmarked ones.

- `DatabaseSpec::acquisition` creates, adopts or reads a database. Adopting and reading refuse a missing one
- `Adopt` gives every object to the owner role, large objects to the writer, and resets the logins in `roles`
- `Adopt` refuses a database another owner marked
- Roles made by hand are taken by a first adoption alone. Every other operation refuses them
- `Read` grants `roles` access to the present objects and changes nothing else. Each request that reads one database has its own `roles`
- `Server::drop_database` drops a database with its roles. It refuses both without the owner's mark, and repeating it finishes an interrupted drop
- `DatabaseSpec::surge` states the copies a release runs beside `replicas`. Their direct sessions come out of the database's pooled share
- `DatabaseSpec::extensions` map a name to a version, or to none for the server's default. Plans list their dependencies
- `DatabaseChange::RefreshCollation` rebuilds text indexes after an operating system change alters their sort order
- `ServerSpec::pooled_connections` returns how many connections the writer of each database can take from a provider's pool
- `Endpoints::reconnect_pooler` retires server connections and returns whether they drained in time
- `schema::installation` installs and repairs the schema of a library from its statements
- `Server::repack` rewrites a table online in free space for a second copy, and `lock_timeout` bounds its one exclusive lock
- `Server::extension_indexes` lists the indexes that use an extension, and which were built before its last update
- `Server::rebuild_indexes` rebuilds the ones you name without blocking writes, except behind an exclusion constraint
- `Server::vacuum_priorities` lists the tables autovacuum will visit first
- `Endpoints::with_session` waits up to 30 seconds for a connection and 3 seconds for a lock, and its statements end with their client
- `roles::privileges::grant_schema` gives roles their stated privileges in one schema and revokes the rest
- `statistics::ServerSample` reads one sample, and its `problems` name what an operator has to act on
- `statistics::DatabaseSizes` reads the files of every database, so take it less often
- `pgbouncer::PoolerSample` samples the pools. The `opentelemetry` feature maps every sample to metrics

Writers read, change and maintain tables, so they can refresh a materialized view. Readers select and call functions that neither write nor run with their owner's rights.

## [05]-[DECLARED_SCHEMAS]

`DatabaseSpec::schema` takes a `schema::Desired`. `Declared` applies a folder of SQL. `Applied` names the digest of a schema applied before and keeps it, and planning refuses a database that holds another one.

`Declaration` holds that folder. Planning runs the folder on a temporary server that matches the live database, reads both catalogs and compares every object. It then gives that server the live schema, replays the statements and reads the locks PostgreSQL took.

- Statements of the folder commit one by one on the temporary server, in the order of the file names
- Changes that need no scan run in one transaction. Indexes build concurrently, and constraints on existing tables validate after it
- After an interruption, the next plan reads the catalog and finishes the rest, including an invalid index
- Dependent views, policies, triggers and functions are replaced with the object they need, and changes that lose data are refused
- `allowed_hazards` permits dropped objects, changed column types, restarted sequences and rows that open to more readers
- Rows can open when a table that stays loses row security or `FORCE`, or when a view loses `security_invoker`
- On a table with row security, they also open when a restrictive policy is dropped or changed, or a permissive one is added or changed
- A policy changes with each function it calls. One `FOR INSERT` reaches no existing row and opens none
- Values are read in the time zone and date format the database has once the plan is applied. A new time zone changes a default written without one
- Apply reads the catalog again and fails while any object still differs
- Statements that write rows, move a sequence or change privileges or settings are refused by file, since a comparison of catalogs would leave them out
- Collations, operators, text search, casts, languages, foreign tables, publications, subscriptions and event triggers are refused by name
- `Declaration::lock_timeout` bounds each wait for a lock that blocks the app. Concurrent builds and validations wait without a limit, and a new partition is attached beside running reads and writes
- Unchanged databases are compared with the record of their last apply, without a temporary server
- Pooled connections are replaced after a change, so prepared statements see new columns

`Server::plan` returns the difference as `DatabaseChange::ApplySchema`. Its `compared` holds a `schema::Comparison`, the reason the comparison must wait for another change of the plan, or `None` for a new database.

- `Comparison::changes` holds the statements in run order (`before`, `together`, `online`) and the allowed `hazards` among them
- `Comparison::locks` holds each `schema::changes::Lock` of the replay, or the reason the replay failed
- `Lock::reads` is true when reads wait besides writes. `Lock::work` is a brief `Definition`, a `Scan` of the rows or a `Rewrite`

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

With `pg_trgm` and a `text` message column, PostgreSQL reports `pg_catalog.text` for `$1` and `pg_catalog.float4` for `score`. Parameters and columns retain their positions, including duplicate column labels. Types give catalog schema and name, resolving domains to their base types. `Column::is_nullable` is false for a column its table declares and enforces as `NOT NULL`, unless the statement can add nulls through an outer join, grouping sets, `MERGE`, `OLD` or `NEW`. PostgreSQL does not enforce it for foreign tables, tables with rules, or a parent whose constraint is `NO INHERIT`.

`describe_all` describes many statements with one catalog query and returns every refused one. Call it outside a transaction, as a refusal aborts an open one.
