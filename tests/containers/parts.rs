use core::assert_matches;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::slice;

use bollard::models::{ContainerInspectResponse, Network, NetworkCreateRequest, SystemInfo, SystemVersion, Volume, VolumeCreateRequest};
use nonempty_collections::{NEVec, nebts, nev};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::process::{Http, HttpPath, Probe, Ready, Restart, Signal, Start, Stop, Supervision};
use zirbana::container::Container;
use zirbana::decoding::read;
use zirbana::errors::{Refusal, Rule, Subject};
use zirbana::host::Os;
use zirbana::host::paths::EngineHome;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::Kind;
use zirbana::service::ServiceKind;
use zirbana_build::acquisition::{Image, select_acquisitions};
use zirbana_deployment::ingress::proxies::listeners;
use zirbana_deployment::services::assembly::{Formed, PartLifetime, fronts, parts};
use zirbana_deployment::services::definitions::ServiceDefinition;
use zirbana_deployment::services::definitions::traefik::{FRONTS, USER};
use zirbana_docker::container::{Gate, Wanted, published};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::endpoint::{Daemon, Gateway, Store};
use zirbana_docker::project::{Project, SessionHome};
use zirbana_docker::rollout::{Change, ProjectObservation, Steps, planned};
use zirbana_docker::{DockerError, Held, Holder, readiness};
use zirbana_leases::LeaseKey;
use zirbana_placement::catalog::{Generated, InstancePort, Member};

use super::{BRIDGE, Failure, IMAGE, PIN, PROJECT, holding, labels, logs, owned, platform, row, search, tools};

// --- [CONSTANTS] -----------------------------------------------------------------------

const PASSWORD: &str = "k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0";

const SERVED: NonZero<u16> = NonZero::new(6379).unwrap();

const POOLED: NonZero<u16> = NonZero::new(6380).unwrap();

const S3: NonZero<u16> = NonZero::new(8333).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn server() -> ServiceDefinition {
    ServiceDefinition {
        command: nev!["valkey-server".to_owned()],
        env: BTreeMap::from([(Generated::Password, ("VALKEYCLI_AUTH", SecretString::from(PASSWORD)))]),
        port: SERVED,
        volume: Some("/data"),
        ready: Ready::Probe { probe: Probe::Tcp(SERVED), .. },
        stop: Stop { signal: Some(Signal::Int), within: Duration::from_secs(const { NonZero::new(30).unwrap() }) },
        ..
    }
}

fn pooler() -> ServiceDefinition {
    ServiceDefinition {
        name: Some("pooler"),
        command: nev!["pooler".to_owned()],
        user: Some("valkey"),
        port: POOLED,
        ready: Ready::Probe { probe: Probe::Tcp(POOLED), .. },
        stop: Stop { .. },
        uploads: vec![Upload { path: "/etc/pooler/users.txt".to_owned(), uid: 70, gid: 71, bytes: b"ab".to_vec().into(), .. }],
        ..
    }
}

fn storage() -> ServiceDefinition { ServiceDefinition { command: nev!["weed".to_owned()], port: S3, ready: Ready::Probe { probe: Probe::Tcp(S3), .. }, stop: Stop { .. }, .. } }

fn proxy() -> ServiceDefinition {
    const PING: NonZero<u16> = NonZero::new(8080).unwrap();
    let ping = Http { port: PING, path: const { HttpPath::from_static("/ping") } };
    ServiceDefinition { command: nev!["traefik".to_owned()], port: PING, ready: Ready::Probe { probe: Probe::Http(ping), .. }, stop: Stop { .. }, .. }
}

fn kept(ports: &[(NonZero<u16>, u16)]) -> BTreeMap<NonZero<u16>, NonZero<u16>> { ports.iter().filter_map(|&(container, host)| Some((container, NonZero::new(host)?))).collect() }

fn formed<'record>(instance: &str, category: ServiceKind, member: Member, units: NEVec<ServiceDefinition>, ports: &'record BTreeMap<NonZero<u16>, NonZero<u16>>) -> Result<Formed<'record>, Failure> {
    Ok(Formed { instance: Name::try_new(instance)?, image: Image::resolve(member).selector(), category, member, services: units, ports })
}

