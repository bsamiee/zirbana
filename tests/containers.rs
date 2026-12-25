mod execution;
mod guest;

use core::assert_matches;
use core::convert::identity;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::{io, slice};

use bollard::models::{
    ContainerConfig, ContainerCreateBody, ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, ContainerSummary, ContainerUpdateBody, EndpointSettings, HealthConfig, HostConfig,
    Network, NetworkSettings, PortBinding, RestartPolicy, RestartPolicyNameEnum,
};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::container::Container;
use zirbana::errors::{InvalidValue, Refusal};
use zirbana::names::Name;
use zirbana::project::DocumentError;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::containers::declared;
use zirbana_deployment::ownership::project;
use zirbana_docker::containers::comparison::Difference;
use zirbana_docker::expiry::Deadline;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan, Resource, Run};
use zirbana_docker::projects::replacement::Member;
use zirbana_docker::{Conflict, ConflictOwner, ContainerSpec, DockerError, Gateway, Project};
use zirbana_placement::PlanError;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::decode;
use zirbana_registry::{PinnedImage, RegistryError};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const IMAGE: &str = "docker.io/library/busybox@sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

pub(crate) const PROJECT: &str = "tools.local";

pub(crate) const BRIDGE: Ipv4Addr = Ipv4Addr::new(172, 17, 0, 1);

const SEARCH: &str = "zirbana.tools.local.search";

const NOW: Timestamp = Timestamp::constant(1_795_514_400, 0);

const EXPIRING: &str = r#","lifetime":{"expiring":{"time":"2d"}}"#;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    #[error(transparent)]
    Config(#[from] toml::de::Error),
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] InvalidValue),
    #[error("{}", _0.first())]
    Resolved(NEVec<Refusal>),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Routes(#[from] zirbana_reverse_proxy::RouteError),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Oci(#[from] OciSpecError),
    #[error(transparent)]
    Reference(#[from] oci_spec::distribution::ParseError),
    #[error("{0} containers where the document declares one")]
    Containers(usize),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

pub(crate) fn tools() -> Result<Project, Failure> { Ok(project(&Name::try_new("tools")?, &Name::try_new("local")?)) }

pub(crate) fn labels<const N: usize>(pairs: [(&str, &str); N]) -> HashMap<String, String> { pairs.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

pub(crate) fn row(name: &str, fields: &str, system: Os) -> Result<Container<Supervision<Start, Restart, NonZero<u16>>>, Failure> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"containers":[{{"id":"container:{name}","image":"busybox:1.37.0"{fields}}}]}}}}"#))?;
    let resources = resolved(&document, system, &NativeNames::default()).map_err(Failure::Resolved)?;
    let [container] = <[Container<Supervision<Start, Restart, NonZero<u16>>>; 1]>::try_from(resources.containers).map_err(|containers| Failure::Containers(containers.len()))?;
    Ok(container)
}

pub(crate) fn pinned(image: &str) -> Result<PinnedImage, RegistryError> { PinnedImage::parse(image) }

