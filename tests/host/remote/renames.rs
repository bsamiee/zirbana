use core::error::Error;
use std::collections::BTreeSet;
use std::process::Output;

use bollard::models::ExecConfig;
use futures::future::try_join_all;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_placement::catalog::ServiceEngine;

use crate::support::machine::{Machine, answering, app, routed, with};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn placed(name: &str, on: &str) -> Value { json!({ "place": [copies(name, on, 2)] }) }

fn copies(name: &str, on: &str, replicas: usize) -> Value { json!({ "workload": format!("app:{name}/process:serve"), "on": on, "replicas": replicas }) }

fn keeping(name: &str, stated: &Value) -> Value {
    let write = "test -s /data/mark || hostname > /data/mark; exec sleep infinity";
    let serve = json!({ "entry": ["sh", "-c", write], "keep": { "ready": { "exec": ["test", "-s", "/data/mark"] }, "stop": { "within": "1s" } } });
    let image = json!({ "source": { "image": { "reference": ServiceEngine::Seaweedfs.image().to_string() } } });
    with(with(app(name, &json!({}), &json!({ "serve": serve })), &image), stated)
}

async fn marks(machine: &Machine, name: &str, replicas: usize) -> Result<Vec<String>, Box<dyn Error>> {
    let units = (1..=replicas).map(|replica| machine.project.container_name(format_args!("app.{name}.serve.{replica}")));
    let read = |unit: String| async move {
        let command = ExecConfig { cmd: Some(["cat", "/data/mark"].map(str::to_owned).into()), ..ExecConfig::default() };
        Ok(String::from_utf8(machine.docker.output(&unit, command).await?)?)
    };
    try_join_all(units.map(read)).await
}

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
        let edge = json!({ "machines": [with(machine.named("machine:edge"), &from("machine:web"))], "ingress": { "machine": "machine:edge" }, "instances": servers });
        machine.define(&json!([shop]), &with(with(routed("app:shop/process:serve"), &placed("shop", "machine:edge")), &edge))
    };
    let services = async || -> Result<BTreeSet<String>, Box<dyn Error>> { Ok(machine.running().await?.into_iter().filter(|(unit, _)| !unit.starts_with("app.")).map(|(_, id)| id).collect()) };
    let stored = async || -> Result<(String, Vec<String>), Box<dyn Error>> {
        let read = "SELECT word, ARRAY(SELECT datname::text FROM pg_database ORDER BY datname) FROM kept";
        Ok(sqlx::query_as(read).fetch_one(&mut machine.postgres("web_db").await?).await?)
    };

    let web = app("web", &json!({ "db": { "postgres": {} } }), &json!({ "serve": answering("first") }));
    machine.define(&json!([web]), &with(routed("app:web/process:serve"), &json!({ "instances": serving("instance:shared", "app:web") })))?;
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

#[tokio::test]
async fn what_an_app_keeps_in_a_volume_follows_its_rename_and_holds_it_to_its_machine() -> Result<(), Box<dyn Error>> {
    let (machine, web) = (Machine::start("volume").await?, keeping("web", &json!({})));
    machine.define(&json!([web]), &placed("web", "machine:web"))?;
    machine.converge().await?;
    let kept = marks(&machine, "web", 2).await?;

    machine.define(&json!([keeping("shop", &json!({ "aliases": ["app:web"] }))]), &json!({ "place": [copies("shop", "machine:web", 1)] }))?;
    machine.converge().await?;
    assert_eq!(marks(&machine, "shop", 1).await?.first(), kept.first(), "the renamed app finds what it wrote");

    let both = json!([keeping("shop", &json!({})), web]);
    let place = |on: &str| json!({ "place": [copies("shop", on, 2), copies("web", "machine:web", 2)] });
    machine.define(&both, &place("machine:web"))?;
    machine.converge().await?;
    assert_eq!(marks(&machine, "shop", 2).await?, kept, "a copy that comes back finds what it wrote under the former name");
    assert!(marks(&machine, "web", 2).await?.iter().all(|mark| !kept.contains(mark)), "another app under the former name has volumes of its own");

    machine.define(&both, &with(place("machine:edge"), &json!({ "machines": [machine.named("machine:web"), machine.named("machine:edge")] })))?;
    let Output { status, stdout, stderr } = machine.engine(&["plan", "production"]).output().await?;
    let printed = format!("{}{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    assert!(!status.success() && printed.lines().any(|line| line.contains("app:shop") && line.contains("volume")), "a move leaves the volume behind: {printed}");
    Ok(())
}
