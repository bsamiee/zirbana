# [POSTGRESQL]

`zirbana-postgres` runs PostgreSQL 19 with PgBouncer in Docker, changes its databases, roles, extensions, settings and tables to what you declare, and archives and restores a database. It also administers a server that somebody else runs. [PostgreSQL in a deployment](../../../docs/design/postgresql.md) describes logins, connection shares and schema changes as Zirbana uses them.

```toml
[dependencies]
secrecy = "0.10"
tokio = { version = "1", features = ["fs"] }
zirbana-docker = "0.0.0"
zirbana-postgres = { version = "0.0.0", features = ["docker"] }
zirbana-registry = "0.0.0"
```

| [INDEX] | [FEATURE]       | [ADDS]                                                                               |
| :-----: | :-------------- | :----------------------------------------------------------------------------------- |
|  [01]   | `docker`        | Servers in containers, archives, `switch`, declared schemas and disposable databases |
|  [02]   | `opentelemetry` | Metrics from the samples of a server and its pools                                   |

No feature is on by default. Containers run PostgreSQL 19 alone. Other servers need version 17, `schema::installation` needs 18, and `statistics`, `repack` and `vacuum_priorities` need 19. Every session is refused while `PGOPTIONS` is set in the environment of your program.

## [01]-[SERVER_ON_DOCKER]

Start a server, declare a database with its tables, capture it, prove that the archive restores, and put a restored copy into service:

```rust
#![feature(default_field_values)]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZero;
use std::path::Path;

use secrecy::SecretString;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, Host, Project};
use zirbana_postgres::docker::{Configuration, Container, rehearse};
use zirbana_postgres::roles::RoleNames;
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

`image` names an image with its digest that holds PostgreSQL 19 and PgBouncer, such as `ghcr.io/bsamiee/zirbana-postgres:19`. `logins` are the passwords of `orders`, `orders_read` and `orders_owner`. You draw and store them. `replicas` counts the running copies of your app, by which connections are divided. `surge` counts those a release starts beside them, and `ServerSpec::unserved_copies` names the ones that find no connection.

- Both ports listen on `127.0.0.1` of the Docker host, without TLS. Sessions to an engine behind SSH go through a forwarded port
- `run` can be repeated. It loads changed settings in place and restarts the container where PostgreSQL needs that, which ends every session
- `Server::needs_restart` tells you before that, for a stopped server too. Settings it cannot start with are refused while it still runs
- `memory` sizes shared buffers, the cache estimate and maintenance memory. It does not limit the container
- PostgreSQL takes the administrator's password when the volume is created. To change it, run `ALTER ROLE` first and then pass the new one
- Without its volume, a server starts empty. State the number from `docker::identity` as `Server::system`, and `run` fails on any other cluster
- `Server::containers` returns both containers for a Docker plan of your own. Call `Server::reload` after you applied it

Some extensions load when the server starts, such as `pg_cron` and `pg_stat_statements`. Give `Installation::requested` the extensions of each database, and pass its `parameters` as `Configuration::settings`. Extensions stay installed after you stop declaring them, so keep their libraries with `Installation::preserving`.

## [02]-[RECOVERY]

`dump` writes one database as a tar archive. Writers continue meanwhile, changes to tables wait, and the archive holds one moment. A compressed copy first lies in Docker's storage. When `dump` fails or is interrupted, delete the file it was writing.

Archives hold rows, large objects, planner statistics, extensions, settings and grants of the database, and the roles it uses without their passwords. `recover` needs nothing else. Store the returned `Snapshot` beside it, as `rehearse` needs its image and the settings of the server.

`rehearse` restores into a server of its own without network, and removes that server. It compares what `recover` compares and then runs `pg_amcheck` on every table and index. The engine you pass needs room for the whole database.

### [02.1]-[RECOVER]

`recover` builds a copy on any server of this package, beside the databases it holds. The copy is called `recovering <name>` until its row counts, large objects, sequence positions and locale match the archive, and then gets the name you asked for.

- No partial copy ever has that name. After an interruption or a lost reply, call `recover` again. It starts over, or refuses because the name exists
- Interrupted copies take up disk until then. If you give up, drop the database `recovering <name>`
- It refuses a name over 52 bytes, and a disk with less room than the size of the database at capture and `max_wal_size`
- It refuses a role that exists with another comment than at capture, as the data would go to somebody else's login
- Missing roles are created without a password. `reconcile` with the same owner sets the passwords. Existing roles stay as they are
- Subscriptions are left out. `VerifiedRestore::changed` lists them, extensions of another version and materialized views that could not be refreshed
- Databases with `pg_cron` are built as `contrib_regression`, the one other name it accepts. The next `recover` drops what an interruption left

### [02.2]-[SWITCH]

`switch(recovered, serving, retained)` ends the sessions on `recovered` and `serving` and exchanges their names in one transaction. Clients have to reconnect. New sessions can be refused for a moment, through the pool for about a second.

Afterwards the former database has the name `retained`. Writes since the archive are there alone, so copy those you need and then drop it yourself. Until then, the server holds both.

- After a lost reply, call `switch` again. If the former call succeeded, it refuses and lists the names the server holds, `retained` among them
- It refuses while the serving database has a replication slot, a subscription or a prepared transaction, as these would stay with the retired one

## [03]-[DISPOSABLE_DATABASES]

`Fixture::lease` returns an empty database for a test, on a server that keeps its data in memory. The example reads the types of a query from it:

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use zirbana_docker::{Docker, Project};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{Configuration, Fixture, FixtureDatabase, Isolation};
use zirbana_postgres::statements::Description;
use zirbana_registry::PinnedImage;

async fn types_of_a_query(docker: &Docker, project: &Project, image: &PinnedImage, lock: &Path) -> Result<Vec<(String, Description)>, PostgresError> {
    let orders = FixtureDatabase { name: "orders", .. };
    let mut fixture = Fixture::lease(docker, project, &Configuration { image, .. }, &orders, Isolation::Shared { lock }).await?;
    let queries = BTreeMap::from([("clock".to_owned(), "SELECT now() AS at".to_owned())]);
    let described = fixture.describe(queries, Duration::from_secs(3)).await;
    fixture.release().await?;
    described
}
```

