use core::array;
use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::process::Stdio;

use bollard::models::{ContainerCreateBody, ContainerSummaryStateEnum, HostConfig, Mount, MountType, NetworkCreateRequest, VolumeCreateRequest};
use bollard::query_parameters::{CreateContainerOptions, ListImagesOptions, ListNetworksOptions};
use futures::future::join_all;
use rstest::rstest;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::io::join;
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::time::{interval, timeout};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::project::Document;
use zirbana::reference::{Address, ProcessReference};
use zirbana_deployment::FailureClass;
use zirbana_deployment::development::Session;
use zirbana_deployment::development::sessions::Broker;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::{Engine, Run};
use zirbana_deployment::ownership::NAMESPACE;
use zirbana_docker::{ConflictOwner, Docker, DockerError, Label, Owner, Project};
use zirbana_docker_tests::Object;
use zirbana_faults::wire;
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_leases::server::wait_ready;
use zirbana_leases::{Client, LeaseError, LeaseKey, LeaseState};
use zirbana_registry::PinnedImage;

use super::cause;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::services::{LocalServices, decoded, deployment_failure, shared};
use crate::support::{BUSYBOX, ENGINE, home, own, own_project, running, session_on, unique};

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(30);

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum End {
    InputClosed,
    HolderKilled,
    BrokerKilled,
}

async fn allocate(docker: &Docker, project: &str, owners: impl IntoIterator<Item = Owner>) -> Result<(), Box<dyn Error>> {
    let allocations = owners.into_iter().map(async |owner| {
        let name = unique("owned");
        let labels = Some(Project::new(NAMESPACE, project).owned_by(owner).labels());
        let network = NetworkCreateRequest { name: name.clone(), labels: labels.clone(), ..NetworkCreateRequest::default() };
        let volume = VolumeCreateRequest { name: Some(name.clone()), labels: labels.clone(), ..VolumeCreateRequest::default() };
        let (network, volume) = tokio::join!(docker.api().create_network(network), docker.api().create_volume(volume));
        network.and(volume)?;
        let mount = Mount { target: Some("/data".to_owned()), source: Some(name.clone()), typ: Some(MountType::VOLUME), ..Mount::default() };
        let host_config = Some(HostConfig { network_mode: Some(name.clone()), mounts: Some(vec![mount]), init: Some(true), ..HostConfig::default() });
        let cmd = Some(["tail", "-f", "/dev/null"].map(str::to_owned).into());
        let body = ContainerCreateBody { image: Some(BUSYBOX.to_owned()), cmd, labels, host_config, volumes: Some(vec!["/anonymous".to_owned()]), ..ContainerCreateBody::default() };
        let made = docker.api().create_container(Some(CreateContainerOptions { name: Some(name), ..CreateContainerOptions::default() }), body).await?;
        docker.launch(&made.id).await?;
        Ok::<_, Box<dyn Error>>(())
    });
    join_all(allocations).await.into_iter().collect()
}

async fn owners(docker: &Docker, project: &str) -> Result<[BTreeSet<Owner>; 3], Box<dyn Error>> {
    let filters = HashMap::from([("label".to_owned(), vec![format!("{}={project}", NAMESPACE.key(Label::Project))])]);
    let project = Project::new(NAMESPACE, project);
    let (containers, networks, volumes) =
        tokio::join!(docker.project_containers(&project), docker.api().list_networks(Some(ListNetworksOptions { filters: Some(filters.clone()) })), docker.volume_inventory(filters));
    let containers = containers?.into_iter().map(|held| held.labels.unwrap_or_default());
    let networks = networks?.into_iter().map(|held| held.labels.unwrap_or_default());
    let (volumes, complete) = volumes?;
    complete.ok_or("Docker returned an incomplete volume inventory")?;
    let volumes = volumes.into_iter().map(|held| held.labels);
    let read = |labels: HashMap<String, String>| {
        let [home, session, engine] = [Label::Home, Label::Session, Label::Engine].map(|label| NAMESPACE.value(Some(&labels), label).unwrap_or_default().to_owned());
        Owner { home, session, engine }
    };
    Ok([containers.map(read).collect(), networks.map(read).collect(), volumes.map(read).collect()])
}

