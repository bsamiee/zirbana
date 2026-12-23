use core::assert_matches;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::slice;

use bollard::models::{ContainerInspectResponse, Network, NetworkCreateRequest, SystemInfo, SystemVersion, Volume, VolumeCreateRequest};
use nonempty_collections::{NEVec, nebts, nev};
use secrecy::SecretString;
use serde_json::json;
use tempfile::TempDir;
use zirbana::app::process::{Http, HttpPath, Probe, Ready, Restart, Signal, Start, Stop, Supervision};
use zirbana::container::Container;
use zirbana::errors::{Refusal, Rule, Subject};
use zirbana::host::Os;
use zirbana::host::paths::EngineHome;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::Kind;
use zirbana::service::ServiceKind;
use zirbana_deployment::containers::pinned;
use zirbana_deployment::ingress::proxies::listeners;
use zirbana_deployment::ownership::{fixture, home_identity, session};
use zirbana_deployment::services::assembly::{Formed, PartLifetime, fronts, parts};
use zirbana_deployment::services::definitions::ServiceDefinition;
use zirbana_deployment::services::definitions::traefik::{FRONTS, USER};
use zirbana_deployment::{DeploymentError, DriverError};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::probe_image;
use zirbana_docker::containers::ports::published;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Dependencies, Plan};
use zirbana_docker::{Conflict, ConflictOwner, ContainerSpec, Daemon, DockerError, Gateway, ImageReference, ImageStore, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, InstancePort, Member};

use super::{BRIDGE, Failure, IMAGE, PROJECT, holding, labels, owned, platform, row, search, tools};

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
    Ok(Formed { instance: Name::try_new(instance)?, image: ImageReference::from(&pinned(member.image())), category, member, services: units, ports })
}

fn assembled(
    home: &TempDir,
    project: &Project,
    formed: Vec<Formed<'_>>,
    containers: &[Container<Supervision<Start, Restart, NonZero<u16>>>],
) -> Result<Result<Vec<NEVec<ContainerSpec>>, DeploymentError>, Failure> {
    let ports = fronts(&formed)?;
    let (flags, bytes) = listeners(ports.iter().map(|front| (&front.name, front.listen, front.upstream)))?;
    let (uid, gid) = USER;
    let upload = Upload { path: FRONTS.to_owned(), uid, gid, bytes: bytes.into(), .. };
    Ok(parts(
        project,
        formed,
        containers,
        &Daemon {
            platform: platform("amd64")?,
            store: ImageStore::Containerd,
            insecure_loopback: true,
            gateway: Gateway::Bridge(BRIDGE.into()),
            info: SystemInfo::default(),
            version: SystemVersion::default(),
        },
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
) -> Result<Result<NEVec<ContainerSpec>, DeploymentError>, Failure> {
    let ports = kept(ports);
    match assembled(home, &tools()?, vec![formed(instance, ServiceKind::Cache, Member::Valkey, units, &ports)?], containers)? {
        Ok(machines) => Ok(Ok(machines.into_iter().next().ok_or(Failure::Machineless)?)),
        Err(refusals) => Ok(Err(refusals)),
    }
}

fn refusal(failure: &DeploymentError) -> Option<&PlanError> {
    let DeploymentError::Driver(errors) = failure else { return None };
    match errors.split_first() {
        (DriverError::Plan(refused), []) => Some(refused),
        _ => None,
    }
}

fn fingerprint(home: &TempDir) -> Result<String, Failure> { Ok(home_identity(EngineHome::User(home.path()))?) }

// --- [BODIES]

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
    let networks = |unit: &ContainerSpec| unit.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flat_map(HashMap::keys)).cloned().collect::<BTreeSet<_>>();
    let backend_networks = requested.iter().map(|(name, _, _)| format!("zirbana.{PROJECT}.{name}"));
    assert_eq!(networks(proxy), backend_networks.chain([format!("zirbana.{PROJECT}")]).collect());
    let command = proxy.body.cmd.as_deref().unwrap_or_default();
    let ports = proxy.body.host_config.as_ref().and_then(|host| host.port_bindings.as_ref()).ok_or(Failure::Unfronted)?;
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
        let bindings = ports.get(&format!("{port}/tcp")).and_then(Option::as_deref);
        assert_matches!(bindings, Some([binding]) if binding.host_ip.as_deref() == Some("127.0.0.1") && binding.host_port.as_deref() == Some(port), "{name}'s published port");
    }
    Ok(())
}

