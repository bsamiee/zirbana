use core::num::NonZero;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::slice;

use bollard_stubs::models::{
    ContainerCreateBody, EndpointSettings, HealthConfig, HostConfig, Mount, MountType, Network, NetworkCreateRequest, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum, Volume,
    VolumeCreateRequest,
};
use nonempty_collections::{NEVec, nebts, nev};
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_docker::{Change, Daemon, DockerError, Formed, Gate, Gateway, Held, Holder, Project, ProjectObservation, Steps, Store, Wanted, config_hash, fronts, parts, planned, published};
use zirbana_document::traefik::FRONTS;
use zirbana_document::{
    Category, Container, Duration, Generated, Http, HttpPath, Keep, Kind, Label, Member, Name, Os, Probe, Ready, Refusal, Restart, Rule, Service, Signal, Start, Stop, Subject, Upload, read,
};
use zirbana_image::{Image, select_acquisitions};
use zirbana_plan::{Front, InstancePort};
use zirbana_shares::traefik::fronted;

use crate::body::{BRIDGE, Failure, IMAGE, PIN, PROJECT, holding, labels, logs, owned, platform, row, search, tools};

// --- [CONSTANTS] -----------------------------------------------------------------------

const PASSWORD: &str = "k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0";

const SERVED: NonZero<u16> = NonZero::new(6379).unwrap();

const POOLED: NonZero<u16> = NonZero::new(6380).unwrap();

const S3: NonZero<u16> = NonZero::new(8333).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn server() -> Service {
    Service {
        command: nev!["valkey-server".to_owned()],
        env: BTreeMap::from([(Generated::Password, ("VALKEYCLI_AUTH", SecretString::from(PASSWORD)))]),
        port: SERVED,
        volume: Some("/data"),
        ready: Ready::Probe { probe: Probe::Tcp(SERVED), .. },
        stop: Stop { signal: Some(Signal::Int), within: Duration::from_secs(const { NonZero::new(30).unwrap() }) },
        ..
    }
}

fn pooler() -> Service {
    Service {
        name: Some("pooler"),
        command: nev!["pooler".to_owned()],
        user: Some("valkey"),
        port: POOLED,
        ready: Ready::Probe { probe: Probe::Tcp(POOLED), .. },
        stop: Stop { .. },
        uploads: vec![Upload { path: "/etc/pooler/users.txt", uid: 70, gid: 71, bytes: b"ab".to_vec().into() }],
        ..
    }
}

fn storage() -> Service { Service { command: nev!["weed".to_owned()], port: S3, ready: Ready::Probe { probe: Probe::Tcp(S3), .. }, stop: Stop { .. }, .. } }

fn proxy() -> Service {
    const PING: NonZero<u16> = NonZero::new(8080).unwrap();
    let ping = Http { port: PING, path: const { HttpPath::from_static("/ping") } };
    Service { command: nev!["traefik".to_owned()], port: PING, ready: Ready::Probe { probe: Probe::Http(ping), .. }, stop: Stop { .. }, .. }
}

fn kept(ports: &[(NonZero<u16>, u16)]) -> BTreeMap<NonZero<u16>, NonZero<u16>> { ports.iter().filter_map(|&(container, host)| Some((container, NonZero::new(host)?))).collect() }

fn formed<'record>(instance: &str, category: Category, member: Member, units: NEVec<Service>, ports: &'record BTreeMap<NonZero<u16>, NonZero<u16>>) -> Result<Formed<'record>, Failure> {
    Ok(Formed { instance: Name::try_new(instance)?, image: Image::resolve(member).selector(), category, member, services: units, ports })
}

fn assembled(project: &Project, formed: Vec<Formed<'_>>, containers: &[Container<Keep<Start, Restart, NonZero<u16>>>]) -> Result<Result<Vec<NEVec<Wanted>>, NEVec<DockerError>>, Failure> {
    let fronts = fronts(&formed)?;
    let fronting = fronts.iter().map(|(name, port)| Front { name, port: *port }).collect::<Vec<_>>();
    let (flags, upload) = fronted(&fronting)?;
    Ok(parts(project, formed, containers, &Daemon { platform: platform("amd64")?, store: Store::Containerd, loopback: true, gateway: Gateway::Bridge(BRIDGE) }, &flags, &upload))
}

fn parted(
    instance: &str,
    units: NEVec<Service>,
    ports: &[(NonZero<u16>, u16)],
    containers: &[Container<Keep<Start, Restart, NonZero<u16>>>],
) -> Result<Result<NEVec<Wanted>, NEVec<DockerError>>, Failure> {
    let ports = kept(ports);
    match assembled(&tools()?, vec![formed(instance, Category::Cache, Member::Valkey, units, &ports)?], containers)? {
        Ok(machines) => Ok(Ok(machines.into_iter().next().ok_or(Failure::Machineless)?)),
        Err(refusals) => Ok(Err(refusals)),
    }
}