fn assembled(
    home: &TempDir,
    project: &Project,
    formed: Vec<Formed<'_>>,
    containers: &[Container<Supervision<Start, Restart, NonZero<u16>>>],
) -> Result<Result<Vec<NEVec<Wanted>>, NEVec<DockerError>>, Failure> {
    let ports = fronts(&formed)?;
    let (flags, bytes) = listeners(ports.iter().map(|front| (&front.name, front.listen, front.upstream)))?;
    let (uid, gid) = USER;
    let upload = Upload { path: FRONTS.to_owned(), uid, gid, bytes: bytes.into(), .. };
    Ok(parts(
        project,
        formed,
        containers,
        &Daemon { platform: platform("amd64")?, store: Store::Containerd, loopback: true, gateway: Gateway::Bridge(BRIDGE.into()), info: SystemInfo::default(), version: SystemVersion::default() },
        &flags,
        &upload,
        PartLifetime::Session(EngineHome::User(home.path())),
    ))
}

fn parted(
    home: &TempDir,
    instance: &str,
    units: NEVec<ServiceDefinition>,
    ports: &[(NonZero<u16>, u16)],
    containers: &[Container<Supervision<Start, Restart, NonZero<u16>>>],
) -> Result<Result<NEVec<Wanted>, NEVec<DockerError>>, Failure> {
    let ports = kept(ports);
    match assembled(home, &tools()?, vec![formed(instance, ServiceKind::Cache, Member::Valkey, units, &ports)?], containers)? {
        Ok(machines) => Ok(Ok(machines.into_iter().next().ok_or(Failure::Machineless)?)),
        Err(refusals) => Ok(Err(refusals)),
    }
}

// --- [BODIES]

#[test]
fn service_units_keep_their_own_ports_mounts_and_readiness() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let pool = pooler();
    let files = pool.uploads.clone();
    let units = Vec::from(parted(&home, "cache", nev![server(), pool], &[(SERVED, 49155), (POOLED, 49156)], &[])??);
    let [database, proxy] = units.as_slice() else { return Err(Failure::Machineless) };
    let image = Image::resolve(Member::Valkey).selector();
    let fingerprint = SessionHome::new(EngineHome::User(home.path()))?.to_string();
    let digest = image.digest.to_string();
    for (unit, alias, port, published, stop) in [(database, "cache", SERVED, "49155", 30), (proxy, "cache-pooler", POOLED, "49156", 10)] {
        let body = &unit.body;
        let host = body.host_config.as_ref().ok_or(Failure::Machineless)?;
        let bindings = host.port_bindings.as_ref().and_then(|ports| ports.get(&format!("{port}/tcp"))).and_then(Option::as_deref);
        assert_matches!(bindings, Some([binding]) if binding.host_ip.as_deref() == Some("127.0.0.1") && binding.host_port.as_deref() == Some(published));
        assert_eq!(unit.name, format!("zirbana.{PROJECT}.{alias}"));
        assert_eq!(unit.image, image);
        let gate = Gate { within: Ready::within(), probe: Probe::Tcp(port) };
        assert_eq!(unit.gate, Some(gate.clone()));
        assert_eq!(body.stop_timeout, Some(stop));
        assert_eq!(host.auto_remove, Some(true));
        assert_eq!(host.log_config, Some(logs()));
        let labels = body.labels.as_ref().ok_or(Failure::Machineless)?;
        let persisted = labels.get("zirbana.probe").map(|probe| probe.parse::<Ready<NonZero<u16>>>()).transpose()?;
        assert_eq!(persisted, Some(Ready::Probe { within: gate.within, probe: gate.probe }), "readiness restored for {alias}");
        for (key, expected) in [
            ("zirbana.project", PROJECT),
            ("zirbana.home", &fingerprint),
            ("zirbana.session", PROJECT),
            ("zirbana.name", &format!("container:{alias}")),
            ("zirbana.lifetime", "ephemeral"),
            ("zirbana.engine", env!("CARGO_PKG_VERSION")),
            ("zirbana.image", &digest),
        ] {
            assert_eq!(labels.get(key).map(String::as_str), Some(expected), "{alias}'s {key}");
        }
    }
    let main = database.body.labels.as_ref().ok_or(Failure::Machineless)?;
    let side = proxy.body.labels.as_ref().ok_or(Failure::Machineless)?;
    assert_eq!([main, side].map(|labels| labels.get("zirbana.member").map(String::as_str)), [Some("valkey"), None]);
    let mounts = database.body.host_config.as_ref().and_then(|host| host.mounts.as_deref());
    assert_matches!(mounts, Some([mount]) if mount.source.as_deref() == Some("zirbana.tools.local.cache") && mount.target.as_deref() == Some("/data"));
    assert!(proxy.body.host_config.as_ref().is_some_and(|host| host.mounts.is_none()));
    assert_eq!(database.body.stop_signal.as_deref(), Some("SIGINT"));
    assert_eq!(proxy.body.user.as_deref(), Some("valkey"));
    assert_eq!(database.uploads, Vec::new());
    assert_eq!(proxy.uploads, files);
    Ok(())
}

