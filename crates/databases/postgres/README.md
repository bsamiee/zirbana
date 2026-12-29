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

Feature `docker` adds servers in containers, archives, declared schemas and test databases. Feature `opentelemetry` turns samples of a server into metrics. Feature `client`, on by default, holds sessions with a server. Without it, `connection` still writes the URL of a [connection](#05-connections), and `installation` and `hazards` state names, ports, libraries and the kinds of loss a schema change can bring. Feature `schema` adds the JSON Schema of those kinds. The package needs a nightly Rust toolchain, and a server of a provider needs PostgreSQL 18 or later.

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
use zirbana_postgres::{Connection, DatabaseSpec, Demand, Hosting, Server, ServerSpec};
use zirbana_registry::PinnedImage;

async fn operate(image: &str, password: &SecretString, logins: [&SecretString; 3], folder: &Path, archive: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let docker = Docker::connect(Host::socket(Path::new("/var/run/docker.sock")))?;
    let (project, image) = (Project::new(Namespace::new("example"), "shop"), image.parse::<PinnedImage>()?);
    let container = Some(Container { docker: &docker, project: &project, name: "main" });
    let administrator = Connection { port: PORT, password, .. };
    let hosting = Hosting::SelfHosted { pooler: Some(POOLER_PORT), former_administrator: None, container };
    let server = Server { administrator, hosting, owner: "platform", concurrency: NonZero::new(4).unwrap(), .. };
    server.run(&Configuration { image, memory: NonZero::new(8 << 30), .. }).await?;

    let (roles, files, allowed_hazards) = (RoleNames::derived("orders"), read(folder).await?, BTreeSet::new());
    let credentials = [&roles.writer, &roles.reader, &roles.owner].into_iter().cloned().zip(logins).collect::<BTreeMap<_, _>>();
    let (extensions, settings) = (BTreeMap::new(), BTreeMap::new());
    let schema = Declaration { files: &files, allowed_hazards: &allowed_hazards, .. };
    let orders = DatabaseSpec { name: "orders", roles: &roles, extensions: &extensions, settings: &settings, schema: Some(schema.into()), demand: Demand { replicas: 2, ..Demand::default() }, .. };
    server.reconcile(&ServerSpec { databases: &[orders], credentials: &credentials, .. }).await?;

    let snapshot = server.dump("orders", &mut tokio::fs::File::create(archive).await?).await?;
    rehearse(&docker, &project.namespace, &snapshot.image, &snapshot, tokio::fs::File::open(archive).await?).await?;
    server.recover(tokio::fs::File::open(archive).await?, "orders_recovered").await?;
    server.switch("orders_recovered", "orders", "orders_before").await?;
    Ok(())
}
```

- `image` names an image by digest that holds PostgreSQL 19 and PgBouncer, such as `ghcr.io/bsamiee/zirbana-postgres:19@sha256:…`
- `logins` are passwords you draw and store for each login. The app signs in as `orders`, through the pooler on port 6432
- `Demand::replicas` counts the running copies of your app, by which connections are divided
- `memory` sizes the caches of PostgreSQL. It does not limit the container

`run` and `reconcile` can be repeated, also after an interruption, and do what is left. Ports listen on `127.0.0.1` of the Docker host without TLS.

Open sessions take most new settings with the reload that `run` does. For those that only a new session reads, such as `log_connections`, PgBouncer replaces its sessions between transactions.

To preview the changes that `reconcile` would make, call `Server::observe` and `Server::plan` before `Server::apply`. All of them read one `ServerSpec`. `Server::needs_restart` says whether `run` would restart the server, which ends every session.

`Server::pooler_capacity` returns the file descriptor budget of a configured Docker pooler without opening its console. When observing only the database endpoint, use that budget for `LiveState::open_files` before dividing connections.

### [01.1]-[ISSUED_LOGINS]

An `IssuedLogin` assumes a role, its principal, under a name of its own. Rotation gives an app its next password this way, and a program of somebody else gets a login you can take back with `remove_login`.

- Rights and session defaults are those of the principal. Other memberships, direct grants and settings of the login go
- PgBouncer reconnects sessions that used former settings
- `Budget::Principal` copies the connection limits of the principal
- `Budget::Own` takes a `Demand` and gets connections by the rule of `DatabaseSpec::demand`. `Budget::Reader` belongs to such a login, for its read-only sessions
- `RoleNames::reader` reads. `RoleNames::editor` changes rows and owns nothing, and exists once a login assumes it

List every issued login in `ServerSpec::issued`. `reconcile` repairs them, and removes those with the budget of a principal that has left the declaration. It also creates logins with a budget of their own. Those stay when their database is retained or only in `recorded`. `issue` serves the others between two runs. `LiveState::issued` has the state of each by its name, where `RoleState::MembershipMismatch` means that the login lacks a direct grant to inherit and assume its principal without administering it.

While former copies of an app still run, set `ServerSpec::retirement` to `Retirement::Deferred`. Logins they use then stay, and `ServerPlan::defers` tells whether a later run has something to take.

## [02]-[RECOVERY]

`dump` writes one database into a tar archive while clients go on writing. Store the returned `Snapshot` beside it. `rehearse` restores the archive in a server without network and compares it, so call it for each archive you count on.

`archived_database` reads the required `ArchiveReader`, source database size in bytes, inventory and database comment from the archive. The directory archive needs `pg_restore` with Zstandard and statistics support. Recovery requires at least the PostgreSQL major version recorded at capture. Archives without a reader declaration cannot be opened.

Set `Server::system` to the destination cluster's identifier to bind observation, reconciliation, capture, recovery, database removal and login rotation to that cluster. An explicit recovery identity must also match the destination. The archive can come from a different cluster.

For other SQL work, `Server::with_cluster(database, target, run)` runs the callback on the session that matched both `Server::system` and the optional `target`. With neither identifier supplied it opens an ordinary administrator session.

`recover` builds a copy beside the live database. It compares row counts and available content fingerprints before naming the copy. A noncycling sequence can be ahead of the archive in its direction of travel. The comparison excludes extension-owned sequences. Read `VerifiedRestore::changed` for differences in extensions, their supplied rows, materialized views and subscriptions. Compare `archived_database` with `Server::inventory` to review the proposed changes.

`switch` exchanges the names of the copy and the live database in one transaction and ends their sessions. Writes since the archive are in the former database alone, here `orders_before`. Copy those you need, then drop it yourself.

For a resumable exchange, record the identity from `recovery_identity` before calling `stage_recovery`. The provisional database receives that OID at creation. The prepared copy carries the supplied marker and stays closed to application logins. Use `discard_staged_recovery` to dismiss an interrupted staging attempt using the same identity and marker.

Use `admit_exchange` to find attachments that prevent a swap. `restore_connections` sets the connection limit of the database of a given OID. With a limit of 0 it also ends the sessions there, within `Server::drain`. `replace` exchanges the names and keeps the former database offline. `discard_recovery` removes the specified copy by name and OID.

- Archives hold the roles of the database without their passwords. `reconcile` sets them again
- Recovery uses roles that exist already as they are, if their comment is that of the archive or names `Server::owner`. It refuses others
- Copies need disk space for a second database

### [02.1]-[SNAPSHOTS]

`dump` fixes the moment of the archive and writes it in one call. `Server::snapshot` passes a `Dump` to a closure as soon as the moment is fixed. To archive more than one database at one moment, pause their writers, open each snapshot, resume the writers and call `Dump::write`. `Dump::snapshot` holds the time.

### [02.2]-[SANITIZED_ARCHIVES]

`sanitize` makes an archive for people who may not see the original rows. It restores an archive in a server without network, runs your SQL there and dumps the result:

```rust
use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use tokio::fs::File;
use zirbana_docker::{Docker, Namespace};
use zirbana_postgres::backup::Snapshot;
use zirbana_postgres::docker::{Preparation, sanitize};

async fn sanitized(docker: &Docker, namespace: &Namespace, snapshot: &Snapshot, archive: &Path, output: &Path) -> Result<Snapshot, Box<dyn Error>> {
    let sql = "UPDATE customer SET email = format('customer%s@example.com', id), phone = NULL;";
    let preparation = Preparation {
        sanitize: BTreeMap::from([("customers.sql".into(), sql.as_bytes().to_vec())]),
        omit: ["audit.*".to_owned()].into(),
        statements: Vec::new(),
    };
    let original = (snapshot, File::open(archive).await?);
    let (sanitized, prepared) = sanitize(docker, namespace, &snapshot.image, original, &preparation, &mut File::create(output).await?).await?;
    prepared.cleared.iter().for_each(|cleared| println!("{cleared}"));
    Ok(sanitized)
}
```

Steps run in this order, so nothing an earlier one leaves behind reaches the archive:

| [INDEX] | [STEP]       | [EFFECT]                                                                                            |
| :-----: | :----------- | :-------------------------------------------------------------------------------------------------- |
|  [01]   | `sanitize`   | Files run in name order as the superuser, so row-level security hides nothing and triggers fire     |
|  [02]   | `omit`       | Tables that match a pattern lose their rows, also those a trigger wrote                             |
|  [03]   | Outside      | `pg_cron` jobs stop, `pgmq` queues with their archives empty, subscriptions and foreign logins go   |
|  [04]   | `statements` | Your own statements run. Each returns JSON lines, which `Prepared::replies` holds                   |
|  [05]   | Derived data | Materialized views refresh, and planner statistics are deleted and made again                       |
|  [06]   | Settings     | Settings of the database and its roles return to their defaults, as one can hold the salt of a hash |

- Each file is a script for `psql` without its backslash commands. One session runs them all, so a temporary table of the first is there for the second
- Large objects stay as they are, and `Cleared::LargeObjects` counts them. Remove them with `lo_unlink`
- `Cleared::Unmatched` names a pattern that no table matches
- Definitions stay: names of roles with rights, comments, defaults, function bodies and the texts of `pg_cron` jobs
- When SQL fails, the error states its file, line and SQLSTATE. Messages stay for errors about definitions alone, as others can quote a row
- The host needs room for the dump and for a second copy of the database
- Labels work as well: request the extension `anon` for the database, and state `SELECT anon.anonymize_database();` as the SQL

`Connection::sanitize` does the same for a server of a provider, which has no archive of yours. It dumps the database in one snapshot from a container on the Docker host, so that host needs access to the server. The login needs to read every table and own those with row-level security.

`Server::prepare_recovery` applies a `Preparation` to a copy that `stage_recovery` made, before `replace` puts it into service.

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

State every active database and login in each call. List previously managed databases and roles in `ServerSpec::recorded`. Databases missing from `databases` keep their data and lose their logins. List any additional former login names in `ServerSpec::recorded_logins` so reconciliation can disable them even when no current database lists them. The default list is empty. `Server::drop_databases` deletes the databases of a `ServerSpec` with their roles and issued logins, and refuses one without your mark.

For a server of a provider, state the login it gave you as `Server::administrator` and `Hosting::Managed`. Archives and declared schemas are refused there. `Hosting::SelfHosted` is for a server whose superuser you are, with the port of its PgBouncer and its container if it has them. Without a container, a change to the connection limits of PgBouncer is refused.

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
    let (host, tls) = (Host::parse("orders.example.com")?, Tls::Verified { authority });
    let orders = Connection { host: &host, port: NonZero::new(25060).unwrap(), tls: &tls, user: "orders", password, database: "orders", .. };
    orders.with_session(async |_| Ok(())).await?;
    Ok(orders.url("/etc/ssl/orders.pem")?.into())
}
```

- `url` takes the path at which the app finds the certificate authority
- `Tls::Verified` asks for `verify-full` with a hostname and `verify-ca` with an IP address, as certificates seldom name one
- `Tls::PublicRoots` is for a certificate of a public authority. `psql`, Psycopg and Postgres.js read `sslrootcert=system` in its URL
- `sqlx` takes `system` for a file name. Remove that parameter for it, and `verify-full` alone checks against public roots
- `options` are for `sqlx`, which checks the certificate against the text in `authority`. `psql` returns the command and its password variable
- Sessions are refused while `PGOPTIONS` or another variable is set that would change them
- Set `address` to connect somewhere else than `host`, such as to the local end of a tunnel. The certificate still has to be that of `host`
- `Pool::connection` turns a direct connection into the one through PgBouncer, or through a pool that a provider named for a database and login

## [06]-[TEST_DATABASES]

`Server::copy` makes the databases of a `ServerSpec` from templates, each with its own owner, writer and reader. The first copy of a declaration builds its template through `reconcile`. PostgreSQL clones the files for all others, so many tests can each have a database with every table. This function reads the types of a query from one:

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;

use secrecy::SecretString;
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::statements::{Descriptions, describe_named};
use zirbana_postgres::{Connection, DatabaseSpec, Demand, PostgresError, Server, ServerSpec};

async fn types_of_a_query(server: &Server<'_>, password: &SecretString) -> Result<Descriptions, PostgresError> {
    let (roles, extensions, settings) = (RoleNames::derived("orders_test"), BTreeMap::new(), BTreeMap::new());
    let credentials = roles.iter().map(|role| (role.to_owned(), password)).collect::<BTreeMap<_, _>>();
    let databases = [DatabaseSpec { name: "orders_test", roles: &roles, extensions: &extensions, settings: &settings, schema: None, demand: Demand::default(), .. }];
    let copies = ServerSpec { databases: &databases, credentials: &credentials, .. };
    server.copy(&copies).await?;
    let login = Connection { user: &roles.writer, password, database: "orders_test", ..server.administrator };
    let described = describe_named(&login.options()?, BTreeMap::from([("clock".to_owned(), "SELECT now() AS at".to_owned())])).await;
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

`describe` returns the types of parameters and columns of a statement without running it, on a connection of the login that will run it. `describe_named` connects and describes many. It goes on after a statement that PostgreSQL refuses, and returns the refusals beside what it described. A type is a case of its own for arrays, domains, enumerations, composites and ranges, with what each refers to. `numeric` has precision and scale where a column, a domain or a cast declares them. `Type::is_required` tells whether a domain refuses null, for parameters and the elements of arrays.

`Column::is_nullable` is `false` only where no row can hold a null. PostgreSQL records in the analyzed statement which outer joins and grouping sets can null a column, so `o.id` of `orders o LEFT JOIN customers c` stays required and `c.name` does not.

- Table columns are required if they declare `NOT NULL`, also through subqueries, recursive queries, `MERGE` and `RETURNING`. In a `UNION`, both sides have to be required
- Constants, `count` and `EXISTS` are required. `CASE` needs a required value in every branch, `coalesce` in one
- Columns of views and foreign tables are nullable, as PostgreSQL enforces no `NOT NULL` there
- Results of other functions and of operators are nullable
- `describe` reads the analyzed statement from a temporary function, which it rolls back
- Without the right to create one, and for commands such as `SHOW`, every column is nullable

## [07]-[LOSSES_AND_LIMITS]

- Without its volume, a server starts empty. To refuse that in `run`, store the number from `docker::identity` and state it as `Server::system`
- Archives hold one moment each. Nothing restores to a time between them, and nothing replicates or fails over
- Extensions such as `pg_cron` load at the start of the server. Pass `parameters` of `Installation::requested` as `Configuration::settings`

On Docker, call `Server::issue_administrator` with a new login to let both administrators connect through PostgreSQL and PgBouncer. Move clients, then call `Server::retire_administrator` as the successor. Retiring the built-in `postgres` administrator clears its password and keeps the role for local work. After retirement, `Container::administrator` can recover the current login from the primary even when the pooler is absent.

On managed servers that let you set the administrator password, call `Server::change_password` to change it without changing the login name. After a lost reply, retry with the same password.
