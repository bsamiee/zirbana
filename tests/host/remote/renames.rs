use core::assert_matches;
use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

use bollard::models::ExecConfig;
use futures::future::join_all;
use hyper::Method;
use itertools::Itertools;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::errors::Subject;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana::secrets::{Identity, Source};
use zirbana_backup::Archive;
use zirbana_deployment::accounts::requirements::{self, Scope};
use zirbana_deployment::definition::Definition;
use zirbana_deployment::definition::target::Apps;
use zirbana_deployment::host::Run;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::plan::Proposal;
use zirbana_deployment::releases::rollback::{self, RestoreError};
use zirbana_deployment::{DeploymentError, RecordError};
use zirbana_faults::Line;
use zirbana_placement::catalog::{REGION, ServiceEngine};
use zirbana_state::StateKey;

use crate::support::machine::{Machine, answering, app, with};
use crate::support::stores::archive_store;
use crate::support::{BUSYBOX, succeeded};

// --- [FIXTURES] ------------------------------------------------------------------------

fn placed(name: &str, on: &str) -> Value { json!({ "place": [copies(name, on, 2)] }) }

fn copies(name: &str, on: &str, replicas: usize) -> Value { json!({ "workload": format!("app:{name}/process:serve"), "on": on, "replicas": replicas }) }

