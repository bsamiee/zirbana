use core::num::NonZero;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::slice;

use bollard_stubs::models::{ContainerCreateBody, EndpointSettings, HostConfig, Mount, MountType, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum, Volume, VolumeCreateRequest};
use nonempty_collections::{NEVec, nebts, nev};
use secrecy::SecretString;
use zirbana_catalog::{Machine, Member, Unit, Upload};
use zirbana_document::Container;
use zirbana_planner::docker::{Change, Daemon, Gateway, Image, Project, Route, Steps, Store, Wanted, config_hash, containers, image, part, planned, published};
use zirbana_planner::{Held, Holder, PlanError};
use zirbana_resolver::Keep;
use zirbana_types::{Duration, Kind, Name, Os, Ready, Refusal, Rule, Signal, Stop, Subject, TcpProbe};

use crate::docker::{BRIDGE, Failure, IMAGE, PIN, PROJECT, holding, labels, logs, owned, row, search};

// --- [CONSTANTS] -----------------------------------------------------------------------

const PASSWORD: &str = "k3Rq8ZtV1mXc7NpW2yLb9HdF4sGj6Ua0";

const SERVED: NonZero<u16> = NonZero::new(6379).unwrap();

const POOLED: NonZero<u16> = NonZero::new(6380).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn daemon() -> Daemon { Daemon { platform: "linux/amd64".to_owned(), store: Store::Containerd, loopback: true, gateway: Gateway::Bridge(BRIDGE) } }

fn server() -> Unit {
    Unit {
        command: nev!["valkey-server".to_owned()],
        env: BTreeMap::from([("VALKEYCLI_AUTH", SecretString::from(PASSWORD))]),
        port: SERVED,
        volume: Some("/data"),
        ready: Ready::Tcp(TcpProbe { tcp: SERVED, .. }),
        stop: Stop { signal: Some(Signal::Int), within: Duration::from_secs(const { NonZero::new(30).unwrap() }) },
        ..
    }
}

fn pooler() -> Unit {
    Unit {
        name: Some("pooler"),
        command: nev!["pooler".to_owned()],
        user: Some("valkey"),
        port: POOLED,
        ready: Ready::Tcp(TcpProbe { tcp: POOLED, .. }),
        stop: Stop { .. },
        uploads: vec![Upload { path: "/etc/pooler/users.txt", uid: 70, gid: 71, bytes: b"ab".to_vec().into() }],
        ..
    }
}

fn parted(instance: &str, units: NEVec<Unit>, ports: &[(NonZero<u16>, u16)], containers: &[Container<Keep>]) -> Result<NEVec<Wanted>, Failure> {
    let ports = ports.iter().filter_map(|(container, host)| Some((*container, NonZero::new(*host)?))).collect();
    Ok(part(&Project { name: PROJECT, session: "laptop" }, &Name::try_new(instance)?, Member::Valkey, Machine { units }, &ports, containers, &daemon())?.units)
}

// --- [BODIES]