async fn wait_for_lease(observer: &mut Client<UnixStream>, key: &LeaseKey, expected: Option<LeaseState>) -> Result<(), Box<dyn Error>> {
    let mut ticks = interval(Duration::from_millis(20));
    let waiting = async {
        loop {
            ticks.tick().await;
            match observer.status().await?.leases.remove(key) {
                state if state == expected => break Ok(()),
                Some(LeaseState::Failed { reason, .. }) => break Err(reason.into()),
                _ => (),
            }
        }
    };
    timeout(WITHIN, waiting).await.map_err(|_| format!("lease {key} never reached {expected:?}"))?
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [BROKERS]

#[tokio::test]
async fn brokers_share_only_the_same_socket_and_daemon_and_report_startup_failures() -> Result<(), Box<dyn Error>> {
    let (docker, home, engine) = (local_docker().await?, home()?, Engine::read(ENGINE.into())?);
    let broker = Broker::connect(home.path(), &engine, &docker).await?;
    let endpoint = broker.endpoint();
    fs_err::create_dir_all(endpoint.socket.with_file_name(""))?;
    let unrelated = unique("unrelated");
    fs_err::write(&endpoint.socket, &unrelated)?;
    let refused = Command::new(ENGINE).args(["internal", "hold"]).env("HOME", home.path()).env("DOCKER_HOST", docker_host()?).stdin(Stdio::null()).kill_on_drop(true).output().await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::Unavailable), "{refused:?}");
    assert_eq!(fs_err::read_to_string(&endpoint.socket)?, unrelated, "a foreign file survives the failed start");
    fs_err::remove_file(&endpoint.socket)?;
    let socket = docker.host().local_socket().ok_or("missing Docker socket")?;
    let daemon = docker.api().info().await?.id.ok_or("missing Docker daemon ID")?;
    let _server = session_on(home.path(), &docker, false).await?;
    let key = LeaseKey::try_new("parallel")?;
    let mut held = broker.hold(&key).await?;
    let start = async |id: &str| Command::new(ENGINE).args(["internal", "leases", "--docker-socket"]).arg(socket).args(["--daemon", id]).env("HOME", home.path()).kill_on_drop(true).output().await;
    let occupied = start(&daemon).await?;
    assert_eq!(ExitCode::try_from(occupied.status), Ok(ExitCode::TempFail), "{occupied:?}");
    assert_matches!(wait_ready(occupied.stdout.as_slice()).await, Err(LeaseError::Refused(_)), "a second broker at the same socket");
    let changed = start(&unique("daemon")).await?;
    assert_eq!(ExitCode::try_from(changed.status), Ok(ExitCode::Unavailable), "{changed:?}");
    assert_matches!(wait_ready(changed.stdout.as_slice()).await, Err(LeaseError::Refused(_)), "a socket reaching the wrong daemon");
    let relay = home.path().join("relay.sock");
    let _proxy = wire::relay(&relay, socket)?;
    let relayed = Docker::connect(zirbana_docker::Host::socket(&relay))?;
    let _via_relay = session_on(home.path(), &relayed, false).await?;
    let other = Broker::connect(home.path(), &engine, &relayed).await?;
    let mut peer = other.hold(&key).await?;
    assert_ne!(broker.owner(key.as_ref())?, other.owner(key.as_ref())?, "same daemon via separate sockets");
    let active = LeaseState::Held { holders: 1, expires_in_ms: None };
    assert_eq!([held.status().await?.leases.remove(&key), peer.status().await?.leases.remove(&key)], [Some(active.clone()), Some(active)], "one holder on each socket");
    Ok(())
}

// --- [CLEANUP]

