use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::errors::grouped;
use zirbana::reference::Segment;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_placement::catalog::ServiceEngine;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, Plan, answering, app};
use crate::support::machines::Machine;
use crate::support::stores::archive_store_on;
use crate::support::{BUSYBOX, succeeded};

// --- [DEFINITIONS] ---------------------------------------------------------------------

fn aliased(value: Value, former: Option<&str>) -> Value { with(value, &json!({ "aliases": former.as_slice() })) }

// --- [OPERATIONS] ----------------------------------------------------------------------

fn mark(machine: &Machine, container: &str, folder: &str) -> io::Result<String> {
    const KEEP: &str = r#"test -s "$1/mark" || cat /proc/sys/kernel/random/uuid > "$1/mark"; cat "$1/mark""#;
    machine.exec(&["docker", "exec", container, "sh", "-ec", KEEP, "sh", folder])
}

async fn marks(machine: &Machine) -> Result<BTreeMap<String, BTreeSet<String>>, Box<dyn Error>> {
    let running = machine.components().await?.into_iter().map(|(address, id)| Ok((address.root().to_string(), [mark(machine, &id, "/data")?])));
    Ok(grouped(running.collect::<io::Result<Vec<_>>>()?))
}

async fn proxied(machine: &Machine) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let running = machine.running().await?;
    let (_, proxy) = running.iter().find(|(name, _)| name.ends_with("ingress.proxy")).ok_or("no proxy runs")?;
    Ok(machine.run(proxy, &["grep", "-r", "", "/var/lib/traefik"]).await?.lines().map(str::to_owned).collect())
}

fn failures(plan: &Value) -> impl Iterator<Item = &str> { plan.pointer("/failures").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) }