// --- [BODIES]

#[test]
fn each_unit_reaches_docker_under_its_alias_with_its_kept_port_its_stop_and_its_files() -> Result<(), Failure> {
    let valkey = Image::resolve(Member::Valkey);
    let hashed = |body: ContainerCreateBody, labelled: HashMap<String, String>| -> Result<ContainerCreateBody, Failure> {
        let hash = config_hash(&body)?;
        Ok(ContainerCreateBody { labels: Some(iter::chain(labelled, [("zirbana.config-hash".to_owned(), hash)]).collect()), ..body })
    };
    let body = |alias: &str, port: NonZero<u16>, host: u16, mounts: Option<Vec<Mount>>| ContainerCreateBody {
        image: Some(valkey.name.clone()),
        healthcheck: Some(HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() }),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(HashMap::from([("zirbana.tools.local".to_owned(), EndpointSettings { aliases: Some(vec![alias.to_owned()]), ..EndpointSettings::default() })])),
        }),
        host_config: Some(HostConfig {
            restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: Some(0) }),
            auto_remove: Some(true),
            log_config: Some(logs()),
            network_mode: Some("zirbana.tools.local".to_owned()),
            extra_hosts: Some(vec!["host.docker.internal:172.17.0.1".to_owned()]),
            mounts,
            port_bindings: Some(HashMap::from([(format!("{port}/tcp"), Some(vec![PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(host.to_string()) }]))])),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    let kept = |alias: &str| {
        let name = format!("container:{alias}");
        labels([
            ("zirbana.project", PROJECT),
            ("zirbana.name", name.as_str()),
            ("zirbana.image", valkey.digest.as_ref()),
            ("zirbana.lifetime", "ephemeral"),
            ("zirbana.session", PROJECT),
            ("zirbana.engine", env!("CARGO_PKG_VERSION")),
        ])
    };
    let volume = Mount { target: Some("/data".to_owned()), source: Some("zirbana.tools.local.cache".to_owned()), typ: Some(MountType::VOLUME), ..Mount::default() };
    let served = ContainerCreateBody {
        cmd: Some(vec!["valkey-server".to_owned()]),
        env: Some(vec![format!("VALKEYCLI_AUTH={PASSWORD}")]),
        exposed_ports: Some(vec!["6379/tcp".to_owned()]),
        stop_signal: Some("SIGINT".to_owned()),
        stop_timeout: Some(30),
        ..body("cache", SERVED, 49155, Some(vec![volume]))
    };
    let pooled = ContainerCreateBody {
        cmd: Some(vec!["pooler".to_owned()]),
        user: Some("valkey".to_owned()),
        exposed_ports: Some(vec!["6380/tcp".to_owned()]),
        stop_timeout: Some(10),
        ..body("cache-pooler", POOLED, 49156, None)
    };
    let uploads = iter::chain(kept("cache-pooler"), [("zirbana.uploads".to_owned(), "1a4cad76502b602e1b896ef65aca6ff89741f8ea0dba4e6525bbd366a6b267a1".to_owned())]).collect();
    let files = vec![Upload { path: "/etc/pooler/users.txt", uid: 70, gid: 71, bytes: b"ab".to_vec().into() }];
    let gate = |port| Some(Gate { within: Ready::within(), probe: Probe::Tcp(port) });
    let want = vec![
        Wanted { name: "zirbana.tools.local.cache".to_owned(), body: hashed(served, kept("cache"))?, started: true, gate: gate(SERVED), image: valkey.selector(), uploads: Vec::new() },
        Wanted { name: "zirbana.tools.local.cache-pooler".to_owned(), body: hashed(pooled, uploads)?, started: true, gate: gate(POOLED), image: valkey.selector(), uploads: files },
    ];
    let units = parted("cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[])??;
    assert_eq!(Vec::from(units), want, "the units of `cache`");
    Ok(())
}

