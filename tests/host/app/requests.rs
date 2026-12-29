use core::error::Error;
use std::collections::BTreeSet;

use secrecy::ExposeSecret;
use serde_json::json;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::host::progress::{Current, External};
use zirbana_placement::catalog::Generated;
use zirbana_postgres::installation::PORT;

use crate::support::BUSYBOX;
use crate::support::checkout::{Checkout, whole};
use crate::support::endpoint::local_docker;
use crate::support::services::{LocalServices, credential, postgres, recorded_port, shared};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn up_uses_a_database_of_another_team_and_leaves_its_schema_alone() -> Result<(), Box<dyn Error>> {
    const TABLES: &str = "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'";
    let staging = LocalServices::new("staging").await?;
    staging.apply(json!({ "ledger": { "db": { "postgres": {} } } }), shared(ResourceKind::Postgres, &[])).await?;
    let held = staging.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    let (port, password) = (recorded_port(&held, PORT)?, credential(&held, "ledger_db", Generated::Password)?.expose_secret());

    let trial = Checkout::new(&local_docker().await?, "bound")?;
    fs_err::create_dir(trial.root.path().join("sql"))?;
    fs_err::write(trial.root.path().join("sql/notes.sql"), "CREATE TABLE notes (id bigint PRIMARY KEY);")?;
    let endpoint = json!({ "fields": { "url": format!("postgresql://ledger_db:{password}@127.0.0.1:{port}/ledger_db") }, "owner": "ledger/staging" });
    let processes = json!({ "web": { "entry": ["httpd", "-f", "-p", "8080"], "port": 8080 }, "migrate": { "run": "release", "entry": ["true"] } });
    trial.define(&json!({
        "apps": [{ "id": "app:api", "source": { "image": { "reference": BUSYBOX } }, "resources": { "db": { "postgres": { "structure": "./sql" } } }, "processes": processes }],
        "local": { "overrides": [{ "app": "app:api", "resources": { "db": { "endpoint": endpoint } } }] },
    }))?;
    let up = trial.up().await?;
    whole(&up.session)?;
    let database = up.session.components.get(&"app:api/database:db".parse()?).cloned().ok_or("the session does not name its database")?;
    let running = trial.running().await?.into_keys().collect::<BTreeSet<_>>();
    up.interrupted().await?;

    let Current::External(External { endpoint, login, owner, refused, .. }) = database.current else { return Err(format!("{database:?} for a database elsewhere").into()) };
    assert_eq!((endpoint, login.as_deref(), owner.to_string().as_str()), (format!("127.0.0.1:{port}/ledger_db"), Some("ledger_db"), "ledger/staging"));
    let tasks = refused.keys().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(tasks, ["app:api/process:migrate"], "release tasks left out");
    assert_eq!(running.iter().filter(|container| !container.contains("api")).collect::<Vec<_>>(), [""; 0], "containers beside the app");
    let tables = postgres(&held)?.with_session("ledger_db", async |connection| Ok(sqlx::query_scalar::<_, i64>(TABLES).fetch_one(connection).await?)).await?;
    assert_eq!(tables, 0, "tables in the database of the other team");
    Ok(())
}