fn keeping(name: &str, stated: &Value) -> Value {
    let write = "test -s /data/mark || hostname > /data/mark; exec sleep infinity";
    let serve = json!({ "entry": ["sh", "-c", write], "keep": { "ready": { "exec": ["test", "-s", "/data/mark"] }, "stop": { "signal": "KILL", "within": "1s" } } });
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

async fn refused_transfers(machine: &Machine) -> Result<BTreeSet<Address>, Box<dyn Error>> {
    let host = machine.host()?;
    let run = Run::new("plan", host.started);
    let mut document = Definition::load(&run, &host).await?.into_document();
    let production = literal!(Name, "production");
    let credentials = requirements::required(&document, document.environment(&production).ok_or("no production environment")?, Scope::Access);
    let logins = credentials.iter().flat_map(|(secret, _)| secret.variables()).map(|name| (name, &machine.key)).collect::<BTreeMap<_, _>>();
    let identity = StateKey::generate();
    let (file, key) = (literal!(Folder, "logins.age"), literal!(Folder, "identity"));
    fs_err::write(host.home.join(&*key), identity.expose_secret())?;
    fs_err::write(host.root.join(&*file), identity.expose_secret().parse::<StateKey>()?.readers().seal(&serde_json::to_vec(&logins)?)?)?;
    document.secrets.suppliers = Some(Source::Sealed { file, identity: Identity::File { file: key } });
    let proposal = Box::pin(Proposal::prepare(&run, &document, &production, &Apps::new(), &host)).await?;
    let inventory = proposal.report().inventory().ok_or("missing inventory")?;
    let owners = inventory.failures.iter().filter_map(|failure| match failure {
        DeploymentError::At { subject: Subject::Declared(owner), source: deref!(DeploymentError::Foreign(error)) } if matches!(error.downcast_ref(), Some(RecordError::Retained(_))) =>
            Some(owner.clone()),
        _ => None,
    });
    Ok(owners.collect())
}

#[derive(Debug, Clone, Copy)]
enum Keeper {
    Container,
    App,
}

impl Keeper {
    fn declare(self, machine: &Machine, owners: &[(&str, Value)]) -> io::Result<()> {
        match self {
            Self::Container => machine.define(&json!([]), &storing(owners)),
            Self::App => {
                let apps = owners.iter().map(|(name, stated)| keeping(name, stated)).collect::<Vec<_>>();
                machine.define(&json!(apps), &json!({ "place": owners.iter().map(|(name, _)| copies(name, "machine:web", 1)).collect::<Vec<_>>() }))
            }
        }
    }

    fn unit(self, name: &str) -> String {
        match self {
            Self::Container => name.to_owned(),
            Self::App => format!("app.{name}.serve.1"),
        }
    }

    fn owner(self, name: &str) -> String {
        match self {
            Self::Container => format!("container:{name}"),
            Self::App => format!("app:{name}"),
        }
    }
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

    let word = match request {
        Some(_) => {
            let host = machine.host()?;
            let run = Run::new("rollback", host.started);
            let definition = Definition::load(&run, &host).await?;
            let database = "app:shop/database:db".parse::<Address>()?;
            let refused = Box::pin(rollback::plan(&run, definition.document(), &literal!(Name, "production"), &host, None)).await;
            assert_matches!(refused, Err(DeploymentError::Foreign(error)) if matches!(error.downcast_ref(), Some(RestoreError::Unrecorded(owner)) if **owner == database));
            "second"
        }
        None => {
            succeeded(machine.engine(&["rollback", "production", "--apply"]).output().await?)?;
            "first"
        }
    };
    assert_eq!((machine.served("example.org").await?.as_str(), (services().await?, stored().await?)), (word, held), "a release from before the rename returns with its database, or not at all");
    Ok(())
}

#[tokio::test]
async fn a_renamed_volume_and_its_namesake_keep_separate_data_without_repeat_creation() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("named-volumes").await?;
    let declare = |volumes: Value, mounts: Value| {
        let store = json!({ "id": "container:store", "image": BUSYBOX, "command": ["tail", "-f", "/dev/null"], "mounts": mounts, "keep": { "stop": { "signal": "KILL" } } });
        machine.define(&json!([]), &json!({ "containers": [store], "volumes": volumes }))
    };
    let mark = async |script: &str| -> Result<Uuid, Box<dyn Error>> { Ok(run(&machine, "store", script).await?.trim().parse()?) };
    let files = "volume:files".parse::<Address>()?;
    let archive = "volume:archive".parse::<Address>()?;
    declare(json!([{ "id": files }]), json!({ "/data": files }))?;
    machine.converge().await?;
    let native = machine.volumes().await?.into_iter().exactly_one()?;
    let original = mark("tee /data/mark < /proc/sys/kernel/random/uuid").await?;

    declare(json!([{ "id": archive, "aliases": [files] }]), json!({ "/data": archive }))?;
    machine.converge().await?;
    let store = EngineHome::User(&machine.path("home")).path(Location::Store);
    fs_err::remove_dir_all(&store)?;
    let creates = Arc::new(Line::intact());
    machine.through(&creates, |method, uri| *method == Method::POST && uri.path().ends_with("/volumes/create"))?;
    declare(json!([{ "id": archive }, { "id": files }]), json!({ "/data": archive, "/new": files }))?;
    machine.converge().await?;
    let fresh = mark("test ! -e /new/mark && tee /new/mark < /proc/sys/kernel/random/uuid").await?;
    let held = machine.state().await?.volumes;
    let added = machine.volumes().await?.into_iter().filter(|name| *name != native).exactly_one().map_err(|_| "expected one new Docker volume after reusing the former name")?;
    let owners = held.0.iter().map(|(point, volume)| (&point.replica.owner, &volume.volume)).counts();
    let requests_before_recovery = creates.met();
    assert_eq!((owners, requests_before_recovery), ([(&archive, &native), (&files, &added)].into_iter().counts(), 1));

    fs_err::remove_dir_all(store)?;
    machine.converge().await?;
    assert_eq!(machine.state().await?.volumes, held, "both Docker volumes survive a second loss of deployment state");
    machine.converge().await?;
    let marks = (mark("cat /data/mark").await?, mark("cat /new/mark").await?);
    assert_eq!((marks, machine.state().await?.volumes, creates.met()), ((original, fresh), held, requests_before_recovery));
    Ok(())
}

