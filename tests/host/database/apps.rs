use core::error::Error;
use std::collections::BTreeSet;
use std::path::PathBuf;

use itertools::iproduct;
use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::definition::target::Target;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::report::Scope;
use zirbana_deployment::{DeploymentError, plan};
use zirbana_placement::catalog::Generated;
use zirbana_postgres::PostgresError;
use zirbana_postgres::databases::{DatabaseRefusal, Refusal};
use zirbana_postgres_tests::{login, sqlstate};

use crate::support::services::{self, LocalServices, decoded};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::nested("nested/orders.sql")]
#[case::suffix("orders.SQL")]
#[tokio::test]
async fn a_new_server_reports_misplaced_sql_before_installation(#[case] file: &str) -> Result<(), Box<dyn Error>> {
    let services = LocalServices::new("misplaced").await?;
    let folder = services.host.root.join("shop/sql");
    fs_err::create_dir_all(folder.join("nested"))?;
    fs_err::write(folder.join(file), "CREATE TABLE orders (id bigint PRIMARY KEY);\n")?;
    let document = decoded(&services.document(&json!({"shop": {"db": {"postgres": {"structure": "./sql"}}}}), &json!({})))?;
    let run = Run::new("plan", Timestamp::now());
    let plan = Box::pin(plan::inspect(&run, &document, &Target::Local, &BTreeSet::new(), &services.host, false)).await?;
    let Scope::Local { failures, .. } = plan.scope else { return Err("expected a checkout plan".into()) };
    let paths = failures.iter().filter_map(|failure| match failure {
        DeploymentError::At {
            source: deref!(DeploymentError::Shared(deref!(DeploymentError::Postgres(PostgresError::Database(DatabaseRefusal { reason: Refusal::SchemaFile { path }, .. }))))),
            ..
        } => Some(path),
        _ => None,
    });
    assert_eq!(paths.cloned().collect::<Vec<_>>(), [PathBuf::from(file)]);
    Ok(())
}

#[tokio::test]
async fn a_retired_app_loses_its_sessions_and_keeps_its_rows_while_its_neighbor_stays_connected() -> Result<(), Box<dyn Error>> {
    const PORTFOLIO: &str = "portfolio_db";
    let case = LocalServices::new("host-retired").await?;
    let applied = async |apps: &[&str]| {
        let resources = apps.iter().map(|app| (*app, json!({"db": {"postgres": {}}}))).collect::<Value>();
        case.apply(resources, services::shared(ResourceKind::Postgres, &[])).await
    };
    applied(&["portfolio", "shop"]).await?;
    let record = case.stored(ServiceKind::Resource(ResourceKind::Postgres)).await?;
    let server = services::postgres(&record)?;
    let (direct, pooled) = (server.administrator.port, server.hosting.pooler().ok_or("no pooler port")?);
    let enter = async |name: &str, port| login(port, name, services::credential(&record, name, Generated::Password)?, name).await;
    let mut sessions = Vec::new();
    for (name, port) in iproduct!([PORTFOLIO, "shop_db"], [pooled, direct]) {
        sessions.push(enter(name, port).await?);
    }
    sqlx::raw_sql("CREATE TABLE visit AS SELECT 'home' AS page").execute(&mut enter(PORTFOLIO, pooled).await?).await?;

    applied(&["shop"]).await?;
    let mut served = Vec::new();
    for session in &mut sessions {
        served.push(sqlx::raw_sql("SELECT 1").execute(session).await.is_ok());
    }
    assert_eq!(served, [false, false, true, true], "a pooled and a direct session of the retired app, then of its neighbor");
    let refused = [sqlstate(enter(PORTFOLIO, pooled).await)?, sqlstate(enter(PORTFOLIO, direct).await)?];
    assert_eq!(refused, ["08P01", "28P01"].map(|state| Some(state.to_owned())), "new sessions of the retired app, pooled and direct");
    applied(&["portfolio", "shop"]).await?;
    let kept = sqlx::query_scalar::<_, String>("SELECT page FROM visit").fetch_all(&mut enter(PORTFOLIO, pooled).await?).await?;
    assert_eq!(kept, ["home"], "rows after the return");
    Ok(())
}