pub(crate) fn difference(path: &'static str) -> Difference { Difference::Field(path.into()) }

fn spec_of(
    container: &Container<Supervision<Start, Restart, NonZero<u16>>>,
    system: Os,
    observed: &[ContainerInspectResponse],
    deadlines: &BTreeMap<String, Deadline>,
) -> Result<ContainerSpec, Failure> {
    let gateway = match system {
        Os::Linux => Gateway::Bridge(BRIDGE.into()),
        Os::Macos => Gateway::Native,
    };
    Ok(declared(&tools()?, container, gateway, &pinned(IMAGE)?, NOW, (observed, deadlines))?)
}

pub(crate) fn search(fields: &str, system: Os) -> Result<ContainerSpec, Failure> { spec_of(&row("search", fields, system)?, system, &[], &BTreeMap::new()) }

pub(crate) fn holding(spec: &ContainerSpec) -> Result<ContainerInspectResponse, DockerError> {
    let ContainerSpec { name, image, body, .. } = spec;
    Ok(ContainerInspectResponse {
        id: Some(format!("id-{name}")),
        name: Some(format!("/{name}")),
        image: Some(image.digest.to_string()),
        config: Some(ContainerConfig {
            image: Some(image.digest.to_string()),
            labels: Some(spec.labels()?),
            env: body.env.clone(),
            cmd: body.cmd.clone(),
            entrypoint: body.entrypoint.clone(),
            user: body.user.clone(),
            working_dir: body.working_dir.clone(),
            healthcheck: Some(HealthConfig { start_period: Some(60_000_000_000), start_interval: Some(250_000_000), ..HealthConfig::default() }),
            stop_signal: body.stop_signal.clone(),
            stop_timeout: body.stop_timeout,
            ..ContainerConfig::default()
        }),
        host_config: body.host_config.clone(),
        network_settings: Some(NetworkSettings { networks: body.networking_config.as_ref().and_then(|config| config.endpoints_config.clone()), ..NetworkSettings::default() }),
        ..ContainerInspectResponse::default()
    })
}

pub(crate) fn owned() -> Network {
    Network {
        name: Some("zirbana.tools.local".to_owned()),
        id: Some("project-bridge".to_owned()),
        driver: Some("bridge".to_owned()),
        labels: Some(labels([("zirbana.project", PROJECT)])),
        ..Network::default()
    }
}

fn relabelled(held: ContainerInspectResponse, key: &str, value: &str) -> ContainerInspectResponse {
    let config = held.config.unwrap_or_default();
    let labels = config.labels.into_iter().flatten().chain([(key.to_owned(), value.to_owned())]).collect();
    ContainerInspectResponse { config: Some(ContainerConfig { labels: Some(labels), ..config }), ..held }
}

fn recreated(spec: ContainerSpec, reason: Difference) -> Change { replaced(spec, vec![reason]) }

fn replaced(spec: ContainerSpec, reasons: Vec<Difference>) -> Change { Change::Install(nev![Member { predecessor: Some(format!("id-{}", spec.name)), spec, reasons }]) }

fn kept(spec: ContainerSpec, update: Option<ContainerUpdateBody>, run: Option<Run>) -> Change {
    Change::Keep { id: format!("id-{}", spec.name), spec: Box::new(spec), update: update.map(Box::new), run }
}

fn unchanged(spec: ContainerSpec) -> Change { kept(spec, None, None) }

fn settled(plan: Plan) -> Vec<Change> { plan.steps.into_iter().map(|step| step.change).filter(|change| !matches!(change, Change::Pull(_))).collect() }

fn created(held: ContainerInspectResponse) -> ContainerInspectResponse {
    ContainerInspectResponse { state: Some(ContainerState { status: Some(ContainerStateStatusEnum::CREATED), ..ContainerState::default() }), ..held }
}

fn limited(spec: ContainerSpec, limits: fn(HostConfig) -> HostConfig) -> ContainerSpec {
    let ContainerCreateBody { host_config, .. } = spec.body.clone();
    ContainerSpec { body: ContainerCreateBody { host_config: host_config.map(limits), ..spec.body.clone() }, ..spec }
}

const fn restarting(name: RestartPolicyNameEnum, retries: i64) -> RestartPolicy { RestartPolicy { name: Some(name), maximum_retry_count: Some(retries) } }

// --- [BODIES]

#[rstest]
#[case::linux(Os::Linux, Some(vec!["host.docker.internal:172.17.0.1".to_owned()]))]
#[case::mac(Os::Macos, None)]
fn a_bare_container_starts_with_a_project_address_and_a_host_route(#[case] system: Os, #[case] extra_hosts: Option<Vec<String>>) -> Result<(), Failure> {
    let requested = search("", system)?;
    let body = requested.body;
    let host = body.host_config.unwrap_or_default();
    let aliases = body.networking_config.and_then(|network| network.endpoints_config).and_then(|mut endpoints| endpoints.remove("zirbana.tools.local")).and_then(|endpoint| endpoint.aliases);
    assert_eq!((requested.name.as_str(), requested.started, requested.image.reference.as_str(), body.stop_timeout), (SEARCH, true, IMAGE, Some(10)));
    assert_eq!((host.network_mode.as_deref(), aliases, host.extra_hosts), (Some("zirbana.tools.local"), Some(vec!["search".to_owned()]), extra_hosts));
    assert_eq!(host.restart_policy, Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0)));
    Ok(())
}