`FixtureDatabase` also takes extensions, settings and a declared schema. The fixture holds the name of the database, which is the login too, both ports and the passwords of writer and reader.

- `Shared` keeps the server for later leases with the same image and settings, and copies each database from a template. Release drops the copy
- That server runs until you remove its containers, `<namespace>.<project>.<hash>.postgres` and the same name with `-pgbouncer`
- `Exclusive` starts a server for one lease and removes it on release
- `Fixture` releases itself when dropped, in the background. Killed processes leave their database or server behind

## [04]-[ADMINISTRATION]

`reconcile` runs `observe`, `plan` and `apply`. Call them one by one to show a plan before it runs. A database that cannot be read, is refused or fails does not hold back the others, and the error names each one. Repeat `reconcile` after a failure or an interruption. It reads the server again and does what is left.

### [04.1]-[OWNERSHIP]

Each role and database gets a comment with `Server::owner`. `DatabaseSpec::acquisition` decides about a database that exists:

| [INDEX] | [ACQUISITION] | [DATABASE_EXISTS]                                                     | [DATABASE_MISSING] |
| :-----: | :------------ | :-------------------------------------------------------------------- | :----------------- |
|  [01]   | `Create`      | Refused without your mark, unless a login with your mark owns it      | Created            |
|  [02]   | `Adopt`       | Taken over with every object, unless another owner marked it          | Refused            |
|  [03]   | `Read`        | Both logins get their rights on the objects present, and nothing else | Refused            |

- `Adopt` sets new passwords for logins that exist under the names in `roles`. Former owners of objects lose their rights in the database
- Large objects of a former owner go to the writer, and so do row policies and user mappings that named that owner
- `Create` and `Adopt` revoke what `PUBLIC` could do, so other logins need grants of their own
- Grants, memberships and attributes that somebody gave your logins by hand are revoked by the next call
- Logins also lose the databases that `databases`, `logins` and `recorded` do not name for them, so state all of them in one call
- Tables made after a `Read` need another one before the logins reach them. One database can be read by many requests, each with its own `roles`
- `ServerSpec::recorded` lists databases you managed before, with their roles. Those missing from `databases` keep their data and lose their logins
- `Server::drop_database` ends all sessions, deletes database and roles, and revokes what the roles hold elsewhere. Repeat it if interrupted
- It refuses both without your mark, and roles that own objects in another database

### [04.2]-[SERVERS_OF_A_PROVIDER]

State host and port, the provider's administrator, `superuser: false`, and no `pooler` or `container`. Pass the provider's certificate authority in `Tls::Verified`, which verifies certificate and host name. `Tls::Mode` takes another mode, and the default is no TLS.

Archives, declared schemas and settings of the server need a container and are refused. `ServerSpec::pooled_connections` tells you how many connections each writer leaves to the pool of the provider.

### [04.3]-[MAINTENANCE]

- `ServerSpec::logins` creates further logins, and `roles::privileges::grant_schema` gives them stated rights in one schema and revokes the rest
- `Server::repack` rewrites a bloated table while it serves. Its `lock_timeout` bounds each wait for a lock, among them the exclusive one at the end
- `Server::vacuum_priorities` lists the tables that autovacuum visits next
- `Server::extension_indexes` lists indexes built before the last update of their extension, and `Server::rebuild_indexes` rebuilds those you name
- `Endpoints::reconnect_pooler` renews the pool's connections and returns `false` if transactions outlasted the time you gave
- `Endpoints::with_session` opens an administrator's session. It waits 30 seconds for the server, 3 for a lock and without limit for a statement
- `schema::installation::reconcile` installs or repairs the schema of a library. Its `rows` run each time and must bear that
- It repairs options changed by hand, and refuses a schema it did not install, a function, index, column or constraint somebody added, and lost data
- Indexes of such a schema are built under a lock on their table