#[rstest]
#[tokio::test]
async fn an_ended_session_takes_its_objects_along_and_nobody_elses(#[values(End::InputClosed, End::HolderKilled, End::BrokerKilled)] end: End) -> Result<(), Box<dyn Error>> {
    let (docker, home, elsewhere, project) = (local_docker().await?, home()?, home()?, unique("session"));
    own_project(&docker, &project)?;
    docker.acquire(&PinnedImage::parse(BUSYBOX)?, None).await?;
    let engine = Engine::read(ENGINE.into())?;
    let broker = Broker::connect(home.path(), &engine, &docker).await?;
    let mut server = session_on(home.path(), &docker, matches!(end, End::BrokerKilled)).await?;
    let mut holder =
        Command::new(ENGINE).args(["internal", "hold"]).env("HOME", home.path()).env("DOCKER_HOST", docker_host()?).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let (output, input) = holder.stdout.take().zip(holder.stdin.take()).ok_or("the holder opened no streams")?;
    let (client, held) = timeout(WITHIN, Client::attach(join(output, input), const { NonZero::new(1 << 20).unwrap() })).await??;
    let other = LeaseKey::try_new(format!("{held}-peer"))?;
    let mut peer = broker.hold(&other).await?;

    let mut previous = engine.clone();
    previous.version = "0.0.1-other".to_owned();
    let older = Broker::connect(home.path(), &previous, &docker).await?;
    let outside = Broker::connect(elsewhere.path(), &engine, &docker).await?;
    let foreign = [older.owner(held.as_ref())?, outside.owner(held.as_ref())?];
    let neighbor = broker.owner(other.as_ref())?;
    let all = foreign.clone().into_iter().chain([neighbor.clone(), broker.owner(held.as_ref())?]).collect::<BTreeSet<_>>();
    allocate(&docker, &project, all.iter().cloned()).await?;
    assert_eq!(owners(&docker, &project).await?, array::from_fn(|_| all.clone()), "owners of the containers, networks and volumes");

    match end {
        End::InputClosed => {
            drop(client);
            timeout(WITHIN, holder.wait()).await??.exit_ok()?;
        }
        End::HolderKilled => holder.kill().await?,
        End::BrokerKilled => {
            server.kill().await?;
            let lost = timeout(WITHIN, holder.wait()).await??;
            assert_eq!(ExitCode::try_from(lost), Ok(ExitCode::Unavailable), "the holder lost its broker");
        }
    }
    let (wanted, left) = match end {
        End::InputClosed | End::HolderKilled => {
            wait_for_lease(&mut peer, &held, None).await?;
            let wanted = foreign.into_iter().chain([neighbor]).collect();
            (wanted, owners(&docker, &project).await?)
        }
        End::BrokerKilled => {
            let wanted = BTreeSet::from(foreign);
            let left = timeout(WITHIN, async {
                let mut ticks = interval(Duration::from_millis(100));
                loop {
                    ticks.tick().await;
                    let left = owners(&docker, &project).await?;
                    if left.iter().all(|remaining| remaining.is_subset(&wanted)) {
                        break Ok::<_, Box<dyn Error>>(left);
                    }
                }
            })
            .await??;
            (wanted, left)
        }
    };
    assert_eq!(left, array::from_fn(|_| wanted.clone()), "owners left after {end:?}");
    Ok(())
}

