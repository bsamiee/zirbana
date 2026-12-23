# PostgreSQL administration

`zirbana-postgres` compares PostgreSQL servers with a declaration and applies the difference. It covers roles, databases, extensions, settings, schemas, PgBouncer limits, logical backup and statistics. Everything it owns is marked in PostgreSQL with the owner you pass, and unmarked roles and databases are never taken over.

Servers a provider runs take the same plan. `Endpoints` states their host, TLS, database and administrator, with `superuser` false and no `pooler`, and `ServerSpec::pooled_connections` answers how many connections each database leaves to the provider's pool.

```rust
#![feature(default_field_values)]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZero;

use secrecy::SecretString;
use zirbana_postgres::errors::PostgresError;
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::{DatabaseSpec, Endpoints, Server, ServerSpec};

async fn declare_orders(password: &SecretString, logins: &BTreeMap<String, &SecretString>) -> Result<(), Box<dyn std::error::Error>> {
    let endpoints = Endpoints { server: NonZero::new(5432).unwrap(), pooler: NonZero::new(6432), password, .. };
    let server = Server { endpoints, owner: "platform", reserved_schemas: &[], concurrency: NonZero::<usize>::MIN };
    let roles = RoleNames { writer: "orders".into(), reader: "orders_read".into(), owner: "orders_owner".into(), additional: Vec::new() };
    let database = DatabaseSpec { name: "orders", roles: &roles, extensions: &BTreeSet::new(), settings: &BTreeMap::new(), schema: None, replicas: 2, .. };
    let spec = ServerSpec { databases: &[database], logins: &[], recorded: &BTreeMap::new() };

    let failed = |errors| PostgresError::Independent(errors);
    let observed = server.observe(&spec, logins, Some(1024), None).await.map_err(failed)?;
    let plan = spec.plan(&observed, None, server.concurrency).map_err(|refusals| refusals.first().clone())?;
    let outcomes = server.apply(&plan.changes, &|role| logins.get(role).copied()).await;
    assert!(outcomes.values().all(|outcome| outcome.failure.is_none()));
    Ok(())
}
```

- `schema` compares a folder of SQL with a live database through `psql` and `pgschema`, orders changes across schemas and refuses each data loss that is not allowed. `tools::Tools` says where those programs run. Statements wait for a lock up to `ToolSession::lock_timeout`, three seconds unless set, and retry, and concurrent index builds have no limit
- `schema::comparison` reconciles a schema given as statements, with no other program
- `roles::privileges::SchemaGrant` grants, revokes and reads the privileges a role holds in one schema
- `configuration` renders the server's file, names which changes need a reload, reconnect or restart, and confirms what PostgreSQL loaded
- `backup` dumps at a snapshot held open, and restores with a comparison of every relation, extension and locale
- `statistics` samples the server and `pgbouncer::statistics` its pools. The `opentelemetry` feature maps both to metrics