#[rstest]
#[case::manual_and_never_stopped_by_int(r#","keep":{"start":"manual","restart":"never","stop":{"signal":"INT","within":"1s 1us"}}"#, Some(restarting(RestartPolicyNameEnum::NO, 0)), 2, Some("SIGINT"))]
#[case::three_starts(r#","keep":{"start":"manual","restart":"on-failure","attempts":3,"stop":{"within":"1us"}}"#, Some(restarting(RestartPolicyNameEnum::ON_FAILURE, 2)), 1, None)]
#[case::one_start(r#","keep":{"start":"manual","restart":"on-failure","attempts":1,"stop":{"within":"1us"}}"#, Some(restarting(RestartPolicyNameEnum::NO, 0)), 1, None)]
fn supervision_reaches_docker_as_its_restart_policy_start_and_stop(
    #[case] fields: &str,
    #[case] policy: Option<RestartPolicy>,
    #[case] stop_timeout: i64,
    #[case] stop_signal: Option<&str>,
) -> Result<(), Failure> {
    let wanted = search(fields, Os::Linux)?;
    let host = wanted.body.host_config.unwrap_or_default();
    let got = (host.restart_policy, host.auto_remove, wanted.started, wanted.body.stop_timeout, wanted.body.stop_signal);
    assert_eq!(got, (policy, None, false, Some(stop_timeout), stop_signal.map(str::to_owned)), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::memory(json!({ "Memory": 67_108_864 }), true)]
#[case::memory_with_explicit_swap(json!({ "Memory": 67_108_864, "MemorySwap": 100_663_296 }), true)]
#[case::pids_limit(json!({ "PidsLimit": 512 }), true)]
#[case::blkio_device_read_bps(json!({ "BlkioDeviceReadBps": [{ "Path": "/dev/vda", "Rate": 4096 }] }), true)]
#[case::ulimits(json!({ "Ulimits": [{ "Name": "nofile", "Soft": 1024, "Hard": 2048 }] }), false)]
fn docker_mutability_determines_whether_a_container_keeps_its_id(#[case] stated: Value, #[case] in_place: bool) -> Result<(), Failure> {
    let current = search("", Os::Linux)?;
    let observed = Observation { containers: vec![holding(&current)?], networks: vec![owned()], ..Observation::default() };
    let patch = stated.as_object().ok_or_else(|| io::Error::other("the expected Docker update must be an object"))?;
    let mut settings: serde_json::Map<String, Value> = serde_path_to_error::deserialize(serde_json::to_value(&current.body.host_config)?)?;
    settings.extend(patch.clone());
    let wanted = ContainerSpec { body: ContainerCreateBody { host_config: Some(serde_path_to_error::deserialize(Value::Object(settings))?), ..current.body }, ..current };
    let plan = Plan::new(&tools()?, slice::from_ref(&wanted), &[], &observed)?;
    let id = format!("id-{SEARCH}");
    let changes = settled(plan);
    match (in_place, changes.as_slice()) {
        (true, [Change::Keep { id: held, spec, update: Some(body), run: None }]) => {
            let updated = serde_json::to_value(body)?;
            let applied = patch.keys().filter_map(|field| Some((field.clone(), updated.get(field)?.clone()))).collect::<serde_json::Map<_, _>>();
            assert_eq!((held, spec.name.as_str(), &applied), (&id, SEARCH, patch), "live update for {stated}");
        }
        (false, [Change::Install(members)]) => {
            let Member { predecessor, reasons, .. } = members.first();
            assert_eq!((predecessor.as_ref(), reasons.last()), (Some(&id), Some(&difference("HostConfig.Ulimits"))), "creation settings for {stated}");
        }
        (_, other) => return Err(io::Error::other(format!("live update {in_place} for {stated}, got {other:?}")).into()),
    }
    Ok(())
}

// --- [PLANS]

#[rstest]
#[case::as_held(identity, identity, unchanged)]
#[case::config_hash_differs(identity, |held| relabelled(held, "zirbana.config-hash", &"0".repeat(64)), |spec| recreated(spec, difference("Config")))]
#[case::uploads_held_where_none_are_wanted(identity, |held| relabelled(held, "zirbana.uploads", &"0".repeat(64)), |spec| recreated(spec, difference("Config.Labels.zirbana.uploads")))]
#[case::deadline_alone_differs(identity, |held| relabelled(held, "zirbana.deadline", "2026-11-30T00:00:00Z"), unchanged)]
#[case::made_and_never_started(identity, created, |spec| kept(spec, None, Some(Run::Start)))]
#[case::made_and_never_started_where_a_supervisor_starts_it(|spec: ContainerSpec| ContainerSpec { started: false, ..spec }, created, unchanged)]
#[case::dead_even_with_current_revision(
    identity,
    |held| ContainerInspectResponse { state: Some(ContainerState { status: Some(ContainerStateStatusEnum::DEAD), ..ContainerState::default() }), ..held },
    |spec| recreated(spec, Difference::Dead)
)]
#[case::alias_drift(identity, |held: ContainerInspectResponse| {
    let network_settings = held.network_settings.map(|settings| {
        let networks = settings.networks.map(|networks| networks.into_iter().map(|(name, endpoint)| (name, EndpointSettings {
            aliases: Some(vec!["different".to_owned()]), ..endpoint
        })).collect());
        NetworkSettings { networks, ..settings }
    });
    ContainerInspectResponse { network_settings, ..held }
}, |spec| recreated(spec, Difference::NETWORKS))]
#[case::made_from_another_image(identity, |held| ContainerInspectResponse { image: Some(format!("sha256:{}", "a".repeat(64))), ..held }, |spec| recreated(spec, Difference::IMAGE))]
#[case::unrelated_label(identity, |held| relabelled(held, "com.example.owner", "ops"), unchanged)]
#[case::restore_default_restart_policy(
    identity,
    |held: ContainerInspectResponse| ContainerInspectResponse {
        host_config: held.host_config.map(|host| HostConfig { restart_policy: Some(restarting(RestartPolicyNameEnum::ALWAYS, 0)), ..host }),
        ..held
    },
    |spec| kept(spec, Some(ContainerUpdateBody { restart_policy: Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0)), ..ContainerUpdateBody::default() }), None)
)]
#[case::resource_held_that_the_row_leaves_unset(
    identity,
    |held: ContainerInspectResponse| ContainerInspectResponse { host_config: held.host_config.map(|host| HostConfig { memory: Some(67_108_864), ..host }), ..held },
    |spec| recreated(spec, difference("HostConfig"))
)]
#[case::memory_rising_with_its_swap(
    |spec| limited(spec, |host| HostConfig { memory: Some(268_435_456), memory_swap: Some(268_435_456), ..host }),
    |held: ContainerInspectResponse| ContainerInspectResponse { host_config: held.host_config.map(|host| HostConfig { memory: Some(134_217_728), memory_swap: Some(268_435_456), ..host }), ..held },
    |spec| kept(spec, Some(ContainerUpdateBody { memory: Some(268_435_456), memory_swap: Some(268_435_456), ..ContainerUpdateBody::default() }), None)
)]
fn held_container_is_planned_from_its_labels_and_the_settings_docker_changes_in_place(
    #[case] stated: fn(ContainerSpec) -> ContainerSpec,
    #[case] observed: fn(ContainerInspectResponse) -> ContainerInspectResponse,
    #[case] want: fn(ContainerSpec) -> Change,
) -> Result<(), Failure> {
    let bare = search(r#","command":["sleep","300"]"#, Os::Linux)?;
    let (held, stated) = (observed(holding(&bare)?), stated(bare));
    let plan = Plan::new(&tools()?, slice::from_ref(&stated), &[], &Observation { containers: vec![held.clone()], networks: vec![owned()], ..Observation::default() })?;
    assert_eq!(settled(plan), [want(stated)], "held as {held:?}");
    Ok(())
}

#[test]
fn a_changed_container_names_each_field_and_a_rebuilt_network_replaces_its_members() -> Result<(), Failure> {
    let requested = search("", Os::Linux)?;
    let mut held = holding(&requested)?;
    let plan = |spec: &ContainerSpec, observed: &ContainerInspectResponse| {
        Ok::<_, Failure>(settled(Plan::new(&tools()?, slice::from_ref(spec), &[], &Observation { containers: vec![observed.clone()], networks: vec![owned()], ..Observation::default() })?))
    };
    let replace = |spec: &ContainerSpec, reasons| [replaced(spec.clone(), reasons)];
    let mut changed = requested.clone();
    changed.body.env = Some(vec!["APP_MODE=production".to_owned()]);
    changed.body.cmd = Some(vec!["serve".to_owned()]);
    changed.body.host_config.get_or_insert_default().port_bindings = Some(HashMap::from([("8080/tcp".to_owned(), Some(vec![PortBinding { host_ip: None, host_port: None }]))]));
    assert_eq!(plan(&changed, &held)?, replace(&changed, vec![difference("Config.Cmd"), difference("Config.Env"), difference("HostConfig.PortBindings")]));

    held.state = Some(ContainerState { running: Some(true), status: Some(ContainerStateStatusEnum::RUNNING), ..ContainerState::default() });
    let on = |network: &str| NetworkSettings {
        networks: Some(HashMap::from([(
            "zirbana.tools.local".to_owned(),
            EndpointSettings { aliases: Some(vec!["search".to_owned()]), network_id: Some(network.to_owned()), ..EndpointSettings::default() },
        )])),
        ..NetworkSettings::default()
    };
    held.network_settings = Some(on("project-bridge"));
    assert_eq!(plan(&requested, &held)?, [unchanged(requested.clone())]);
    held.network_settings = Some(on("previous-bridge"));
    assert_eq!(plan(&requested, &held)?, replace(&requested, vec![Difference::NETWORKS]));
    Ok(())
}

#[test]
fn first_container_of_a_project_waits_for_its_image_and_its_network() -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let plan = Plan::new(&tools()?, slice::from_ref(&search), &[], &Observation::default())?;
    let needs = |change: &Change| plan.steps.iter().find(|step| step.change == *change).map(|step| step.needs.clone());
    let products = BTreeSet::from([Resource::Image(IMAGE.to_owned()), Resource::Network("zirbana.tools.local".to_owned())]);
    assert_eq!(needs(&Change::Install(nev![Member { spec: search, .. }])), Some(products));
    assert_eq!([Change::Pull(pinned(IMAGE)?), Change::CreateNetwork(Box::new(tools()?.network()))].each_ref().map(needs), [Some(BTreeSet::new()), Some(BTreeSet::new())]);
    assert_eq!(plan.steps.len(), 3, "{plan:?}");
    Ok(())
}

