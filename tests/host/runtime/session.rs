use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;
use std::process::Stdio;
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, NetworkCreateRequest, VolumeCreateRequest};
use bollard::query_parameters::{CreateContainerOptions, ListImagesOptions, ListNetworksOptions, ListVolumesOptions};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::time::timeout;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::project::Document;
use zirbana_deployment::development::Session;
use zirbana_deployment::development::sessions::Broker;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Engine, Run};
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_deployment::{DeploymentError, FailureClass};
use zirbana_docker::{Docker, Label, Owner, Project};
use zirbana_docker_tests::Object;
use zirbana_faults::{Line, wire};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_leases::{Client, LeaseError, LeaseKey, LeaseState};
use zirbana_registry::PinnedImage;

use crate::support::endpoint::{docker_host, local_docker};
use crate::support::services::{LocalServices, decoded, deployment_failure, shared};
use crate::support::{BUSYBOX, ENGINE, home, own, session, session_on, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(30);

async fn allocated(docker: &Docker, project: &str, owner: Owner) -> Result<(), Box<dyn Error>> {
    let name = unique("owned");
    let labels = Some(Project::new(NAMESPACE, project).owned_by(owner).labels());
    docker.api().create_network(NetworkCreateRequest { name: name.clone(), labels: labels.clone(), ..NetworkCreateRequest::default() }).await?;
    docker.api().create_volume(VolumeCreateRequest { name: Some(name.clone()), labels: labels.clone(), ..VolumeCreateRequest::default() }).await?;
    let mount = Mount { target: Some("/data".to_owned()), source: Some(name.clone()), typ: Some(MountType::VOLUME), ..Mount::default() };
    let host_config = Some(HostConfig { network_mode: Some(name.clone()), mounts: Some(vec![mount]), init: Some(true), ..HostConfig::default() });
    let cmd = Some(["sleep", "600"].map(str::to_owned).into());
    let body = ContainerCreateBody { image: Some(BUSYBOX.to_owned()), cmd, labels, host_config, volumes: Some(vec!["/anonymous".to_owned()]), ..ContainerCreateBody::default() };
    docker.api().create_container(Some(CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() }), body).await?;
    docker.api().start_container(&name, None).await?;
    Ok(())
}