#[test]
fn part_is_refused_where_a_unit_has_no_kept_port_a_declared_name_or_too_long_a_name() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let unported = nev![InstancePort { instance: Name::try_new("cache")?, port: SERVED }, InstancePort { instance: Name::try_new("cache-pooler")?, port: POOLED }];
    let got = parted(&home, "cache", nev![server(), pooler()], &[], &[])?;
    assert_matches!(got, Err(failures) if matches!(refusal(&failures), Some(PlanError::Unported { ports }) if *ports == unported), "both ports kept by no record");
    let thing = |kind, name: &str| Name::try_new(name).map(move |named| Subject::Thing { kind, name: named });
    let duplicate = nev![Refusal::Duplicate { subject: thing(Kind::Container, "cache-pooler")?, by: nebts![thing(Kind::Container, "cache-pooler")?, thing(Kind::Instance, "cache")?] }];
    assert_matches!(
        parted(&home, "cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[row("cache-pooler", "", Os::Linux)?, row("cache-replica", "", Os::Linux)?])?,
        Err(failures) if matches!(refusal(&failures), Some(PlanError::Refused(refused)) if *refused == duplicate),
        "a declared container under the pooler's name, and one under no name of the part"
    );
    let long = nev![Refusal::Value { rule: Rule::Name, found: format!("{}-pooler", "c".repeat(57)) }];
    assert_matches!(
        parted(&home, &"c".repeat(57), nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[])?,
        Err(failures) if matches!(refusal(&failures), Some(PlanError::Refused(refused)) if *refused == long),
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
    let fetch = |wanted: &ContainerSpec| wanted.body.env.clone().unwrap_or_default();
    assert_eq!([fetch(first.first()), fetch(second.first())], [vec![format!("VALKEYCLI_AUTH={PASSWORD}")], vec!["VALKEYCLI_AUTH=another-fixture-password".to_owned()]]);
    let print = |wanted: &ContainerSpec| format!("{wanted:?}");
    [first.first(), second.first()].into_iter().for_each(|container| {
        let rendered = print(container);
        assert!(rendered.contains("VALKEYCLI_AUTH"));
        assert!(!rendered.contains(PASSWORD) && !rendered.contains("another-fixture-password"));
    });
    Ok(())
}

// --- [PLANS]

fn created_networks(plan: Plan) -> impl Iterator<Item = NetworkCreateRequest> {
    plan.create.into_iter().filter_map(|change| match change {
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
    let valkey = pinned(Member::Valkey.image());
    let fingerprint = fingerprint(&home)?;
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
    let first = super::pinned(IMAGE)?;
    let helper = probe_image()?;
    let pulls = vec![first.clone(), valkey.clone(), helper];
    let want = Plan {
        create: vec![volume("cache"), volume("queue")],
        levels: vec![
            vec![Change::Create(Box::new(cache.first().clone())), Change::Create(Box::new(queue.first().clone())), Change::Create(Box::new(search.clone()))],
            vec![Change::Create(Box::new(cache.last().clone()))],
        ],
        dependencies: Dependencies { previous: BTreeMap::from([(cache.last().name.clone(), cache.first().name.clone())]), ..Dependencies::default() },
        ..Plan::default()
    };
    let parts = [cache, queue];
    let plan = Plan::new(&tools()?, slice::from_ref(&search), &parts, &Observation { networks: vec![owned()], ..Observation::default() })?;
    assert_eq!((plan.images([&first, &valkey])?, plan), (pulls, want), "`search`, `cache` of two units, and `queue` of one");
    Ok(())
}

#[test]
fn part_volume_is_kept_where_its_project_holds_it_and_refuses_the_plan_where_another_does() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let cache = parted(&home, "cache", nev![server()], &[(SERVED, 49155)], &[])??;
    let fingerprint = fingerprint(&home)?;
    let network = Network {
        labels: Some(labels([("zirbana.project", PROJECT), ("zirbana.session", PROJECT), ("zirbana.engine", env!("CARGO_PKG_VERSION")), ("zirbana.home", fingerprint.as_str())])),
        ..owned()
    };
    let held = |pairs: HashMap<String, String>| Volume { name: "zirbana.tools.local.cache".to_owned(), labels: pairs, ..Volume::default() };
    let own = held(labels([("zirbana.project", PROJECT), ("zirbana.name", "container:cache")]));
    let valkey = pinned(Member::Valkey.image());
    let pulls = vec![valkey.clone(), probe_image()?];
    let plan = Plan::new(&tools()?, &[], slice::from_ref(&cache), &Observation { networks: vec![network.clone()], volumes: vec![own], ..Observation::default() })?;
    assert_eq!((plan.images([&valkey])?, plan.create), (pulls, Vec::new()), "the volume its project holds takes no create");
    let want = nev![Conflict { name: "zirbana.tools.local.cache".to_owned(), owner: ConflictOwner::Volume }];
    for other in [
        held(HashMap::new()),
        held(labels([("zirbana.project", PROJECT), ("zirbana.name", "container:worker")])),
        held(labels([("zirbana.project", PROJECT), ("zirbana.name", "container:cache"), ("zirbana.home", "another-session-home")])),
    ] {
        let observed = Observation { networks: vec![network.clone()], volumes: vec![other], ..Observation::default() };
        assert_matches!(Plan::new(&tools()?, &[], slice::from_ref(&cache), &observed), Err(DockerError::Conflict(refused)) if refused == want);
    }
    Ok(())
}

#[test]
fn a_network_is_scoped_to_a_session_only_when_every_part_has_that_session() -> Result<(), Failure> {
    let home = TempDir::new()?;
    let cache = parted(&home, "cache", nev![server()], &[(SERVED, 49155)], &[])??;
    let created = |plan| created_networks(plan).filter_map(|network| network.labels).collect::<Vec<_>>();
    let fingerprint = fingerprint(&home)?;
    let (laptop, ports) = (fixture(session(EngineHome::User(home.path()), "laptop")?, None), kept(&[(SERVED, 49155)]));
    let fixture_project = format!("fixture.laptop.{fingerprint}");
    let sessioned = |project, session| labels([("zirbana.project", project), ("zirbana.session", session), ("zirbana.engine", env!("CARGO_PKG_VERSION")), ("zirbana.home", fingerprint.as_str())]);
    let held = assembled(&home, &laptop, vec![formed("cache", ServiceKind::Cache, Member::Valkey, nev![server()], &ports)?], &[])??;
    let leased = Plan::new(&laptop, &[], &held, &Observation::default())?;
    assert_eq!(created(leased), [sessioned(&fixture_project, "laptop")], "a fixture's project of one part, which its session holds");
    let alone = Plan::new(&tools()?, &[], slice::from_ref(&cache), &Observation::default())?;
    assert_eq!(created(alone), [sessioned(PROJECT, PROJECT)], "a backend's project of one session-held part");
    let row = search("", Os::Linux)?;
    let joined = Plan::new(&tools()?, slice::from_ref(&row), slice::from_ref(&cache), &Observation::default())?;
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
    let created = created_networks(Plan::new(&tools()?, &[], &made, &Observation::default())?).map(|network| (network.name, network.labels));
    let fingerprint = fingerprint(&home)?;
    let sessioned = labels([("zirbana.project", PROJECT), ("zirbana.session", PROJECT), ("zirbana.engine", env!("CARGO_PKG_VERSION")), ("zirbana.home", fingerprint.as_str())]);
    let want = BTreeMap::from([("zirbana.tools.local".to_owned(), Some(sessioned.clone())), ("zirbana.tools.local.object-storage".to_owned(), Some(sessioned))]);
    assert_eq!(created.collect::<BTreeMap<_, _>>(), want, "the project's network and object storage's own");
    let fronted = Network { name: Some("zirbana.tools.local.object-storage".to_owned()), id: Some("storage-bridge".to_owned()), ..owned() };
    let storage = made.first().map(|machine| holding(machine.first())).transpose()?.ok_or(Failure::Containers(0))?;
    let held = Plan::new(&tools()?, &[], &[], &Observation { containers: vec![storage], networks: vec![owned(), fronted.clone()], ..Observation::default() })?;
    assert_eq!(
        held.remove,
        [Change::RemoveNetwork { name: "zirbana.tools.local".to_owned(), id: "project-bridge".to_owned() }],
        "object storage running under `up` keeps its own network, which its session holds, and no container joins the project's"
    );
    let ended = Plan::new(&tools()?, &[], &[], &Observation { networks: vec![owned(), fronted], ..Observation::default() })?;
    let removed =
        [("zirbana.tools.local", "project-bridge"), ("zirbana.tools.local.object-storage", "storage-bridge")].map(|(name, id)| Change::RemoveNetwork { name: name.to_owned(), id: id.to_owned() });
    assert_eq!(ended.remove, removed, "no container left once its session ended");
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