#[tokio::test]
async fn after_state_loss_a_reused_bucket_name_cannot_take_another_servers_archives() -> Result<(), Box<dyn Error>> {
    #[derive(Deserialize)]
    struct History {
        archives: Vec<Archive>,
    }

    let machine = Machine::start("bucket-history").await?;
    let (_storage, endpoint, [writer, _]) = archive_store("archives", false).await?;
    let backup = json!({ "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } } });
    let declare = |assignments: &[(&str, &str, Value)]| {
        let serve = json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } });
        let apps = assignments.iter().map(|(_, name, options)| with(app(name, &json!({ "files": { "bucket": {} } }), &serve), options));
        let instances = assignments.iter().map(|(server, name, _)| json!({ "service": "bucket", "id": format!("instance:{server}"), "serves": [format!("app:{name}")] }));
        machine.define(&json!(apps.collect::<Vec<_>>()), &json!({ "instances": instances.collect::<Vec<_>>(), "backup": backup }))
    };
    let history = async |operation: &str, name: &str| -> Result<_, Box<dyn Error>> {
        let address = format!("app:{name}/bucket:files");
        let output = machine.engine(&["backup", operation, "production", "--resource", &address, "--json"]).envs(writer).output().await?;
        Ok(read::<History>(succeeded(output)?.as_bytes())?.archives)
    };
    let renamed = json!({ "aliases": ["app:web"] });
    declare(&[("first", "web", Value::Null)])?;
    machine.converge().await?;
    let kept = history("create", "web").await?.into_iter().exactly_one()?;
    declare(&[("first", "archive", renamed.clone())])?;
    machine.converge().await?;
    declare(&[("first", "archive", Value::Null), ("second", "web", Value::Null)])?;
    machine.converge().await?;

    fs_err::remove_dir_all(EngineHome::User(&machine.path("home")).path(Location::Store))?;
    declare(&[("first", "archive", Value::Null), ("second", "shop", renamed)])?;
    machine.converge().await?;
    let histories = (history("list", "archive").await?, history("list", "shop").await?);
    assert_eq!(histories, (vec![kept], Vec::new()));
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
    assert_eq!(refused_transfers(&machine).await?, BTreeSet::from(["app:shop/release".parse()?, "app:web/release".parse()?]));
    assert_eq!(marks(&machine, "shop", 2).await?, kept);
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
    let kept = run(&machine, "store", "hostname | tee /data/mark").await?;

    for aliases in [json!({ "aliases": ["container:store"] }), json!({})] {
        declare(&[("archive", aliases.clone())])?;
        machine.converge().await?;
        assert_eq!(run(&machine, "archive", "cat /data/mark").await?, kept, "the renamed container finds what it wrote, with {aliases}");
        assert_eq!(machine.running().await?.into_keys().collect::<Vec<_>>(), ["archive"], "the former container is gone");
    }
    declare(&[("archive", json!({})), ("store", json!({}))])?;
    machine.converge().await?;
    run(&machine, "store", "test ! -e /data/mark").await?;
    assert_eq!(run(&machine, "archive", "cat /data/mark").await?, kept);
    Ok(())
}

#[tokio::test]
async fn a_container_starts_empty_on_another_machine_only_after_an_apply_without_it() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("container-move").await?;
    let on = |name: &str, containers: &[(&str, Value)]| machine.define(&json!([]), &with(storing(containers), &json!({ "machines": [machine.named(name)] })));
    on("machine:web", &[("store", json!({}))])?;
    machine.converge().await?;
    let kept = run(&machine, "store", "hostname | tee /data/mark").await?;

    on("machine:edge", &[("store", json!({}))])?;
    assert_eq!(refused_transfers(&machine).await?, BTreeSet::from(["container:store".parse()?]));
    assert_eq!(run(&machine, "store", "cat /data/mark").await?, kept);

    on("machine:web", &[])?;
    machine.converge().await?;
    for volume in machine.volumes().await? {
        machine.docker.remove_volume(&volume).await?;
    }
    on("machine:edge", &[("store", json!({}))])?;
    machine.converge().await?;
    run(&machine, "store", "test ! -e /data/mark").await?;
    let homes = machine.state().await?.volumes.0.into_keys().map(|point| point.replica.machine).collect::<BTreeSet<_>>();
    assert_eq!(homes, BTreeSet::from([Some(literal!(Name, "edge"))]));
    Ok(())
}