#[test]
fn object_stores_share_the_proxy_with_independent_networks_listeners_and_upstreams() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let (stored, archived, none) = (kept(&[(S3, 49160)]), kept(&[(S3, 49161)]), BTreeMap::new());
    let formed = vec![
        formed("object-storage", ServiceKind::ObjectStorage, Member::Seaweedfs, nev![storage()], &stored)?,
        formed("archive", ServiceKind::ObjectStorage, Member::Seaweedfs, nev![storage()], &archived)?,
        formed("reverse-proxy", ServiceKind::ReverseProxy, Member::Traefik, nev![proxy()], &none)?,
    ];
    let assembled = assembled(&home, &tools()?, formed, &[])??;
    let [primary, secondary, proxy] = assembled.as_slice() else { return Err(Failure::Containers(assembled.len())) };
    let requested = [("object-storage", "49160", primary.first()), ("archive", "49161", secondary.first())];
    let proxy = proxy.first();
    let networks = |unit: &Wanted| unit.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flat_map(HashMap::keys)).cloned().collect::<BTreeSet<_>>();
    let backend_networks = requested.iter().map(|(name, _, _)| format!("zirbana.{PROJECT}.{name}"));
    assert_eq!(networks(proxy), backend_networks.chain([format!("zirbana.{PROJECT}")]).collect());
    let command = proxy.body.cmd.as_deref().unwrap_or_default();
    let ports = proxy.body.host_config.as_ref().and_then(|host| host.port_bindings.as_ref()).ok_or(Failure::Unfronted)?;
    let [upload] = proxy.uploads.as_slice() else { return Err(Failure::Unfronted) };
    assert_eq!((upload.path, upload.uid, upload.gid), ("/etc/traefik/dynamic/fronts.toml", 0, 0));
    let config: Value = toml::from_slice(upload.bytes.expose_secret())?;
    assert_eq!(ports.len(), 2, "one published port for each backend");
    for (name, port, backend) in requested {
        let network = format!("zirbana.{PROJECT}.{name}");
        let host = backend.body.host_config.as_ref().ok_or(Failure::Machineless)?;
        assert_eq!(
            (backend.name.as_str(), networks(backend), host.network_mode.as_deref(), host.port_bindings.as_ref()),
            (network.as_str(), BTreeSet::from([network.clone()]), Some(network.as_str()), None)
        );
        let option = format!("--entryPoints.{name}.address=:");
        let listener = command.iter().filter_map(|arg| arg.strip_prefix(&option)).collect::<Vec<_>>();
        assert_eq!(listener, [port], "{name}'s listener");
        for flag in [format!("--entryPoints.{name}.http.sanitizePath=false"), format!("--entryPoints.{name}.transport.respondingTimeouts.readTimeout=0s")] {
            assert!(command.contains(&flag), "{name} must pass object paths through and accept streaming writes");
        }
        let bindings = ports.get(&format!("{port}/tcp")).and_then(Option::as_deref);
        assert_matches!(bindings, Some([binding]) if binding.host_ip.as_deref() == Some("127.0.0.1") && binding.host_port.as_deref() == Some(port), "{name}'s published port");
        let writes = format!("{name}_writes");
        let upstreams = config.pointer(&format!("/http/services/{name}/loadBalancer/servers"));
        let router = config.pointer(&format!("/http/routers/{writes}")).ok_or(Failure::Unfronted)?;
        let wildcard = config.pointer(&format!("/http/middlewares/{writes}/headers/customRequestHeaders/If-None-Match")).and_then(Value::as_str);
        assert_eq!(
            (upstreams, router.get("service").and_then(Value::as_str), router.get("entryPoints"), router.get("middlewares"), router.get("rule"), router.get("priority"), wildcard),
            (
                Some(&json!([{"url":format!("http://{name}:8333")}])),
                Some(name),
                Some(&json!([name])),
                Some(&json!([writes])),
                Some(&json!("Method(`PUT`) || Method(`POST`)")),
                Some(&json!(2)),
                Some("*")
            ),
            "{name}'s write route"
        );
    }
    Ok(())
}