#[test]
fn object_storage_sits_on_its_own_network_unpublished_and_the_proxy_publishes_its_kept_port_from_both_networks() -> Result<(), Failure> {
    let (stored, none) = (kept(&[(S3, 49160)]), BTreeMap::new());
    let formed =
        vec![formed("object-storage", Category::ObjectStorage, Member::Seaweedfs, nev![storage()], &stored)?, formed("reverse-proxy", Category::ReverseProxy, Member::Traefik, nev![proxy()], &none)?];
    let made = assembled(&tools()?, formed, &[])??;
    let reached = made.iter().map(|machine| {
        let (unit, host) = (machine.first(), machine.first().body.host_config.clone().unwrap_or_default());
        let joined = unit.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flat_map(HashMap::keys)).cloned().collect::<BTreeSet<_>>();
        (unit.name.clone(), host.network_mode, joined, host.port_bindings)
    });
    let loopback = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some("49160".to_owned()) };
    let want = vec![
        ("zirbana.tools.local.object-storage".to_owned(), Some("zirbana.tools.local.object-storage".to_owned()), BTreeSet::from(["zirbana.tools.local.object-storage".to_owned()]), None),
        (
            "zirbana.tools.local.reverse-proxy".to_owned(),
            Some("zirbana.tools.local".to_owned()),
            BTreeSet::from(["zirbana.tools.local".to_owned(), "zirbana.tools.local.object-storage".to_owned()]),
            Some(HashMap::from([("8333/tcp".to_owned(), Some(vec![loopback]))])),
        ),
    ];
    assert_eq!(reached.collect::<Vec<_>>(), want, "object storage's S3 port kept at 49160, behind the reverse proxy");
    Ok(())
}

#[test]
fn proxy_takes_an_entry_point_per_front_and_its_fronts_file_before_its_first_start() -> Result<(), Failure> {
    let (stored, none) = (kept(&[(S3, 49160)]), BTreeMap::new());
    let formed =
        vec![formed("object-storage", Category::ObjectStorage, Member::Seaweedfs, nev![storage()], &stored)?, formed("reverse-proxy", Category::ReverseProxy, Member::Traefik, nev![proxy()], &none)?];
    let made = assembled(&tools()?, formed, &[])??;
    let fronting = made.last().map(NEVec::first).ok_or(Failure::Containers(0))?;
    let flags =
        ["traefik", "--entryPoints.object-storage.address=:8333", "--entryPoints.object-storage.http.sanitizePath=false", "--entryPoints.object-storage.transport.respondingTimeouts.readTimeout=0s"];
    assert_eq!(fronting.body.cmd, Some(flags.map(str::to_owned).to_vec()), "the proxy's command after its catalog words");
    let file = fronting.uploads.iter().find(|upload| upload.path == FRONTS).map(|upload| String::from_utf8_lossy(upload.bytes.expose_secret()).into_owned()).ok_or(Failure::Unfronted)?;
    insta::with_settings!({ prepend_module_to_snapshot => false }, { insta::assert_snapshot!("proxy-fronts", file) });
    Ok(())
}

#[test]
fn proxied_parts_on_one_container_port_are_refused_as_a_duplicate_of_that_port() -> Result<(), Failure> {
    let (stored, archived, none) = (kept(&[(S3, 49160)]), kept(&[(S3, 49161)]), BTreeMap::new());
    let formed = vec![
        formed("object-storage", Category::ObjectStorage, Member::Seaweedfs, nev![storage()], &stored)?,
        formed("archive", Category::ObjectStorage, Member::Seaweedfs, nev![storage()], &archived)?,
        formed("reverse-proxy", Category::ReverseProxy, Member::Traefik, nev![proxy()], &none)?,
    ];
    let instance = |name: &str| Name::try_new(name).map(|named| Subject::Thing { kind: Kind::Instance, name: named });
    let duplicate = nev![Refusal::Duplicate { subject: Subject::Port(S3), by: nebts![instance("object-storage")?, instance("archive")?] }];
    let got = assembled(&tools()?, formed, &[])?;
    assert_matches!(got, Err(failures) if matches!(failures.split_first(), (DockerError::Refused(refused), []) if *refused == duplicate), "two object storage instances fronted at 8333");
    Ok(())
}