#[test]
fn containers_that_exchange_ports_are_replaced_together() -> Result<(), Failure> {
    let published = |spec: ContainerSpec, port: &str| {
        let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(port.to_owned()) };
        let ports = Some(HashMap::from([("80/tcp".to_owned(), Some(vec![binding]))]));
        ContainerSpec { body: ContainerCreateBody { host_config: spec.body.host_config.clone().map(|host| HostConfig { port_bindings: ports, ..host }), ..spec.body.clone() }, ..spec }
    };
    let cache = spec_of(&row("cache", "", Os::Linux)?, Os::Linux, &[], &BTreeMap::new())?;
    let running = |spec: &ContainerSpec| {
        let state = Some(ContainerState { running: Some(true), status: Some(ContainerStateStatusEnum::RUNNING), ..ContainerState::default() });
        Ok::<_, Failure>(ContainerInspectResponse { state, mounts: Some(Vec::new()), ..holding(spec)? })
    };
    let containers = vec![running(&published(search("", Os::Linux)?, "8001"))?, running(&published(cache.clone(), "8002"))?];
    let wanted = [published(search("", Os::Linux)?, "8002"), published(cache, "8001")];
    let observed = Observation { containers, networks: vec![owned()], ..Observation::default() };
    let changes = settled(Plan::new(&tools()?, &wanted, &[], &observed)?);
    let [Change::Install(members)] = changes.as_slice() else { return Err(io::Error::other(format!("one joined replacement, got {changes:?}")).into()) };
    assert_eq!(members.iter().map(|member| &member.spec).collect::<Vec<_>>(), wanted.iter().collect::<Vec<_>>());
    Ok(())
}