## [05]-[DECLARED_SCHEMAS]

`DatabaseSpec::schema` takes a `Declaration`, SQL files that describe the whole schema. `schema::read` loads them from a folder. Each plan runs them in an empty database on a temporary server, reads both catalogs and compares every object:

| [INDEX] | [TREATMENT]     | [OBJECTS]                                                                                             |
| :-----: | :-------------- | :---------------------------------------------------------------------------------------------------- |
|  [01]   | Compared        | Schemas, tables, partitions, columns, defaults, identities, constraints, indexes, extended statistics |
|  [02]   | Compared        | Views, materialized views, sequences, enums, domains, ranges, composite types                         |
|  [03]   | Compared        | Functions, procedures, aggregates, triggers, rules, row policies                                      |
|  [04]   | Compared        | Storage options, replica identity, comments, security labels                                          |
|  [05]   | Refused by name | Collations, conversions, operators and their classes, text search objects, casts, transforms          |
|  [06]   | Refused by name | Base types, languages, foreign tables and servers, typed tables, publications, subscriptions          |
|  [07]   | Refused by name | Event triggers, extensions, schemas in `Server::reserved_schemas`                                     |
|  [08]   | Refused by file | Statements that write rows, move a sequence, or change grants or settings                             |

Compared objects that the database holds and the files lack are dropped, also when somebody made them by hand. For schemas, tables, columns, sequences and types, `allowed_hazards` has to hold the kind of loss. Indexes, constraints, views, functions, triggers and permissive policies are dropped without it. `ExposeRows` has to be allowed before rows show to more readers: through row security that goes or is no longer forced, a changed policy or function that a policy calls, or a view that loses `security_invoker`.

These objects stay in the database, whatever the files say:
- Kinds that are refused in files, such as a publication made by hand
- Members of an extension, and schemas in `reserved_schemas`
- Partitions and templates that `pg_partman` manages, and tables of `pgmq` queues

Some edits replace an object instead of changing it:
- Another name or schema gives a new, empty object. With the loss allowed, the rows of the former one are gone
- Another partition key replaces the table and needs `DropTable`. A column that becomes generated needs `DropColumn`
- Enums without a former value, and domains or ranges over another type, are replaced. That is refused while a column uses them
- Views, policies, triggers and functions that depend on a replaced object are made again with it
- New columns go to the end of the table. Order of columns is not compared

Files are SQL alone, without commands of `psql`, and stand at the top of the folder. They run in the order of their names, and each statement commits on its own. Values are read in the time zone and date format the database has after the same plan. When neither the files nor the database changed since the last apply, no temporary server starts. The deployment guide has [allowed losses](../../../docs/design/postgresql.md#034-losses), [order of the statements](../../../docs/design/postgresql.md#033-execution) and [what an interrupted change leaves](../../../docs/design/postgresql.md#035-order_and_failure).

`Server::plan` returns the difference as `DatabaseChange::ApplySchema`. Its `compared` is `None` for a new database, or holds the reason when another change of the plan has to come first. Otherwise it is a `Comparison`:
- `changes` holds the statements in run order, `before`, `together` and `online`, and the allowed `hazards` among them
- `locks` names each locked table and whether reads wait too. `Definition` is brief, `Scan` reads all rows, `Rewrite` writes them
- `locks` comes from a run on a copy without rows, and holds the error when that run failed

`PostgresError::SchemaApply` names the statement that failed. A statement that blocks others and waited longer than `Declaration::lock_timeout`, 3 seconds unless stated, fails with the code `55P03`. Index builds and validations block nobody and wait without that limit. A new partition is attached beside running reads and writes. Repeat `reconcile` in both cases.

To reconcile the rest of a database without its files, state `Desired::Applied` with the digest that `Declaration::digest` returned for them. Planning refuses a database that holds another schema.

## [06]-[STATEMENT_DESCRIPTION]

`statements::describe` returns the types of the parameters and columns of a statement without running it, and `describe_all` those of many. A refusal has the line and column. Connect as the login that will run the statement, with `statement_cache_capacity(0)`, outside a transaction and not through a pool.

- Types have schema and name, as in `pg_catalog.text`. A domain is given as its base type
- `Column::is_nullable` is false for a `NOT NULL` column of a table, unless an outer join, grouping sets, `MERGE`, `OLD` or `NEW` can add a null
- Expressions, columns of views, foreign tables and tables with rules count as nullable
- Parsing can take locks, so set `lock_timeout` and `statement_timeout`. `Fixture::describe` limits statements to 15 seconds
- Described statements can fail when they run, for a missing right or a value