async fn owners(docker: &Docker, project: &str) -> Result<Vec<BTreeSet<Owner>>, Box<dyn Error>> {
    let filters = || Some([("label".to_owned(), vec![format!("{}={project}", NAMESPACE.key(Label::Project))])].into());
    let (networks, volumes) = tokio::join!(docker.api().list_networks(Some(ListNetworksOptions { filters: filters() })), docker.api().list_volumes(Some(ListVolumesOptions { filters: filters() })));
    let containers = docker.project_containers(&Project::new(NAMESPACE, project)).await?.into_iter().map(|held| held.labels.unwrap_or_default());
    let networks = networks?.into_iter().map(|held| held.labels.unwrap_or_default());
    let volumes = volumes?.volumes.unwrap_or_default().into_iter().map(|held| held.labels);
    let read = |labels: std::collections::HashMap<String, String>| {
        let [home, session, engine] = [Label::Home, Label::Session, Label::Engine].map(|label| NAMESPACE.value(Some(&labels), label).unwrap_or_default().to_owned());
        Owner { home, session, engine }
    };
    Ok(vec![containers.map(read).collect(), networks.map(read).collect(), volumes.map(read).collect()])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn brokers_share_only_the_same_socket_and_daemon_and_report_startup_failures() -> Result<(), Box<dyn Error>> {
    let (docker, home, engine) = (local_docker().await?, home()?, Engine::read(ENGINE.into())?);
    let broker = Broker::connect(home.path(), &engine, &docker).await?;
    let endpoint = broker.endpoint();
    fs_err::create_dir_all(endpoint.socket.with_file_name(""))?;
    fs_err::write(&endpoint.socket, "unrelated")?;
    let refused = Command::new(ENGINE).args(["internal", "hold"]).env("HOME", home.path()).env("DOCKER_HOST", docker_host()?).output().await?;
    assert_eq!((refused.status.code(), refused.stdout.is_empty(), String::from_utf8(refused.stderr)?.contains(&endpoint.socket.display().to_string())), (Some(69), true, true));
    assert_eq!(fs_err::read_to_string(&endpoint.socket)?, "unrelated");
    fs_err::remove_file(&endpoint.socket)?;
    let socket = docker.host().local_socket().ok_or("missing Docker socket")?;
    let daemon = docker.api().info().await?.id.ok_or("missing Docker daemon ID")?;
    let _server = session_on(home.path(), &docker, false).await?;
    let start = async |id: &str| Command::new(ENGINE).args(["internal", "leases", "--docker-socket"]).arg(socket).args(["--daemon", id]).env("HOME", home.path()).output().await;
    let occupied = start(&daemon).await?;
    let lock = endpoint.session_lock.display().to_string();
    let reasons = [occupied.stdout, occupied.stderr].map(|bytes| String::from_utf8_lossy(&bytes).contains(&lock));
    assert_eq!((occupied.status.code(), reasons), (Some(75), [true, true]));
    let changed = start("a-different-daemon").await?;
    assert!(!changed.status.success() && String::from_utf8(changed.stdout)?.contains(&daemon));
    let relay = home.path().join("relay.sock");
    let _proxy = wire::http(&relay, socket, &Arc::new(Line::intact()), |_, _| false)?;
    let relayed = Docker::connect(zirbana_docker::Host::socket(&relay))?;
    let _via_relay = session_on(home.path(), &relayed, false).await?;
    let other = Broker::connect(home.path(), &engine, &relayed).await?;
    let key = LeaseKey::try_new("parallel")?;
    let mut held = broker.hold(&key).await?;
    let mut peer = other.hold(&key).await?;
    assert_ne!(broker.owner(key.as_ref())?, other.owner(key.as_ref())?);
    for client in [&mut held, &mut peer] {
        assert_eq!(client.status().await?.leases.get(&key), Some(&LeaseState::Held { holders: 1, expires_in_ms: None }));
    }
    Ok(())
}

#[rstest]
#[case::input_closed(|holder: &mut Child, _: &mut Child| { drop(holder.stdin.take()); Ok(()) }, &["peer", "version", "home"])]
#[case::its_only_holder(|holder: &mut Child, _: &mut Child| holder.start_kill(), &["peer", "version", "home"])]
#[case::the_process_that_serves_it(|_: &mut Child, server: &mut Child| server.start_kill(), &["version", "home"])]
#[tokio::test]
async fn an_ended_session_takes_its_objects_along_and_nobody_elses(#[case] kill: fn(&mut Child, &mut Child) -> std::io::Result<()>, #[case] remaining: &[&str]) -> Result<(), Box<dyn Error>> {
    let (docker, home, elsewhere, project) = (local_docker().await?, home()?, home()?, unique("session"));
    own(&docker, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project)])?;
    docker.acquire(&PinnedImage::parse(BUSYBOX)?, None).await?;
    let engine = Engine::read(ENGINE.into())?;
    let broker = Broker::connect(home.path(), &engine, &docker).await?;
    let mut server = session(home.path()).await?;
    let mut holder =
        Command::new(ENGINE).args(["internal", "hold"]).env("HOME", home.path()).env("DOCKER_HOST", docker_host()?).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let mut answer = BufReader::new(holder.stdout.take().ok_or("the holder has no output")?).lines();
    timeout(WITHIN, answer.next_line()).await??.ok_or("the holder left without a lease")?;
    let mut peer = Client::new(UnixStream::connect(broker.endpoint().socket).await?);
    let held = peer.status().await?.leases.into_keys().next().ok_or("the holder holds no lease")?;
    let other = LeaseKey::try_new(format!("{held}-peer"))?;
    peer.hold(&other, None).await?;

    let mut previous = engine.clone();
    previous.version = "0.0.1-other".to_owned();
    let older = Broker::connect(home.path(), &previous, &docker).await?;
    let outside = Broker::connect(elsewhere.path(), &engine, &docker).await?;
    let foreign = [("peer", broker.owner(other.as_ref())?), ("version", older.owner(held.as_ref())?), ("home", outside.owner(held.as_ref())?)];
    let own = broker.owner(held.as_ref())?;
    for owner in foreign.iter().map(|(_, owner)| owner).chain([&own]) {
        allocated(&docker, &project, owner.clone()).await?;
    }
    assert_eq!(owners(&docker, &project).await?.iter().map(BTreeSet::len).collect::<Vec<_>>(), [4; 3], "owners of the containers, networks and volumes");

    kill(&mut holder, &mut server)?;
    let wanted = foreign.into_iter().filter(|(name, _)| remaining.contains(name)).map(|(_, owner)| owner).collect::<BTreeSet<_>>();
    let mut left = Vec::new();
    let leaving = async {
        while left != vec![wanted.clone(); 3] {
            tokio::time::sleep(Duration::from_millis(100)).await;
            left = owners(&docker, &project).await?;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(WITHIN, leaving).await.map_err(|_| format!("{left:?} stay, not {wanted:?}"))??;
    Ok(())
}

#[tokio::test]
async fn pruning_ends_the_sessions_of_engines_that_are_gone_and_no_others() -> Result<(), Box<dyn Error>> {
    let (docker, home, elsewhere, project) = (local_docker().await?, home()?, home()?, unique("prune"));
    own(&docker, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project)])?;
    docker.acquire(&PinnedImage::parse(BUSYBOX)?, None).await?;
    let engine = Engine::read(ENGINE.into())?;
    let broker = Broker::connect(home.path(), &engine, &docker).await?;
    let outside = Broker::connect(elsewhere.path(), &engine, &docker).await?;
    let kept = [broker.owner("serving")?, outside.owner("foreign")?, Owner { engine: "../../other".to_owned(), ..broker.owner("broken")? }];
    let _serving = session_on(home.path(), &docker, false).await?;
    let _held = broker.hold(&LeaseKey::try_new("serving")?).await?;
    let relay = home.path().join("old.sock");
    let proxy = wire::http(&relay, docker.host().local_socket().ok_or("missing Docker socket")?, &Arc::new(Line::intact()), |_, _| false)?;
    let relayed = Docker::connect(zirbana_docker::Host::socket(&relay))?;
    let mut dead = session_on(home.path(), &relayed, false).await?;
    let defunct = Broker::connect(home.path(), &engine, &relayed).await?;
    let _holder = defunct.hold(&LeaseKey::try_new("serving")?).await?;
    let mut earlier = engine.clone();
    earlier.version = "1.5.1-rc.1".to_owned();
    let gone = [Broker::connect(home.path(), &earlier, &docker).await?.owner("gone")?, defunct.owner("serving")?];
    for owner in kept.iter().cloned().chain(gone) {
        allocated(&docker, &project, owner).await?;
    }
    dead.kill().await?;
    drop(proxy);
    let pruned = Command::new(ENGINE).arg("prune").env("HOME", home.path()).env("DOCKER_HOST", docker_host()?).output().await?;
    assert!(pruned.status.success(), "{}", String::from_utf8_lossy(&pruned.stderr));
    assert_eq!(owners(&docker, &project).await?, vec![BTreeSet::from(kept); 3]);
    Ok(())
}