#[test]
fn objects_of_its_project_no_row_wants_are_removed_and_every_other_is_left() -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let held = |name: &str, pairs: &[(&str, &str)]| ContainerInspectResponse {
        name: Some(format!("/{name}")),
        id: Some(format!("id-{name}")),
        config: Some(ContainerConfig { labels: Some(pairs.iter().map(|&(key, value)| (key.to_owned(), value.to_owned())).collect()), ..ContainerConfig::default() }),
        ..ContainerInspectResponse::default()
    };
    let observed = vec![
        holding(&search)?,
        held("zirbana.tools.local.old", &[("zirbana.project", PROJECT)]),
        held(&format!("a1b2c3d4e5f6_{SEARCH}"), &[("zirbana.project", PROJECT)]),
        held("zirbana.tools.local.valkey", &[("zirbana.project", PROJECT), ("zirbana.session", PROJECT)]),
        held("zirbana.tools.local.extra", &[("zirbana.project", "tools.local.extra")]),
        held("zirbana.tools.local.bare", &[]),
    ];
    let network = |name: &str, id: &str| Network { name: Some(name.to_owned()), id: Some(id.to_owned()), ..owned() };
    let networks = [owned(), network("zirbana.tools.local.old", "old-network"), network("zirbana.tools.local.foreign-connection", "occupied")];
    let network_members = BTreeMap::from([("occupied".to_owned(), BTreeSet::from(["outside-the-project".to_owned()]))]);
    let plan = Plan::new(&tools()?, slice::from_ref(&search), &[], &Observation { containers: observed.clone(), networks: networks.to_vec(), network_members, ..Observation::default() })?;
    let removed = |name: String| Change::Remove { id: format!("id-{name}"), resource: Resource::Container(name) };
    let retired = [format!("a1b2c3d4e5f6_{SEARCH}"), "zirbana.tools.local.old".to_owned()].map(removed);
    let want = retired.into_iter().chain([unchanged(search), Change::Remove { resource: Resource::Network("zirbana.tools.local.old".to_owned()), id: "old-network".to_owned() }]);
    assert_eq!(settled(plan), want.collect::<Vec<_>>(), "observed {observed:?}");
    Ok(())
}