#[rstest]
#[case::a_declared_container(Keeper::Container)]
#[case::an_app(Keeper::App)]
#[tokio::test]
async fn what_a_renamed_owner_left_stays_its_own_when_another_takes_its_first_name(#[case] keeper: Keeper) -> Result<(), Box<dyn Error>> {
    const MARK: &str = "test -s /data/mark || hostname > /data/mark; cat /data/mark";
    let machine = Machine::start("owner-return").await?;
    let mark = async |name: &str| run(&machine, &keeper.unit(name), MARK).await;
    keeper.declare(&machine, &[("store", json!({}))])?;
    machine.converge().await?;
    let kept = mark("store").await?;
    keeper.declare(&machine, &[("archive", json!({ "aliases": [keeper.owner("store")] }))])?;
    machine.converge().await?;
    let mounts = machine.docker.container(&machine.project.container_name(keeper.unit("archive"))).await?.and_then(|held| held.mounts).unwrap_or_default();
    let volumes = mounts.into_iter().filter_map(|mount| mount.name).collect::<BTreeSet<_>>();
    assert_eq!((mark("archive").await?, volumes.is_empty()), (kept.clone(), false), "the renamed one finds what it wrote, in a volume the image declares");
    keeper.declare(&machine, &[])?;
    machine.converge().await?;

    keeper.declare(&machine, &[("store", json!({}))])?;
    machine.converge().await?;
    let archive = keeper.owner("archive").parse::<Address>()?;
    let retained = machine.state().await?.volumes.0.into_iter().filter(|(point, _)| archive.contains(&point.replica.owner)).map(|(_, held)| held.volume);
    assert_eq!(retained.collect::<BTreeSet<_>>(), volumes);
    keeper.declare(&machine, &[("store", json!({})), ("archive", json!({}))])?;
    machine.converge().await?;
    assert_eq!((mark("store").await? == kept, mark("archive").await?), (false, kept), "the one under the first name starts empty, and the renamed one that returns finds what it wrote");
    Ok(())
}

#[tokio::test]
async fn a_server_under_the_first_name_of_a_renamed_one_is_refused_and_the_renamed_one_keeps_its_rows() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("server-return").await?;
    let blog = |resources: Value| app("blog", &resources, &json!({ "serve": answering("blog") }));
    let serving = |name: &str, aliases: Value| json!({ "instances": [with(json!({ "service": "postgres", "id": format!("instance:{name}"), "serves": ["app:blog"] }), &aliases)] });
    let stored = json!({ "db": { "postgres": {} } });
    let rows = async || -> Result<Vec<String>, Box<dyn Error>> { Ok(sqlx::query_scalar("SELECT word FROM kept").fetch_all(&mut machine.postgres("blog_db").await?).await?) };
    machine.define(&json!([blog(stored.clone())]), &serving("store", json!({})))?;
    machine.converge().await?;
    sqlx::query("CREATE TABLE kept AS SELECT 'kept' AS word").execute(&mut machine.postgres("blog_db").await?).await?;
    machine.define(&json!([blog(stored.clone())]), &serving("archive", json!({ "aliases": ["instance:store"] })))?;
    machine.converge().await?;
    let held = (rows().await?, machine.volumes().await?);
    machine.define(&json!([blog(json!({}))]), &json!({}))?;
    machine.converge().await?;

    machine.define(&json!([blog(stored.clone())]), &serving("store", json!({})))?;
    let refused = machine.engine(&["apply", "production"]).output().await?;
    assert_eq!(
        (refused.status.success(), machine.volumes().await?),
        (false, held.1.clone()),
        "a server under the first name gets no volume beside the renamed one: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    machine.define(&json!([blog(stored)]), &serving("archive", json!({})))?;
    machine.converge().await?;
    assert_eq!((rows().await?, machine.volumes().await?), held, "the renamed server that returns finds its rows");
    Ok(())
}