#[test]
fn part_is_refused_where_a_unit_has_no_kept_port_a_declared_name_or_too_long_a_name() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let unported = nev![InstancePort { instance: Name::try_new("cache")?, port: SERVED }, InstancePort { instance: Name::try_new("cache-pooler")?, port: POOLED }];
    let got = parted(&home, "cache", nev![server(), pooler()], &[], &[])?;
    assert_matches!(got, Err(failures) if matches!(failures.split_first(), (DockerError::Unported { ports }, []) if *ports == unported), "both ports kept by no record");
    let thing = |kind, name: &str| Name::try_new(name).map(move |named| Subject::Thing { kind, name: named });
    let duplicate = nev![Refusal::Duplicate { subject: thing(Kind::Container, "cache-pooler")?, by: nebts![thing(Kind::Container, "cache-pooler")?, thing(Kind::Instance, "cache")?] }];
    assert_matches!(
        parted(&home, "cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[row("cache-pooler", "", Os::Linux)?, row("cache-replica", "", Os::Linux)?])?,
        Err(failures) if matches!(failures.split_first(), (DockerError::Refused(refused), []) if *refused == duplicate),
        "a declared container under the pooler's name, and one under no name of the part"
    );
    let long = nev![Refusal::Value { rule: Rule::Name, found: format!("{}-pooler", "c".repeat(57)) }];
    assert_matches!(
        parted(&home, &"c".repeat(57), nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[])?,
        Err(failures) if matches!(failures.split_first(), (DockerError::Refused(refused), []) if *refused == long),
        "an instance of 57 letters, whose pooler's name holds 64"
    );
    Ok(())
}

#[test]
fn part_printed_for_debugging_names_its_variables_and_shows_none_of_their_secrets() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let first = parted(&home, "cache", nev![server()], &[(SERVED, 49155)], &[])??;
    let second = parted(
        &home,
        "cache",
        nev![ServiceDefinition { env: BTreeMap::from([(Generated::Password, ("VALKEYCLI_AUTH", SecretString::from("another-fixture-password")))]), ..server() }],
        &[(SERVED, 49155)],
        &[],
    )??;
    let fetch = |wanted: &Wanted| wanted.body.env.clone().unwrap_or_default();
    assert_eq!([fetch(first.first()), fetch(second.first())], [vec![format!("VALKEYCLI_AUTH={PASSWORD}")], vec!["VALKEYCLI_AUTH=another-fixture-password".to_owned()]]);
    let print = |wanted: &Wanted| format!("{wanted:?}");
    [first.first(), second.first()].into_iter().for_each(|container| {
        let rendered = print(container);
        assert!(rendered.contains("VALKEYCLI_AUTH"));
        assert!(!rendered.contains(PASSWORD) && !rendered.contains("another-fixture-password"));
    });
    Ok(())
}

// --- [PLANS]

fn created_networks(steps: Steps) -> impl Iterator<Item = NetworkCreateRequest> {
    steps.prepared.into_iter().filter_map(|change| match change {
        Change::CreateNetwork(network) => Some(*network),
        _ => None,
    })
}

