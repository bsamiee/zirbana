# [POSTGRESQL]

`zirbana-postgres` compares PostgreSQL servers with a declaration and applies the difference. It covers roles, databases, extensions, settings, schemas, PgBouncer limits, logical backup and statistics. Everything it owns is marked in PostgreSQL with the owner you pass, and unmarked roles and databases are never taken over.

Servers a provider runs take the same plan. `Endpoints` states their host, TLS, database and administrator, with `superuser` false and no `pooler`, and `ServerSpec::pooled_connections` answers how many connections each database leaves to the provider's pool.

```rust
#![feature(default_field_values)]

use std::collections::BTreeMap;
use std::num::NonZero;

use secrecy::SecretString;
use zirbana_postgres::errors::PostgresError;
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::{DatabaseSpec, Endpoints, Server, ServerSpec};

async fn declare_orders(password: &SecretString, logins: &BTreeMap<String, &SecretString>) -> Result<(), Box<dyn std::error::Error>> {
    let endpoints = Endpoints { server: NonZero::new(5432).unwrap(), pooler: NonZero::new(6432), password, .. };
    let server = Server { endpoints, owner: "platform", reserved_schemas: &[], concurrency: NonZero::<usize>::MIN };
    let roles = RoleNames { writer: "orders".into(), reader: "orders_read".into(), owner: "orders_owner".into(), additional: Vec::new() };
    let database = DatabaseSpec { name: "orders", roles: &roles, extensions: &BTreeMap::new(), settings: &BTreeMap::new(), schema: None, replicas: 2, .. };
    let spec = ServerSpec { databases: &[database], logins: &[], recorded: &BTreeMap::new(), open_files: Some(1024), .. };

    let failed = |errors| PostgresError::Independent(errors);
    let observed = server.observe(&spec, logins).await.map_err(failed)?;
    let plan = spec.plan(&observed, server.concurrency).map_err(|refusals| refusals.first().clone())?;
    let outcomes = server.apply(&plan.changes, &|role| logins.get(role).copied()).await;
    assert!(outcomes.values().all(|outcome| outcome.failure.is_none()));
    Ok(())
}
```

- `extensions` map a name to a version, or to none for the server's default. Plans list their dependencies
- `ServerSpec::open_files` is PgBouncer's descriptor limit. With it a plan holds the limits the running pooler lacks
- `PoolerLimits` prints PgBouncer's include file, and `pgbouncer::reload` loads and confirms it
- `Server::apply` skips `DatabaseChange::ApplySchema`. Run `schema::plan`, `schema::apply` and `Server::record_schema_digest` for it
- `tools::Tools` says where `psql` and `pgschema` run
- `schema` compares a folder of SQL with a live database through `psql` and `pgschema`
- Schema plans order changes across schemas and refuse each data loss that is not allowed
- `DeclaredSchema::lock_timeout` bounds each lock wait, including during concurrent index builds. It defaults to 3 seconds
- Command deadlines bound total index build time
- After an interrupted concurrent build, the next plan reads the catalog and includes any required index repair
- `schema::comparison` reconciles a schema given as statements, with no other program
- `roles::privileges::SchemaGrant` grants, revokes and reads the privileges a role holds in one schema
- `configuration` renders the server's file, names which changes need a reload, reconnect or restart, and confirms what PostgreSQL loaded
- `backup` dumps at a snapshot held open, and restores with a comparison of every relation, extension and locale
- `statistics` samples the server and `pgbouncer::PoolerSample` its pools. The `opentelemetry` feature maps both to metrics

## [01]-[STATEMENT_DESCRIPTION]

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

With `pg_trgm` and a `text` message column, PostgreSQL reports `pg_catalog.text` for `$1` and `pg_catalog.float4` for `score`. Parameters and columns retain their positions, including duplicate column labels. Types give catalog schema and name, resolving domains to their base types. PostgreSQL omits column nullability from its description, so `Column` carries `name` and `data_type` alone.