#[tokio::test]
async fn pruning_ends_the_sessions_of_engines_that_are_gone_and_no_others() -> Result<(), Box<dyn Error>> {
    let (docker, home, elsewhere, project) = (local_docker().await?, home()?, home()?, unique("prune"));
    own_project(&docker, &project)?;
    docker.acquire(&PinnedImage::parse(BUSYBOX)?, None).await?;
    let engine = Engine::read(ENGINE.into())?;
    let broker = Broker::connect(home.path(), &engine, &docker).await?;
    let outside = Broker::connect(elsewhere.path(), &engine, &docker).await?;
    let kept = [broker.owner("serving")?, outside.owner("foreign")?, Owner { engine: "../../other".to_owned(), ..broker.owner("broken")? }];
    let _serving = session_on(home.path(), &docker, false).await?;
    let _held = broker.hold(&LeaseKey::try_new("serving")?).await?;
    let relay = home.path().join("old.sock");
    let proxy = wire::relay(&relay, docker.host().local_socket().ok_or("missing Docker socket")?)?;
    let relayed = Docker::connect(zirbana_docker::Host::socket(&relay))?;
    let mut dead = session_on(home.path(), &relayed, false).await?;
    let defunct = Broker::connect(home.path(), &engine, &relayed).await?;
    let _holder = defunct.hold(&LeaseKey::try_new("serving")?).await?;
    let mut earlier = engine.clone();
    earlier.version = "1.5.1-rc.1".to_owned();
    let gone = [Broker::connect(home.path(), &earlier, &docker).await?.owner("gone")?, defunct.owner("serving")?];
    allocate(&docker, &project, kept.iter().cloned().chain(gone)).await?;
    dead.kill().await?;
    proxy.abort();
    match proxy.await {
        Err(error) if error.is_cancelled() => (),
        ended => ended??,
    }
    let pruned = Command::new(ENGINE).arg("prune").env("HOME", home.path()).env("DOCKER_HOST", docker_host()?).output().await?;
    pruned.status.exit_ok()?;
    assert_eq!(owners(&docker, &project).await?, array::from_fn(|_| BTreeSet::from(kept.clone())), "live, foreign and malformed owners");
    Ok(())
}

// --- [CHECKOUTS]

#[tokio::test]
async fn a_session_shares_its_checkout_with_what_outlasts_it_and_takes_its_image_along() -> Result<(), Box<dyn Error>> {
    let services = LocalServices::new("host-stable").await?;
    let (host, project) = (&services.host, &services.project);
    let reference = format!("{NAMESPACE}/{project}/*");
    own(&services.docker, &[Object::Image(&reference)])?;
    fs_err::create_dir(host.root.join("docs"))?;
    fs_err::write(host.root.join("docs/index.html"), unique("page"))?;
    Command::new("git").args(["init", "--quiet"]).arg(&host.root).status().await?.exit_ok()?;
    let declaration = json!({
        "schema": env!("CARGO_PKG_VERSION"), "backend": services.backend,
        "local": { "containers": [{ "id": "container:search", "image": BUSYBOX, "command": ["tail", "-f", "/dev/null"] }] },
        "apps": [{ "id": "app:docs", "source": { "files": { "folder": "./docs" } }, "processes": { "serve": {} }, "resources": { "sessions": { "kv": {} } } }]
    });
    let (document, run) = (decoded(&declaration)?, Run::new("up", host.started));
    let _server = session_on(&host.home, &services.docker, false).await?;
    let broker = Broker::connect(&host.home, &host.engine, &services.docker).await?;
    let key = LeaseKey::try_new(&project.name)?;
    let mut observer = broker.hold(&LeaseKey::try_new("observer")?).await?;
    let started = Box::pin(Session::start(&run, &document, host)).await?;
    assert!(started.outcome.failures.is_empty(), "{:?}", started.outcome.failures);

    let refused = deployment_failure(services.apply_document(&declaration).await).ok_or("an apply beside the session took its server")?;
    let owner = ConflictOwner::Session(broker.owner(&project.name)?);
    assert_matches!((refused.class(), cause(&refused)), (FailureClass::Retry, Some(DockerError::Conflict(conflicts))) if conflicts.iter().all(|conflict| conflict.owner == owner), "{refused:?}");

    let images = async || {
        let chosen = ListImagesOptions { filters: Some([("reference".to_owned(), vec![reference.clone()])].into()), ..ListImagesOptions::default() };
        services.docker.api().list_images(Some(chosen)).await.map(|listed| listed.len())
    };
    assert_eq!(images().await?, 1, "the image that serves");
    drop(started);
    wait_for_lease(&mut observer, &key, None).await?;
    assert_eq!(images().await?, 0, "the image is gone when its lease ends");
    let left = services.docker.project_containers(project).await?;
    let [durable] = left.as_slice() else { return Err(format!("expected only the durable container after the session: {left:?}").into()) };
    let search = durable.id.as_ref().ok_or("Docker omitted the durable container ID")?;
    let network = project.network().name;
    assert_eq!((durable.state, services.docker.network(&network).await?.is_some()), (Some(ContainerSummaryStateEnum::RUNNING), true), "the durable container and its network survive");
    services.apply_document(&declaration).await?;

    let applied = running(&services.docker, project).await?;
    assert_eq!((applied.get("search"), applied.len()), (Some(search), 2), "apply keeps the durable container and starts its server");
    join_all(applied.values().map(|id| services.docker.stop(id))).await.into_iter().collect::<Result<(), _>>()?;
    services.docker.api().remove_network(&network).await?;
    let beside = decoded(&services.document(&json!({}), &json!({})))?;
    let again = Box::pin(Session::start(&run, &Document { apps: document.apps, ..beside }, host)).await?;
    assert!(again.outcome.failures.is_empty(), "beside a server that `apply` started: {:?}", again.outcome.failures);
    drop(again);
    wait_for_lease(&mut observer, &key, None).await
}