#[test]
fn parts_start_unit_by_unit_once_every_container_and_first_unit_is_ready() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let search = search("", Os::Linux)?;
    let cache = parted(&home, "cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[])??;
    let queue = parted(&home, "queue", nev![server()], &[(SERVED, 49157)], &[])??;
    let valkey = Image::resolve(Member::Valkey);
    let fingerprint = SessionHome::new(EngineHome::User(home.path()))?.to_string();
    let volume = |instance: &str| {
        let identity = format!("container:{instance}");
        let owner = labels([
            ("zirbana.project", PROJECT),
            ("zirbana.name", identity.as_str()),
            ("zirbana.session", PROJECT),
            ("zirbana.engine", env!("CARGO_PKG_VERSION")),
            ("zirbana.home", fingerprint.as_str()),
        ]);
        Change::CreateVolume { name: format!("zirbana.tools.local.{instance}"), body: Box::new(VolumeCreateRequest { labels: Some(owner), ..VolumeCreateRequest::default() }) }
    };
    let first = Image::from_reference(IMAGE, "sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081");
    let helper = Image::from_reference(PIN, readiness::DIGEST);
    let pulls = vec![first.clone(), valkey.clone(), helper];
    let want = Steps {
        prepared: vec![volume("cache"), volume("queue")],
        waves: vec![
            vec![Change::Create(Box::new(cache.first().clone())), Change::Create(Box::new(queue.first().clone())), Change::Create(Box::new(search.clone()))],
            vec![Change::Create(Box::new(cache.last().clone()))],
        ],
        dependencies: zirbana_docker::rollout::Dependencies { previous: BTreeMap::from([(cache.last().name.clone(), cache.first().name.clone())]), ..zirbana_docker::rollout::Dependencies::default() },
        ..Steps::default()
    };
    let parts = [cache, queue];
    let steps = planned(&tools()?, slice::from_ref(&search), &parts, &ProjectObservation { networks: vec![owned()], ..ProjectObservation::default() })?;
    let acquired = select_acquisitions(&steps, [&first, &valkey]);
    assert_eq!((acquired, steps), (pulls, want), "`search`, `cache` of two units, and `queue` of one");
    Ok(())
}

#[test]
fn part_volume_is_kept_where_its_project_holds_it_and_refuses_the_plan_where_another_does() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let cache = parted(&home, "cache", nev![server()], &[(SERVED, 49155)], &[])??;
    let fingerprint = SessionHome::new(EngineHome::User(home.path()))?.to_string();
    let network = Network {
        labels: Some(labels([("zirbana.project", PROJECT), ("zirbana.session", PROJECT), ("zirbana.engine", env!("CARGO_PKG_VERSION")), ("zirbana.home", fingerprint.as_str())])),
        ..owned()
    };
    let held = |pairs: HashMap<String, String>| Volume { name: "zirbana.tools.local.cache".to_owned(), labels: pairs, ..Volume::default() };
    let own = held(labels([("zirbana.project", PROJECT), ("zirbana.name", "container:cache")]));
    let valkey = Image::resolve(Member::Valkey);
    let pulls = vec![valkey.clone(), Image::from_reference(PIN, readiness::DIGEST)];
    let steps = planned(&tools()?, &[], slice::from_ref(&cache), &ProjectObservation { networks: vec![network.clone()], volumes: vec![own], ..ProjectObservation::default() })?;
    assert_eq!((select_acquisitions(&steps, [&valkey]), steps.prepared), (pulls, Vec::new()), "the volume its project holds takes no create");
    let want = nev![Held { name: "zirbana.tools.local.cache".to_owned(), holder: Holder::Volume }];
    for other in [
        held(HashMap::new()),
        held(labels([("zirbana.project", PROJECT), ("zirbana.name", "container:worker")])),
        held(labels([("zirbana.project", PROJECT), ("zirbana.name", "container:cache"), ("zirbana.home", "another-session-home")])),
    ] {
        let observed = ProjectObservation { networks: vec![network.clone()], volumes: vec![other], ..ProjectObservation::default() };
        assert_matches!(planned(&tools()?, &[], slice::from_ref(&cache), &observed), Err(DockerError::Held(refused)) if refused == want);
    }
    Ok(())
}