fn lose_state(shop: &Deployment) -> io::Result<()> { fs_err::remove_dir_all(EngineHome::User(&shop.path("home")).path(Location::Store)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rename_keeps_the_data_the_servers_the_route_and_the_history_of_an_app() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("rename").await?;
    let [machine] = &shop.machines;
    let server = |name: &str, app: &str| json!({ "service": "postgres", "id": format!("instance:{name}"), "serves": [app] });
    let renamed = |is_aliased: bool, server: &Value, database: &Value| -> Result<(), Box<dyn Error>> {
        let former = |address| is_aliased.then_some(address);
        let orders = aliased(app("orders", database, &json!({ "serve": answering("second") })), former("app:shop"));
        let edge = aliased(with(machine.declaration(), &json!({ "id": "machine:edge" })), former("machine:web"));
        let routed = shop.routed("app:orders/process:serve").to_string().replace("machine:web", "machine:edge").parse()?;
        Ok(shop.define(&json!([orders]), &with(routed, &json!({ "machines": [edge], "instances": [server] })))?)
    };
    let kept = async || -> Result<_, Box<dyn Error>> {
        let stored = "SELECT word, ARRAY(SELECT datname::text FROM pg_database ORDER BY datname) FROM kept";
        let rows: (String, Vec<String>) = sqlx::query_as(stored).fetch_one(&mut shop.postgres(machine, "shop_db").await?).await?;
        let servers = machine.components().await?.into_iter().filter(|(address, _)| !matches!(address.root(), Segment::App(_))).map(|(_, id)| id).collect::<BTreeSet<_>>();
        Ok((rows, servers, machine.volumes().await?))
    };
    let (database, main) = (json!({ "db": { "postgres": {} } }), server("main", "app:orders"));

    let first = app("shop", &database, &json!({ "serve": answering("first") }));
    shop.define(&json!([first]), &with(shop.routed("app:shop/process:serve"), &json!({ "instances": [server("shared", "app:shop")] })))?;
    shop.converge().await?;
    sqlx::query("CREATE TABLE kept AS SELECT 'kept' AS word").execute(&mut shop.postgres(machine, "shop_db").await?).await?;
    let before = kept().await?;

    renamed(true, &aliased(main.clone(), Some("instance:shared")), &database)?;
    shop.converge().await?;
    assert_eq!((machine.served("example.org").await?.as_str(), kept().await?), ("second", before.clone()), "servers and proxy run on, and no database is made beside the first");

    renamed(false, &main, &database)?;
    let idle = Plan::deserialize(shop.plan().await?)?;
    let former = proxied(machine).await?;
    let ((), changed) = machine.changes(shop.converge()).await?;
    let written = &former ^ &proxied(machine).await?;
    assert_eq!((idle.reasons(), changed), (BTreeMap::new(), Vec::new()), "nothing depends on the former names once they are applied: {written:#?} in the proxy, after {:#?}", idle.drift);

    succeeded(shop.engine(&["rollback", "production", "--apply"]).output().await?)?;
    assert_eq!((machine.served("example.org").await?.as_str(), kept().await?), ("first", before.clone()), "a release from before the rename returns with its database");

    renamed(false, &main, &json!({ "ledger": { "postgres": { "aliases": ["app:orders/database:db"] } } }))?;
    shop.converge().await?;
    let refused = shop.engine(&["rollback", "production", "--apply"]).output().await?;
    let found = (ExitCode::try_from(refused.status), machine.served("example.org").await?, kept().await?);
    assert_eq!(found, (Ok(ExitCode::DataErr), "second".to_owned(), before), "a release that knows the database by another key would start on an empty one: {refused:?}");

    renamed(false, &server("shared", "app:orders"), &json!({ "ledger": { "postgres": {} } }))?;
    let review = shop.plan().await?;
    let is_told = failures(&review).any(|failure| ["instance:shared", "app:orders/database:ledger", "main"].iter().all(|named| failure.contains(named)));
    assert!(is_told, "another server under the first name would be empty, as the data is on `main`: {review}");
    Ok(())
}

#[tokio::test]
async fn what_apps_and_containers_store_follows_their_rename_and_stays_apart_from_their_namesakes() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::on("stored", ["web", "edge"]).await?;
    let [web, edge] = &shop.machines;
    let image = ServiceEngine::Seaweedfs.image().to_string();
    let declare = |owners: &[(&str, usize, Option<&str>)], on: &str| {
        let keep = json!({ "stop": { "signal": "KILL", "within": "1s" } });
        let source = json!({ "source": { "image": { "reference": image } } });
        let apps = owners.iter().map(|(name, _, former)| {
            let serving = with(app(name, &json!({}), &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": keep } })), &source);
            aliased(serving, former.map(|former| format!("app:{former}")).as_deref())
        });
        let containers = owners.iter().map(|(name, _, former)| {
            let storing = json!({ "id": format!("container:{name}"), "image": image, "command": ["master"], "keep": keep });
            aliased(storing, former.map(|former| format!("container:{former}")).as_deref())
        });
        let places = owners
            .iter()
            .flat_map(|(name, copies, _)| [json!({ "workload": format!("app:{name}/process:serve"), "on": on, "replicas": copies }), json!({ "workload": format!("container:{name}"), "on": on })]);
        shop.define(&json!(apps.collect::<Vec<_>>()), &json!({ "containers": containers.collect::<Vec<_>>(), "place": places.collect::<Vec<_>>() }))
    };
    let under = |marks: &BTreeMap<String, BTreeSet<String>>, name: &str| ["app", "container"].map(|kind| marks.get(&format!("{kind}:{name}")).cloned().unwrap_or_default());

    declare(&[("store", 2, None)], "machine:web")?;
    shop.converge().await?;
    let first = under(&marks(web).await?, "store");
    assert_eq!(first.each_ref().map(BTreeSet::len), [2, 1], "each copy stores in a volume of its own");

    declare(&[("archive", 1, Some("store"))], "machine:web")?;
    shop.converge().await?;
    let [copy, container] = under(&marks(web).await?, "archive");
    assert_eq!((copy.len(), copy.is_subset(&first[0]), &container), (1, true, &first[1]), "both find what they wrote");

    declare(&[("store", 2, None)], "machine:web")?;
    shop.converge().await?;
    let namesakes = under(&marks(web).await?, "store");
    let taken = namesakes.iter().flatten().filter(|mark| first.iter().flatten().contains(mark)).collect::<Vec<_>>();
    assert_eq!((namesakes.each_ref().map(BTreeSet::len), taken), ([2, 1], Vec::new()), "others under the former name start empty");

    let both = [("archive", 2, None), ("store", 2, None)];
    declare(&both, "machine:web")?;
    shop.converge().await?;
    let stored = marks(web).await?;
    assert_eq!([under(&stored, "archive"), under(&stored, "store")], [first, namesakes], "whoever returns finds what it wrote, also the copy that was gone");

    declare(&both, "machine:edge")?;
    let review = shop.plan().await?;
    let held = stored.keys().filter(|owner| failures(&review).any(|failure| failure.contains(owner.as_str()))).collect::<Vec<_>>();
    assert_eq!(held, stored.keys().collect::<Vec<_>>(), "what is stored on one machine holds its owner there: {review}");

    declare(&[], "machine:web")?;
    shop.converge().await?;
    declare(&both, "machine:edge")?;
    shop.converge().await?;
    let moved = marks(edge).await?;
    let taken = moved.values().flatten().filter(|mark| stored.values().flatten().contains(mark)).collect::<Vec<_>>();
    assert_eq!((moved.keys().collect::<Vec<_>>(), marks(web).await?), (stored.keys().collect::<Vec<_>>(), BTreeMap::new()), "all of them run on the other machine alone");
    assert_eq!(taken, [""; 0], "after an apply without them they start empty elsewhere: {moved:?}");
    Ok(())
}

#[tokio::test]
async fn a_renamed_volume_and_its_namesake_are_told_apart_after_their_records_are_lost() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("volumes").await?;
    let [web] = &shop.machines;
    let deploy = async |volumes: Value, mounts: Value| -> Result<String, Box<dyn Error>> {
        let store = json!({ "id": "container:store", "image": BUSYBOX, "command": ["sleep", "infinity"], "mounts": mounts, "keep": { "stop": { "signal": "KILL" } } });
        shop.define(&json!([]), &json!({ "containers": [store], "volumes": volumes }))?;
        shop.converge().await?;
        Ok(web.components().await?.into_values().exactly_one()?)
    };
    let store = deploy(json!([{ "id": "volume:files" }]), json!({ "/data": "volume:files" })).await?;
    let original = mark(web, &store, "/data")?;
    deploy(json!([{ "id": "volume:archive", "aliases": ["volume:files"] }]), json!({ "/data": "volume:archive" })).await?;

    let both = async || {
        lose_state(&shop)?;
        let store = deploy(json!([{ "id": "volume:archive" }, { "id": "volume:files" }]), json!({ "/data": "volume:archive", "/new": "volume:files" })).await?;
        Ok::<_, Box<dyn Error>>((mark(web, &store, "/data")?, mark(web, &store, "/new")?, web.volumes().await?))
    };
    let (kept, fresh, volumes) = both().await?;
    assert_eq!((&kept, kept == fresh, volumes.len()), (&original, false, 2), "the former name gets a volume of its own");
    assert_eq!(both().await?, (kept, fresh, volumes), "both survive a second loss");
    Ok(())
}

#[tokio::test]
async fn after_state_loss_a_reused_bucket_name_cannot_take_another_servers_archives() -> Result<(), Box<dyn Error>> {
    #[derive(Debug, PartialEq, Eq, Deserialize)]
    struct Archive {
        id: Uuid,
    }

    #[derive(Deserialize)]
    struct History {
        archives: Vec<Archive>,
    }

    let shop = Deployment::start("histories").await?;
    let (endpoint, [writer, _], _joined) = archive_store_on(&shop.network, "archives").await?;
    let backup = json!({ "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": "us-east-1" } } });
    let deploy = async |assignments: &[(&str, &str, Option<&str>)]| -> Result<(), Box<dyn Error>> {
        let serve = json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } });
        let apps = assignments.iter().map(|(_, name, former)| aliased(app(name, &json!({ "files": { "bucket": {} } }), &serve), *former));
        let instances = assignments.iter().map(|(server, name, _)| json!({ "service": "bucket", "id": format!("instance:{server}"), "serves": [format!("app:{name}")] }));
        shop.define(&json!(apps.collect::<Vec<_>>()), &json!({ "instances": instances.collect::<Vec<_>>(), "backup": backup }))?;
        shop.converge().await
    };
    let history = async |operation: &str, name: &str| -> Result<Vec<Archive>, Box<dyn Error>> {
        let address = format!("app:{name}/bucket:files");
        let output = shop.engine(&["backup", operation, "production", "--resource", &address, "--json"]).envs(writer).output().await?;
        Ok(read::<History>(succeeded(output)?.as_bytes())?.archives)
    };
    deploy(&[("first", "web", None)]).await?;
    let saved = history("create", "web").await?;
    assert_eq!(saved.len(), 1);
    deploy(&[("first", "archive", Some("app:web"))]).await?;
    deploy(&[("first", "archive", None), ("second", "web", None)]).await?;

    lose_state(&shop)?;
    deploy(&[("first", "archive", None), ("second", "shop", Some("app:web"))]).await?;
    assert_eq!((history("list", "archive").await?, history("list", "shop").await?), (saved, Vec::new()), "archives stay with the server they came from");
    Ok(())
}