#[test]
fn each_unit_reaches_docker_under_its_alias_with_its_kept_port_its_stop_and_its_files() -> Result<(), Failure> {
    let valkey = image(Member::Valkey, &daemon())?;
    let hashed = |body: ContainerCreateBody, labelled: HashMap<String, String>| -> Result<ContainerCreateBody, Failure> {
        let hash = config_hash(&body)?;
        Ok(ContainerCreateBody { labels: Some(iter::chain(labelled, [("zirbana.config-hash".to_owned(), hash)]).collect()), ..body })
    };
    let body = |alias: &str, port: NonZero<u16>, host: u16, mounts: Option<Vec<Mount>>| ContainerCreateBody {
        image: Some(valkey.name.clone()),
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
            ("zirbana.image", valkey.digest.as_str()),
            ("zirbana.lifetime", "ephemeral"),
            ("zirbana.session", "laptop"),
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
    let want = vec![
        Wanted { name: "zirbana.tools.local.cache".to_owned(), body: hashed(served, kept("cache"))?, started: true, gate: None, routes: valkey.routes.clone(), uploads: Vec::new() },
        Wanted { name: "zirbana.tools.local.cache-pooler".to_owned(), body: hashed(pooled, uploads)?, started: true, gate: None, routes: valkey.routes.clone(), uploads: files },
    ];
    let units = parted("cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[])?;
    let probed = units.iter().map(|unit| unit.gate.as_ref()?.helper.as_ref()?.host_config.as_ref()?.network_mode.clone()).collect::<Vec<_>>();
    assert_eq!(units.iter().map(|unit| Wanted { gate: None, ..unit.clone() }).collect::<Vec<_>>(), want, "the units of `cache`");
    assert_eq!(probed, [Some("container:zirbana.tools.local.cache".to_owned()), Some("container:zirbana.tools.local.cache-pooler".to_owned())], "each unit's probe in its own namespace");
    Ok(())
}

#[test]
fn part_is_refused_where_a_unit_has_no_kept_port_a_declared_name_or_too_long_a_name() -> Result<(), Failure> {
    let unported = Name::try_new("cache-pooler")?;
    assert_matches!(
        parted("cache", nev![server(), pooler()], &[(SERVED, 49155)], &[]),
        Err(Failure::Plan(PlanError::Unported { container, port })) if container == unported && port == POOLED,
        "the pooler's port kept by no record"
    );
    let thing = |kind, name: &str| Name::try_new(name).map(move |named| Subject::Thing { kind, name: named });
    let duplicate = nev![Refusal::Duplicate { subject: thing(Kind::Container, "cache-pooler")?, by: nebts![thing(Kind::Container, "cache-pooler")?, thing(Kind::Instance, "cache")?] }];
    assert_matches!(
        parted("cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[row("cache-pooler", "", Os::Linux)?, row("cache-replica", "", Os::Linux)?]),
        Err(Failure::Plan(PlanError::Refused(refused))) if refused == duplicate,
        "a declared container under the pooler's name, and one under no name of the part"
    );
    let long = nev![Refusal::Value { rule: Rule::Name, found: format!("{}-pooler", "c".repeat(57)) }];
    assert_matches!(
        parted(&"c".repeat(57), nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[]),
        Err(Failure::Plan(PlanError::Refused(refused))) if refused == long,
        "an instance of 57 letters, whose pooler's name holds 64"
    );
    Ok(())
}

#[test]
fn part_containers_take_the_names_its_units_reach_docker_under_with_no_port_kept() -> Result<(), Failure> {
    let machine = Machine { units: nev![server(), pooler()] };
    let want = nev!["zirbana.tools.local.cache".to_owned(), "zirbana.tools.local.cache-pooler".to_owned()];
    assert_eq!(containers(PROJECT, &Name::try_new("cache")?, &machine)?, want, "the server under its instance, the pooler under `<instance>-pooler`");
    let long = nev![Refusal::Value { rule: Rule::Name, found: format!("{}-pooler", "c".repeat(57)) }];
    let named = containers(PROJECT, &Name::try_new("c".repeat(57))?, &machine);
    assert_matches!(named, Err(PlanError::Refused(refused)) if refused == long, "an instance whose pooler's name holds 64");
    Ok(())
}

#[test]
fn part_printed_for_debugging_names_its_variables_and_shows_none_of_their_secrets() -> Result<(), Failure> {
    #[cfg_attr(dylint_lib = "rasm_lints", expect(stringified_error, reason = "What its `Debug` prints is the behavior under test, which shows no secret"))]
    let printed = format!("{:?}", parted("cache", nev![server()], &[(SERVED, 49155)], &[])?);
    assert_eq!((printed.contains("VALKEYCLI_AUTH"), printed.contains(PASSWORD)), (true, false), "{printed}");
    Ok(())
}

// --- [PLANS]

#[test]
fn parts_start_unit_by_unit_once_every_container_and_first_unit_is_ready() -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let cache = parted("cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[])?;
    let queue = parted("queue", nev![server()], &[(SERVED, 49157)], &[])?;
    let valkey = image(Member::Valkey, &daemon())?;
    let volume = |instance: &str| {
        let identity = format!("container:{instance}");
        Change::CreateVolume {
            name: format!("zirbana.tools.local.{instance}"),
            body: VolumeCreateRequest { labels: Some(labels([("zirbana.project", PROJECT), ("zirbana.name", identity.as_str())])), ..VolumeCreateRequest::default() },
        }
    };
    let pulls = [(IMAGE, "sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081"), (PIN, "sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93")]
        .map(|(name, digest)| Change::Pull(Image { name: name.to_owned(), digest: digest.to_owned(), routes: nev![Route::Registry { reference: name.to_owned(), signer: None }] }));
    let [first, helper] = pulls;
    let want = Steps {
        prepared: vec![first, Change::Pull(valkey), helper, volume("cache"), volume("queue")],
        waves: vec![vec![Change::Create(cache.first().clone()), Change::Create(queue.first().clone()), Change::Create(search.clone())], vec![Change::Create(cache.last().clone())]],
        cleared: Vec::new(),
    };
    let parts = [Machine { units: cache }, Machine { units: queue }];
    assert_eq!(planned(PROJECT, slice::from_ref(&search), &parts, &[], &[owned()], &[], &[])?, want, "`search`, `cache` of two units, and `queue` of one");
    Ok(())
}

#[test]
fn part_volume_is_kept_where_its_project_holds_it_and_refuses_the_plan_where_another_does() -> Result<(), Failure> {
    let cache = Machine { units: parted("cache", nev![server()], &[(SERVED, 49155)], &[])? };
    let held = |pairs: HashMap<String, String>| Volume { name: "zirbana.tools.local.cache".to_owned(), labels: pairs, ..Volume::default() };
    let own = held(labels([("zirbana.project", PROJECT), ("zirbana.name", "container:cache")]));
    let helper = Image {
        name: PIN.to_owned(),
        digest: "sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93".to_owned(),
        routes: nev![Route::Registry { reference: PIN.to_owned(), signer: None }],
    };
    let pulls = vec![Change::Pull(image(Member::Valkey, &daemon())?), Change::Pull(helper)];
    assert_eq!(planned(PROJECT, &[], slice::from_ref(&cache), &[], &[owned()], &[], &[own])?.prepared, pulls, "the volume its project holds takes no create");
    let want = nev![Held { name: "zirbana.tools.local.cache".to_owned(), holder: Holder::Volume }];
    assert_matches!(planned(PROJECT, &[], slice::from_ref(&cache), &[], &[owned()], &[], &[held(HashMap::new())]), Err(PlanError::Held(refused)) if refused == want, "an unlabelled volume");
    Ok(())
}

#[test]
fn network_of_parts_alone_is_held_by_their_session_and_one_a_row_joins_by_its_project_alone() -> Result<(), Failure> {
    let cache = Machine { units: parted("cache", nev![server()], &[(SERVED, 49155)], &[])? };
    let created = |steps: Steps| {
        let labelled = steps.prepared.into_iter().filter_map(|change| {
            let Change::CreateNetwork(network) = change else { return None };
            network.labels
        });
        labelled.collect::<Vec<_>>()
    };
    let sessioned = labels([("zirbana.project", PROJECT), ("zirbana.session", "laptop"), ("zirbana.engine", env!("CARGO_PKG_VERSION"))]);
    let alone = planned(PROJECT, &[], slice::from_ref(&cache), &[], &[], &[], &[])?;
    assert_eq!(created(alone), [sessioned], "a project of one part, which a session holds");
    let row = search("", Os::Linux)?;
    let joined = planned(PROJECT, slice::from_ref(&row), slice::from_ref(&cache), &[], &[], &[], &[])?;
    assert_eq!(created(joined), [labels([("zirbana.project", PROJECT)])], "a project a row joins beside its part");
    Ok(())
}

#[test]
fn ports_held_parts_publish_are_the_host_ports_their_records_keep() -> Result<(), Failure> {
    let cache = parted("cache", nev![server(), pooler()], &[(SERVED, 49155), (POOLED, 49156)], &[])?;
    let held = cache.iter().chain([&search("", Os::Linux)?]).map(holding).collect::<Vec<_>>();
    assert_eq!(published(&held).into_iter().map(NonZero::get).collect::<BTreeSet<_>>(), BTreeSet::from([49155, 49156]), "the cache's two units beside `search`, which publishes none");
    Ok(())
}
