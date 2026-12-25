use core::error::Error;
use std::collections::BTreeSet;
use std::process::Output;

use rstest::rstest;
use serde_json::{Value, json};

use crate::support::machine::{Machine, answering, app, with};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn placed(name: &str, on: &str) -> Value { json!({ "place": [{ "workload": format!("app:{name}/process:serve"), "on": on, "replicas": 2 }] }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::with_its_request("main", Some("app:web/database:db"))]
#[case::with_its_server("db", None)]
#[tokio::test]
async fn a_rename_keeps_the_data_the_containers_the_route_and_the_history_of_an_app(#[case] key: &str, #[case] request: Option<&str>) -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("rename").await?;
    let serving = |instance: &str, name: &str| request.is_none().then(|| json!({ "service": "postgres", "id": instance, "serves": [name] })).into_iter().collect::<Vec<_>>();
    let renamed = |is_first: bool| {
        let from = |former: &str| if is_first { json!({ "aliases": [former] }) } else { Value::Null };
        let database = json!({ key: { "postgres": with(json!({}), &request.map_or_default(from)) } });
        let shop = with(app("shop", &database, &json!({ "serve": answering("second") })), &from("app:web"));
        let servers = serving("instance:main", "app:shop").into_iter().map(|server| with(server, &from("instance:shared"))).collect::<Vec<_>>();
        let edge = json!({ "machines": [with(machine.named("machine:edge"), &from("machine:web"))], "ingress": { "machine": "machine:edge" }, "networks": machine.network("machine:edge"), "instances": servers });
        machine.define(&json!([shop]), &with(with(machine.routed("app:shop/process:serve"), &placed("shop", "machine:edge")), &edge))
    };
    let services = async || -> Result<BTreeSet<String>, Box<dyn Error>> { Ok(machine.running().await?.into_iter().filter(|(unit, _)| !unit.starts_with("app.")).map(|(_, id)| id).collect()) };
    let stored = async || -> Result<(String, Vec<String>), Box<dyn Error>> {
        let read = "SELECT word, ARRAY(SELECT datname::text FROM pg_database ORDER BY datname) FROM kept";
        Ok(sqlx::query_as(read).fetch_one(&mut machine.postgres("web_db").await?).await?)
    };

    let web = app("web", &json!({ "db": { "postgres": {} } }), &json!({ "serve": answering("first") }));
    machine.define(&json!([web]), &with(machine.routed("app:web/process:serve"), &json!({ "instances": serving("instance:shared", "app:web") })))?;
    machine.converge().await?;
    sqlx::query("CREATE TABLE kept AS SELECT 'kept' AS word").execute(&mut machine.postgres("web_db").await?).await?;
    let held = (services().await?, stored().await?);

    renamed(true)?;
    machine.converge().await?;
    let running = machine.running().await?;
    assert_eq!((machine.served("example.org").await?.as_str(), (services().await?, stored().await?)), ("second", held.clone()), "servers and proxy run on, and no database is made beside the first");
    assert_eq!(running.keys().filter(|unit| unit.starts_with("app.")).collect::<Vec<_>>(), ["app.shop.serve.1", "app.shop.serve.2"]);

    for is_first in [true, false] {
        renamed(is_first)?;
        let ((), changed) = machine.changes(machine.converge()).await?;
        assert_eq!((machine.running().await?, changed), (running.clone(), Vec::new()), "again, with its former names: {is_first}");
    }

    let Output { status, stderr, .. } = machine.engine(&["rollback", "production", "--apply"]).output().await?;
    let (reason, word) = (String::from_utf8_lossy(&stderr), request.map_or("first", |_| "second"));
    assert_eq!((status.success(), reason.contains("app:shop/database:db was renamed or removed after that release")), (request.is_none(), request.is_some()), "{reason}");
    assert_eq!((machine.served("example.org").await?.as_str(), (services().await?, stored().await?)), (word, held), "a release from before the rename returns with its database, or not at all");
    Ok(())
}