#[tokio::test]
async fn a_session_starts_while_the_former_one_of_its_checkout_ends() -> Result<(), Box<dyn Error>> {
    let services = LocalServices::new("host-restart").await?;
    let (host, project) = (&services.host, &services.project);
    let (document, run) = (decoded(&services.document(&json!({}), &shared(ResourceKind::Cache, &[])))?, Run::new("up", host.started));
    let (home, key) = (EngineHome::User(&host.home), LeaseKey::try_new(&project.name)?);
    let _server = session_on(&host.home, &services.docker, false).await?;
    let broker = Broker::connect(&host.home, &host.engine, &services.docker).await?;
    let mut observer = broker.hold(&LeaseKey::try_new("observer")?).await?;
    let started = async || Ok::<_, Box<dyn Error>>(services.docker.container(&services.container(ServiceKind::Resource(ResourceKind::Cache))).await?.and_then(|held| held.id));

    let session = Box::pin(Session::start(&run, &document, host)).await?;
    let former = started().await?.ok_or("the former session started no container")?;
    let holding = Lock::acquire_async(home.path(Location::CheckoutLock { project: &project.name }), Access::Exclusive).await?;
    drop(session);
    wait_for_lease(&mut observer, &key, Some(LeaseState::Cleaning { waiters: 0 })).await?;
    let ending = async {
        wait_for_lease(&mut observer, &key, Some(LeaseState::Cleaning { waiters: 1 })).await?;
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
        "processes": { "serve": { "entry": ["tail", "-f", "/dev/null"] } } })
    };
    let apps = [app("desk", json!({ "login": { "identity": {} } })), app("notes", json!({}))];
    let endpoint = url::Url::parse("http://collector.example:4318")?;
    let document = decoded(&json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": services.backend, "telemetry": { "endpoint": endpoint.as_str() }, "apps": apps }))?;
    let _server = session_on(&services.host.home, &services.docker, false).await?;
    let started = Box::pin(Session::start(&Run::new("up", services.host.started), &document, &services.host)).await?;
    let notes = "app:notes/process:serve".parse::<ProcessReference>()?;
    let withheld = started.outcome.withheld.keys().filter_map(|address| ProcessReference::try_from(address).ok()).collect::<Vec<_>>();
    assert_eq!(withheld, ["app:desk/process:serve".parse::<ProcessReference>()?], "{started}");
    let notes_app = Address::from(&notes.app);
    assert!(started.outcome.withheld.keys().all(|address| !notes_app.contains(address)), "{started}");
    assert_eq!(started.processes.iter().map(|launch| &launch.reference).collect::<Vec<_>>(), [&notes], "{started}");
    let serving = started.processes.first().and_then(|launch| launch.id.as_deref()).ok_or("the session named no container")?;
    let env = services.docker.container(serving).await?.and_then(|held| held.config?.env).unwrap_or_default();
    let value = |name: &str| env.iter().filter_map(|entry| entry.split_once('=')).find_map(|(key, value)| (key == name).then_some(value));
    let collector = value("OTEL_EXPORTER_OTLP_ENDPOINT").map(url::Url::parse).transpose()?;
    assert_eq!((collector, value("OTEL_SERVICE_NAME")), (Some(endpoint), Some(notes.app.name().as_ref())), "{env:?}");
    Ok(())
}