#[test]
fn name_held_outside_its_project_fails_the_plan_naming_each_holder() -> Result<(), Failure> {
    let rows = [search("", Os::Linux)?, spec_of(&row("cache", "", Os::Linux)?, Os::Linux, &[], &BTreeMap::new())?];
    let summary = |id: Option<&str>, names: &[&str], labelled: Option<HashMap<String, String>>| ContainerSummary {
        id: id.map(str::to_owned),
        names: Some(names.iter().map(|name| format!("/{name}")).collect()),
        labels: labelled,
        ..ContainerSummary::default()
    };
    let listed = [
        summary(Some("ab23456789abcdef"), &["zirbana.tools.local.link", SEARCH], None),
        summary(Some("bc3456789abcdef0"), &["zirbana.tools.local.cache"], Some(labels([("zirbana.project", "shop.local")]))),
        summary(None, &["zirbana.tools.local.indexer"], None),
    ];
    let networks = [Network { labels: Some(labels([("zirbana.project", "tools.local.extra")])), ..owned() }];
    let want = nev![
        Conflict { name: "zirbana.tools.local.cache".to_owned(), owner: ConflictOwner::Container(Some("bc3456789abcdef0".to_owned())) },
        Conflict { name: SEARCH.to_owned(), owner: ConflictOwner::Container(Some("ab23456789abcdef".to_owned())) },
        Conflict { name: "zirbana.tools.local".to_owned(), owner: ConflictOwner::Network(Some("project-bridge".to_owned())) }
    ];
    let observed = Observation { networks: networks.to_vec(), listed: listed.to_vec(), ..Observation::default() };
    assert_matches!(Plan::new(&tools()?, &rows, &[], &observed), Err(DockerError::Conflict(held)) if held == want, "`search`, `cache`, and the network held, `indexer` listed");
    Ok(())
}