#[test]
fn a_network_is_scoped_to_a_session_only_when_every_part_has_that_session() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let cache = parted(&home, "cache", nev![server()], &[(SERVED, 49155)], &[])??;
    let created = |steps| created_networks(steps).filter_map(|network| network.labels).collect::<Vec<_>>();
    let session_home = SessionHome::new(EngineHome::User(home.path()))?;
    let fingerprint = session_home.to_string();
    let (laptop, ports) = (Project::Fixture { label: read::<LeaseKey>(br#""laptop""#)?, home: Some(session_home), scope: None }, kept(&[(SERVED, 49155)]));
    let fixture_project = format!("fixture.laptop.{fingerprint}");
    let sessioned = |project, session| labels([("zirbana.project", project), ("zirbana.session", session), ("zirbana.engine", env!("CARGO_PKG_VERSION")), ("zirbana.home", fingerprint.as_str())]);
    let held = assembled(&home, &laptop, vec![formed("cache", ServiceKind::Cache, Member::Valkey, nev![server()], &ports)?], &[])??;
    let fixture = planned(&laptop, &[], &held, &ProjectObservation::default())?;
    assert_eq!(created(fixture), [sessioned(&fixture_project, "laptop")], "a fixture's project of one part, which its session holds");
    let alone = planned(&tools()?, &[], slice::from_ref(&cache), &ProjectObservation::default())?;
    assert_eq!(created(alone), [sessioned(PROJECT, PROJECT)], "a backend's project of one session-held part");
    let row = search("", Os::Linux)?;
    let joined = planned(&tools()?, slice::from_ref(&row), slice::from_ref(&cache), &ProjectObservation::default())?;
    assert_eq!(created(joined), [labels([("zirbana.project", PROJECT)])], "a backend's project a row joins beside its part");
    Ok(())
}

#[test]
fn object_storage_network_is_made_under_the_session_its_parts_share_and_left_while_a_session_held_part_joins_it() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let (stored, none) = (kept(&[(S3, 49160)]), BTreeMap::new());
    let formed = vec![
        formed("object-storage", ServiceKind::ObjectStorage, Member::Seaweedfs, nev![storage()], &stored)?,
        formed("reverse-proxy", ServiceKind::ReverseProxy, Member::Traefik, nev![proxy()], &none)?,
    ];
    let made = assembled(&home, &tools()?, formed, &[])??;
    let created = created_networks(planned(&tools()?, &[], &made, &ProjectObservation::default())?).map(|network| (network.name, network.labels));
    let fingerprint = SessionHome::new(EngineHome::User(home.path()))?.to_string();
    let sessioned = labels([("zirbana.project", PROJECT), ("zirbana.session", PROJECT), ("zirbana.engine", env!("CARGO_PKG_VERSION")), ("zirbana.home", fingerprint.as_str())]);
    let want = BTreeMap::from([("zirbana.tools.local".to_owned(), Some(sessioned.clone())), ("zirbana.tools.local.object-storage".to_owned(), Some(sessioned))]);
    assert_eq!(created.collect::<BTreeMap<_, _>>(), want, "the project's network and object storage's own");
    let fronted = Network { name: Some("zirbana.tools.local.object-storage".to_owned()), id: Some("storage-bridge".to_owned()), ..owned() };
    let storage = made.first().map(|machine| holding(machine.first())).ok_or(Failure::Containers(0))?;
    let held = planned(&tools()?, &[], &[], &ProjectObservation { containers: vec![storage], networks: vec![owned(), fronted.clone()], ..ProjectObservation::default() })?;
    assert_eq!(
        held.cleared,
        [Change::RemoveNetwork { name: "zirbana.tools.local".to_owned(), id: "project-bridge".to_owned() }],
        "object storage running under `up` keeps its own network, which its session holds, and no container joins the project's"
    );
    let ended = planned(&tools()?, &[], &[], &ProjectObservation { networks: vec![owned(), fronted], ..ProjectObservation::default() })?;
    let removed =
        [("zirbana.tools.local", "project-bridge"), ("zirbana.tools.local.object-storage", "storage-bridge")].map(|(name, id)| Change::RemoveNetwork { name: name.to_owned(), id: id.to_owned() });
    assert_eq!(ended.cleared, removed, "no container left once its session ended");
    Ok(())
}

#[test]
fn port_discovery_includes_stopped_reservations_and_live_engine_assignments() -> Result<(), Failure> {
    let held: [ContainerInspectResponse; 2] = serde_path_to_error::deserialize(json!([
        {
            "Id": "stopped-db",
            "State": {"Running": false},
            "HostConfig": {"PortBindings": {"5432/tcp":[{"HostIp":"127.0.0.1","HostPort":"49155"}]}},
            "NetworkSettings": {"Ports": {"5432/tcp":null}}
        },
        {
            "Id":"running-app",
            "State":{"Running":true},
            "HostConfig":{"PortBindings":{"8080/tcp":[{"HostIp":"","HostPort":""}]}},
            "NetworkSettings":{"Ports":{
                "8080/tcp":[{"HostIp":"0.0.0.0","HostPort":"49156"},{"HostIp":"::","HostPort":"49156"}],
                "8443/tcp":null
            }}
        }
    ]))?;
    assert_eq!(published(&held).into_iter().map(NonZero::get).collect::<Vec<_>>(), [49155, 49156]);
    Ok(())
}