#[tokio::test]
async fn a_session_shares_its_checkout_with_what_outlasts_it_and_takes_its_image_along() -> Result<(), Box<dyn Error>> {
    let services = LocalServices::new("host-stable").await?;
    let (host, project) = (&services.host, &services.project);
    fs_err::create_dir(host.root.join("docs"))?;
    fs_err::write(host.root.join("docs/index.html"), unique("page"))?;
    Command::new("git").args(["init", "--quiet"]).arg(&host.root).status().await?.exit_ok()?;
    let base = services.document(&json!({}), &json!({ "containers": [{ "id": "container:search", "image": BUSYBOX, "command": ["sleep", "600"] }] }));
    let app = json!([{ "id": "app:docs", "source": { "files": { "folder": "./docs" } }, "processes": { "serve": {} }, "resources": { "sessions": { "kv": {} } } }]);
    let declaration = base.as_object().into_iter().flatten().map(|(field, value)| (field.clone(), if field == "apps" { app.clone() } else { value.clone() })).collect();
    let (document, run) = (decoded(&declaration)?, Run::new("up", host.started));
    let _server = session(&host.home).await?;
    let started = Box::pin(Session::start(&run, &document, host)).await?;
    assert!(started.outcome.failures.is_empty(), "{:?}", started.outcome.failures);

    let refused = deployment_failure(services.apply_document(&declaration).await).ok_or("an apply beside the session took its server")?;
    let named = |failure: &DeploymentError| failure.to_string().contains(&format!("belongs to the session `{project}`"));
    assert!(refused.class() == FailureClass::Retry && named(&refused), "{}", Report::new(&refused));

    let images = async || {
        let chosen = ListImagesOptions { filters: Some([("reference".to_owned(), vec![format!("{NAMESPACE}/{project}/*")])].into()), ..ListImagesOptions::default() };
        services.docker.api().list_images(Some(chosen)).await.map(|listed| listed.len())
    };
    assert_eq!(images().await?, 1, "the image that serves");
    drop(started);
    let leaving = async {
        while images().await? > 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    timeout(WITHIN, leaving).await.map_err(|_| "the image stays after its session")??;
    let left = services.docker.project_containers(project).await?.into_iter().filter_map(|held| held.names?.into_iter().next()).collect::<Vec<_>>();
    assert_eq!((left, services.docker.network(&project.network().name).await?.is_some()), (vec![format!("/{}", project.container_name("search"))], true));
    services.apply_document(&declaration).await?;

    let applied = services.docker.project_containers(project).await?.into_iter().filter_map(|held| held.id).collect::<Vec<_>>();
    assert_eq!(applied.len(), 2, "the container and the server of `apply`");
    for held in applied {
        services.docker.api().stop_container(&held, None).await?;
    }
    services.docker.api().remove_network(&project.network().name).await?;
    let beside = decoded(&services.document(&json!({}), &json!({})))?;
    let again = Box::pin(Session::start(&run, &Document { apps: document.apps.clone(), ..beside }, host)).await?;
    assert!(again.outcome.failures.is_empty(), "beside a server that `apply` started: {:?}", again.outcome.failures);
    Ok(())
}

#[tokio::test]
async fn a_session_starts_while_the_former_one_of_its_checkout_ends() -> Result<(), Box<dyn Error>> {
    let services = LocalServices::new("host-restart").await?;
    let (host, project) = (&services.host, &services.project);
    let (document, run) = (decoded(&services.document(&json!({}), &shared(ResourceKind::Cache, &[])))?, Run::new("up", host.started));
    let (home, key) = (EngineHome::User(&host.home), LeaseKey::try_new(&project.name)?);
    let _server = session(&host.home).await?;
    let broker = Broker::connect(&host.home, &host.engine, &services.docker).await?;
    let mut observer = Client::new(UnixStream::connect(broker.endpoint().socket).await?);
    let mut cleaning = async |waiters: usize| -> Result<(), LeaseError> {
        while observer.status().await?.leases.get(&key) != Some(&LeaseState::Cleaning { waiters }) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    };
    let started = async || Ok::<_, Box<dyn Error>>(services.docker.container(&services.container(ServiceKind::Resource(ResourceKind::Cache))).await?.and_then(|held| held.id));

    drop(Box::pin(Session::start(&run, &document, host)).await?);
    let former = started().await?.ok_or("the former session started no container")?;
    let holding = Lock::acquire(&home.path(Location::CheckoutLock { project: &project.name }), Access::Exclusive)?;
    timeout(WITHIN, cleaning(0)).await??;
    let ending = async {
        cleaning(1).await?;
        assert_eq!(started().await?.as_ref(), Some(&former), "an ending session removes nothing before it holds its checkout");
        drop(holding);
        Ok::<_, Box<dyn Error>>(())
    };
    let (next, ended) = timeout(2 * WITHIN, async { tokio::join!(Box::pin(Session::start(&run, &document, host)), ending) }).await?;
    let (_next, ()) = (next?, ended?);
    assert_ne!(started().await?.ok_or("the next session started no container")?, former, "the next session starts its own container");
    Ok(())
}

#[tokio::test]
async fn a_session_runs_the_apps_beside_one_that_asks_for_sign_in_and_gives_them_the_collector() -> Result<(), Box<dyn Error>> {
    let services = LocalServices::new("host-sign-in").await?;
    let app = |name: &str, resources: Value| {
        json!({ "id": format!("app:{name}"), "source": { "image": { "reference": BUSYBOX } }, "resources": resources,
        "processes": { "serve": { "entry": ["sleep", "600"] } } })
    };
    let apps = [app("desk", json!({ "login": { "identity": {} } })), app("notes", json!({}))];
    let document = decoded(&json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": services.backend, "telemetry": { "endpoint": "http://collector.example:4318" }, "apps": apps }))?;
    let _server = session(&services.host.home).await?;
    let started = Box::pin(Session::start(&Run::new("up", services.host.started), &document, &services.host)).await?;
    let running = started.processes.iter().map(|launch| launch.reference.to_string()).collect::<Vec<_>>();
    let withheld = started.outcome.withheld.keys().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(running, ["app:notes/process:serve"], "{started}");
    let serving = started.processes.first().and_then(|launch| launch.id.as_deref()).ok_or("the session named no container")?;
    let env = services.docker.container(serving).await?.and_then(|held| held.config?.env).unwrap_or_default();
    assert!(
        ["OTEL_EXPORTER_OTLP_ENDPOINT=http://collector.example:4318", "OTEL_SERVICE_NAME=notes"].into_iter().all(|wanted| env.iter().any(|entry| entry.trim_end_matches('/') == wanted)),
        "{env:?}"
    );
    assert!(withheld.iter().any(|address| address == "app:desk/process:serve") && withheld.iter().all(|address| !address.starts_with("app:notes")), "{started}");
    Ok(())
}