#[test]
fn part_is_refused_where_a_unit_has_no_kept_port_a_declared_name_or_too_long_a_name() -> Result<(), Failure> {
    let unported = nev![InstancePort { instance: Name::try_new("cache")?, port: SERVED }, InstancePort { instance: Name::try_new("cache-pooler")?, port: POOLED }];
    let got = parted("cache", nev![server(), pooler()], &[], &[])?;
    assert_matches!(got, Err(failures) if matches!(failures.split_first(), (DockerError::Unported { ports }, []) if *ports == unported), "both ports kept by no record");
    let thing = |kind, name: &str| Name::try_new(name).map(move |named| Subject::Thing { kind, name: named });
    let duplicate = nev![Refusal::Duplicate { subject: thing(Kind::Container, "cache-pooler")?, by: nebts![thing(Kind::Container, "cache-pooler")?, thing(Kind::Instance, "cache")?] }];
    assert_matches!(
        parted("cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[row("cache-pooler", "", Os::Linux)?, row("cache-replica", "", Os::Linux)?])?,
        Err(failures) if matches!(failures.split_first(), (DockerError::Refused(refused), []) if *refused == duplicate),
        "a declared container under the pooler's name, and one under no name of the part"
    );
    let long = nev![Refusal::Value { rule: Rule::Name, found: format!("{}-pooler", "c".repeat(57)) }];
    assert_matches!(
        parted(&"c".repeat(57), nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[])?,
        Err(failures) if matches!(failures.split_first(), (DockerError::Refused(refused), []) if *refused == long),
        "an instance of 57 letters, whose pooler's name holds 64"
    );
    Ok(())
}

#[test]
fn part_printed_for_debugging_names_its_variables_and_shows_none_of_their_secrets() -> Result<(), Failure> {
    #[cfg_attr(dylint_lib = "taraz", expect(stringified_error, reason = "What its `Debug` prints is the behavior under test, which shows no secret"))]
    let printed = format!("{:?}", parted("cache", nev![server()], &[(SERVED, 49155)], &[])??);
    assert_eq!((printed.contains("VALKEYCLI_AUTH"), printed.contains(PASSWORD)), (true, false), "{printed}");
    Ok(())
}

// --- [PLANS]

fn created_networks(steps: Steps) -> impl Iterator<Item = NetworkCreateRequest> {
    steps.prepared.into_iter().filter_map(|change| match change {
        Change::CreateNetwork(network) => Some(network),
        Change::Unchanged { name: _ }
        | Change::Remove { name: _ }
        | Change::RemoveNetwork { name: _ }
        | Change::CreateVolume { name: _, body: _ }
        | Change::Create(_)
        | Change::Recreate(_)
        | Change::Update { name: _, body: _ } => None,
    })
}

#[test]
fn parts_start_unit_by_unit_once_every_container_and_first_unit_is_ready() -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let cache = parted("cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[])??;
    let queue = parted("queue", nev![server()], &[(SERVED, 49157)], &[])??;
    let valkey = Image::resolve(Member::Valkey);
    let volume = |instance: &str| {
        let identity = format!("container:{instance}");
        Change::CreateVolume {
            name: format!("zirbana.tools.local.{instance}"),
            body: VolumeCreateRequest { labels: Some(labels([("zirbana.project", PROJECT), ("zirbana.name", identity.as_str())])), ..VolumeCreateRequest::default() },
        }
    };
    let first = Image::from_reference(IMAGE, "sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081");
    let helper = Image::from_reference(PIN, "sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93");
    let pulls = vec![first.clone(), valkey.clone(), helper];
    let want = Steps {
        prepared: vec![volume("cache"), volume("queue")],
        waves: vec![vec![Change::Create(cache.first().clone()), Change::Create(queue.first().clone()), Change::Create(search.clone())], vec![Change::Create(cache.last().clone())]],
        cleared: Vec::new(),
    };
    let parts = [cache, queue];
    let steps = planned(&tools()?, slice::from_ref(&search), &parts, &ProjectObservation { networks: vec![owned()], ..ProjectObservation::default() })?;
    let acquired = select_acquisitions(&steps, [&first, &valkey]);
    assert_eq!((acquired, steps), (pulls, want), "`search`, `cache` of two units, and `queue` of one");
    Ok(())
}

#[test]
fn part_volume_is_kept_where_its_project_holds_it_and_refuses_the_plan_where_another_does() -> Result<(), Failure> {
    let cache = parted("cache", nev![server()], &[(SERVED, 49155)], &[])??;
    let held = |pairs: HashMap<String, String>| Volume { name: "zirbana.tools.local.cache".to_owned(), labels: pairs, ..Volume::default() };
    let own = held(labels([("zirbana.project", PROJECT), ("zirbana.name", "container:cache")]));
    let valkey = Image::resolve(Member::Valkey);
    let pulls = vec![valkey.clone(), Image::from_reference(PIN, "sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93")];
    let steps = planned(&tools()?, &[], slice::from_ref(&cache), &ProjectObservation { networks: vec![owned()], volumes: vec![own], ..ProjectObservation::default() })?;
    assert_eq!((select_acquisitions(&steps, [&valkey]), steps.prepared), (pulls, Vec::new()), "the volume its project holds takes no create");
    let want = nev![Held { name: "zirbana.tools.local.cache".to_owned(), holder: Holder::Volume }];
    let unlabelled = ProjectObservation { networks: vec![owned()], volumes: vec![held(HashMap::new())], ..ProjectObservation::default() };
    assert_matches!(planned(&tools()?, &[], slice::from_ref(&cache), &unlabelled), Err(DockerError::Held(refused)) if refused == want, "an unlabelled volume");
    Ok(())
}

#[test]
fn network_of_a_fixture_is_held_by_its_session_and_a_backends_by_its_project_alone() -> Result<(), Failure> {
    let cache = parted("cache", nev![server()], &[(SERVED, 49155)], &[])??;
    let created = |steps| created_networks(steps).filter_map(|network| network.labels).collect::<Vec<_>>();
    let sessioned = labels([("zirbana.project", "fixture.laptop"), ("zirbana.session", "laptop"), ("zirbana.engine", env!("CARGO_PKG_VERSION"))]);
    let (laptop, ports) = (Project::Fixture { label: read::<Label>(br#""laptop""#)?, own: None }, kept(&[(SERVED, 49155)]));
    let held = assembled(&laptop, vec![formed("cache", Category::Cache, Member::Valkey, nev![server()], &ports)?], &[])??;
    let fixture = planned(&laptop, &[], &held, &ProjectObservation::default())?;
    assert_eq!(created(fixture), [sessioned], "a fixture's project of one part, which its session holds");
    let alone = planned(&tools()?, &[], slice::from_ref(&cache), &ProjectObservation::default())?;
    assert_eq!(created(alone), [labels([("zirbana.project", PROJECT)])], "a backend's project of one session-held part");
    let row = search("", Os::Linux)?;
    let joined = planned(&tools()?, slice::from_ref(&row), slice::from_ref(&cache), &ProjectObservation::default())?;
    assert_eq!(created(joined), [labels([("zirbana.project", PROJECT)])], "a backend's project a row joins beside its part");
    Ok(())
}

#[test]
fn object_storage_network_is_made_under_the_session_its_parts_share_and_left_while_a_session_held_part_joins_it() -> Result<(), Failure> {
    let (stored, none) = (kept(&[(S3, 49160)]), BTreeMap::new());
    let formed =
        vec![formed("object-storage", Category::ObjectStorage, Member::Seaweedfs, nev![storage()], &stored)?, formed("reverse-proxy", Category::ReverseProxy, Member::Traefik, nev![proxy()], &none)?];
    let made = assembled(&tools()?, formed, &[])??;
    let created = created_networks(planned(&tools()?, &[], &made, &ProjectObservation::default())?).map(|network| (network.name, network.labels));
    let sessioned = labels([("zirbana.project", PROJECT), ("zirbana.session", PROJECT), ("zirbana.engine", env!("CARGO_PKG_VERSION"))]);
    let want = BTreeMap::from([("zirbana.tools.local".to_owned(), Some(labels([("zirbana.project", PROJECT)]))), ("zirbana.tools.local.object-storage".to_owned(), Some(sessioned))]);
    assert_eq!(created.collect::<BTreeMap<_, _>>(), want, "the project's network and object storage's own");
    let fronted = Network { name: Some("zirbana.tools.local.object-storage".to_owned()), labels: Some(labels([("zirbana.project", PROJECT)])), ..Network::default() };
    let storage = made.first().map(|machine| holding(machine.first())).ok_or(Failure::Containers(0))?;
    let held = planned(&tools()?, &[], &[], &ProjectObservation { containers: vec![storage], networks: vec![owned(), fronted.clone()], ..ProjectObservation::default() })?;
    assert_eq!(
        held.cleared,
        [Change::RemoveNetwork { name: "zirbana.tools.local".to_owned() }],
        "object storage running under `up` keeps its own network, which its session holds, and no container joins the project's"
    );
    let ended = planned(&tools()?, &[], &[], &ProjectObservation { networks: vec![owned(), fronted], ..ProjectObservation::default() })?;
    let removed = ["zirbana.tools.local", "zirbana.tools.local.object-storage"].map(|name| Change::RemoveNetwork { name: name.to_owned() });
    assert_eq!(ended.cleared, removed, "no container left once its session ended");
    Ok(())
}

#[test]
fn ports_held_parts_publish_are_the_host_ports_their_records_keep() -> Result<(), Failure> {
    let cache = parted("cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[])??;
    let held = cache.iter().chain([&search("", Os::Linux)?]).map(holding).collect::<Vec<_>>();
    assert_eq!(published(&held).into_iter().map(NonZero::get).collect::<BTreeSet<_>>(), BTreeSet::from([49155, 49156]), "the cache's two units beside `search`, which publishes none");
    Ok(())
}