// --- [DEADLINES]

#[rstest]
#[case::created(EXPIRING, None, &[], Some("2026-11-26T10:00:00Z"))]
#[case::held_under_its_label(EXPIRING, Some((SEARCH, "2026-11-25T08:00:00Z")), &[], Some("2026-11-25T08:00:00Z"))]
#[case::file_is_authoritative_even_when_label_is_later(
    EXPIRING,
    Some((SEARCH, "2026-11-28T08:00:00Z")),
    &[(SEARCH, "2026-11-27T08:00:00Z")],
    Some("2026-11-27T08:00:00Z")
)]
#[case::file_of_another_container(EXPIRING, Some((SEARCH, "2026-11-25T08:00:00Z")), &[("zirbana.tools.local.other", "2026-11-27T08:00:00Z")], Some("2026-11-25T08:00:00Z"))]
#[case::label_no_instant(EXPIRING, Some((SEARCH, "soon")), &[], Some("2026-11-26T10:00:00Z"))]
#[case::held_under_another_name(EXPIRING, Some(("zirbana.tools.local.other", "2026-11-25T08:00:00Z")), &[], Some("2026-11-26T10:00:00Z"))]
#[case::stable("", Some((SEARCH, "2026-11-25T08:00:00Z")), &[(SEARCH, "2026-11-27T08:00:00Z")], None)]
fn expiring_container_takes_the_deadline_in_force_of_the_one_it_replaces_and_no_other_takes_one(
    #[case] fields: &str,
    #[case] labelled: Option<(&str, &str)>,
    #[case] filed: &[(&str, &str)],
    #[case] want: Option<&str>,
) -> Result<(), Failure> {
    let held = labelled.map(|(name, deadline)| ContainerInspectResponse {
        id: Some(format!("id-{name}")),
        name: Some(format!("/{name}")),
        config: Some(ContainerConfig { labels: Some(labels([("zirbana.project", PROJECT), ("zirbana.deadline", deadline)])), ..ContainerConfig::default() }),
        ..ContainerInspectResponse::default()
    });
    let deadlines = filed.iter().map(|(name, deadline)| Ok((format!("id-{name}"), Deadline { at: deadline.parse()?, accepted: 0 }))).collect::<Result<BTreeMap<_, _>, Failure>>()?;
    let spec = spec_of(&row("search", fields, Os::Linux)?, Os::Linux, held.as_slice(), &deadlines)?;
    let labels = spec.labels()?;
    assert_eq!(labels.get("zirbana.deadline").map(String::as_str), want, "fields {fields}, held {labelled:?}, files {filed:?}, at {NOW}");
    Ok(())
}

#[test]
fn only_the_same_expiry_policy_and_project_carry_a_prior_deadline_across_replacement() -> Result<(), Failure> {
    let earlier = search(EXPIRING, Os::Linux)?;
    let held = relabelled(holding(&earlier)?, "zirbana.deadline", "2026-11-25T08:00:00Z");
    let wrong_owner = relabelled(held.clone(), "zirbana.project", "another.local");
    let replacement = r#","lifetime":{"expiring":{"time":"2d"}},"command":["sleep","300"]"#;
    let changed_policy = r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#;
    let attempts = [(replacement, held.clone(), "2026-11-25T08:00:00Z"), (changed_policy, held, "2026-11-26T10:00:00Z"), (replacement, wrong_owner, "2026-11-26T10:00:00Z")];
    let (measured, expected): (Vec<_>, Vec<_>) = attempts
        .into_iter()
        .map(|(fields, prior, expected)| {
            let candidate = spec_of(&row("search", fields, Os::Linux)?, Os::Linux, &[prior], &BTreeMap::new())?;
            Ok::<_, Failure>((candidate.labels()?.remove("zirbana.deadline"), Some(expected.to_owned())))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .unzip();
    assert_eq!(measured, expected);
    Ok(())
}
