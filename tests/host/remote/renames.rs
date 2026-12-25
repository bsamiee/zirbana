use core::error::Error;
use std::collections::BTreeSet;
use std::process::Output;

use bollard::models::ExecConfig;
use futures::future::join_all;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_placement::catalog::ServiceEngine;

use crate::support::machine::{Machine, answering, app, with};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn placed(name: &str, on: &str) -> Value { json!({ "place": [copies(name, on, 2)] }) }

fn copies(name: &str, on: &str, replicas: usize) -> Value { json!({ "workload": format!("app:{name}/process:serve"), "on": on, "replicas": replicas }) }

fn keeping(name: &str, stated: &Value) -> Value {
    let write = "test -s /data/mark || hostname > /data/mark; exec sleep infinity";
    let serve = json!({ "entry": ["sh", "-c", write], "keep": { "ready": { "exec": ["test", "-s", "/data/mark"] }, "stop": { "within": "1s" } } });
    let image = json!({ "source": { "image": { "reference": ServiceEngine::Seaweedfs.image().to_string() } } });
    with(with(app(name, &json!({}), &json!({ "serve": serve })), &image), stated)
}

fn storing(containers: &[(&str, Value)]) -> Value {
    let stated = containers.iter().map(|(name, options)| {
        let store = json!({ "id": format!("container:{name}"), "image": ServiceEngine::Seaweedfs.image().to_string(), "command": ["master"], "keep": { "stop": { "within": "1s" } } });
        with(store, options)
    });
    json!({ "containers": stated.collect::<Vec<_>>() })
}

async fn marks(machine: &Machine, name: &str, replicas: usize) -> Result<Vec<String>, Box<dyn Error>> {
    let reading = (1..=replicas).map(async |replica| {
        let (unit, command) = (machine.project.container_name(format_args!("app.{name}.serve.{replica}")), ["cat", "/data/mark"].map(str::to_owned));
        Ok(String::from_utf8(machine.docker.output(&unit, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await?)?)
    });
    join_all(reading).await.into_iter().collect()
}

async fn run(machine: &Machine, name: &str, script: &str) -> Result<String, Box<dyn Error>> {
    let command = ExecConfig { cmd: Some(["sh", "-c", script].map(str::to_owned).into()), ..ExecConfig::default() };
    Ok(String::from_utf8(machine.docker.output(&machine.project.container_name(name), command).await?)?)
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
        let edge = json!({ "machines": [with(machine.named("machine:edge"), &from("machine:web"))], "ingress": { "machine": "machine:edge" }, "networks": machine.network("machine:edge"),
            "instances": servers });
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
    let place = |on: &str| json!({ "place": [copies("shop", on, 2), copies("web", on, 2)] });
    machine.define(&both, &place("machine:web"))?;
    machine.converge().await?;
    assert_eq!(marks(&machine, "shop", 2).await?, kept, "a copy that comes back finds what it wrote under the former name");
    assert!(marks(&machine, "web", 2).await?.iter().all(|mark| !kept.contains(mark)), "another app under the former name has volumes of its own");

    machine.define(&both, &with(place("machine:edge"), &json!({ "machines": [machine.named("machine:edge")] })))?;
    let Output { status, stdout, stderr } = machine.engine(&["plan", "production"]).output().await?;
    let printed = format!("{}{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    assert!(!status.success() && printed.lines().any(|line| line.contains("app:shop") && line.contains("volume")), "a move leaves the volume behind: {printed}");
    Ok(())
}

#[tokio::test]
async fn a_copy_keeps_its_volume_when_its_machine_takes_the_name_of_a_former_one() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("volume-machine").await?;
    let on = |name: &str, aliases: Value| json!({ "machines": [with(machine.named(name), &aliases)], "place": [copies("shop", name, 1)] });
    machine.define(&json!([keeping("web", &json!({}))]), &json!({ "place": [copies("web", "machine:web", 1)] }))?;
    machine.converge().await?;
    let former = marks(&machine, "web", 1).await?;
    machine.define(&json!([]), &json!({}))?;
    machine.converge().await?;

    let shop = json!([keeping("shop", &json!({ "aliases": ["app:web"] }))]);
    machine.define(&shop, &on("machine:edge", json!({})))?;
    machine.converge().await?;
    let kept = marks(&machine, "shop", 1).await?;
    assert_ne!(kept, former, "a copy on another machine starts with a volume of its own");
    machine.define(&shop, &on("machine:web", json!({ "aliases": ["machine:edge"] })))?;
    machine.converge().await?;
    assert_eq!(marks(&machine, "shop", 1).await?, kept, "the copy stays on its volume");
    Ok(())
}

#[tokio::test]
async fn what_a_declared_container_keeps_in_a_volume_follows_its_rename() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("container-volume").await?;
    let declare = |containers: &[(&str, Value)]| machine.define(&json!([]), &storing(containers));
    declare(&[("store", json!({}))])?;
    machine.converge().await?;
    run(&machine, "store", "printf kept > /data/mark").await?;

    for aliases in [json!({ "aliases": ["container:store"] }), json!({})] {
        declare(&[("archive", aliases.clone())])?;
        machine.converge().await?;
        assert_eq!(run(&machine, "archive", "cat /data/mark").await?, "kept", "the renamed container finds what it wrote, with {aliases}");
        assert_eq!(machine.running().await?.into_keys().collect::<Vec<_>>(), ["archive"], "the former container is gone");
    }
    declare(&[("archive", json!({})), ("store", json!({}))])?;
    machine.converge().await?;
    assert_eq!(
        (run(&machine, "archive", "cat /data/mark").await?.as_str(), run(&machine, "store", "ls /data").await?.contains("mark")),
        ("kept", false),
        "another container under the former name has a volume of its own"
    );
    Ok(())
}

#[tokio::test]
async fn what_a_renamed_container_left_stays_its_own_when_another_takes_its_first_name() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("container-return").await?;
    let declare = |containers: &[(&str, Value)]| machine.define(&json!([]), &storing(containers));
    declare(&[("store", json!({}))])?;
    machine.converge().await?;
    run(&machine, "store", "printf kept > /data/mark").await?;
    declare(&[("archive", json!({ "aliases": ["container:store"] }))])?;
    machine.converge().await?;
    let mounts = machine.docker.container(&machine.project.container_name("archive")).await?.and_then(|held| held.mounts).unwrap_or_default();
    let volumes = mounts.into_iter().filter_map(|mount| mount.name).collect::<Vec<_>>();
    assert_ne!(volumes, Vec::<String>::new(), "the image declares a volume");
    declare(&[])?;
    machine.converge().await?;

    declare(&[("store", json!({}))])?;
    let Output { stdout, stderr, .. } = machine.engine(&["plan", "production"]).output().await?;
    let (printed, failed) = (String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    let is_told = |volume: &String| printed.lines().any(|line| line.contains("container:archive") && line.contains(volume.as_str()));
    assert!(volumes.iter().all(is_told), "the plan names what the undeclared container left, {volumes:?}: {printed}{failed}");
    machine.converge().await?;
    declare(&[("store", json!({})), ("archive", json!({}))])?;
    machine.converge().await?;
    assert_eq!(
        (run(&machine, "store", "ls /data").await?.contains("mark"), run(&machine, "archive", "cat /data/mark").await?.as_str()),
        (false, "kept"),
        "the container under the first name starts empty, and the renamed one that returns finds what it wrote"
    );
    Ok(())
}
