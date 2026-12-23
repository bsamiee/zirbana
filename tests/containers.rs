mod access;
mod bases;
mod deadline;
mod execution;
mod guest;
mod parts;
mod probe;
mod proxy;
mod registry;

use core::assert_matches;
use core::convert::identity;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::{io, slice};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use bollard::auth::DockerCredentials;
use bollard::errors::Error;
use bollard::models::{
    ContainerConfig, ContainerCreateBody, ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, ContainerSummary, ContainerUpdateBody, EndpointSettings, HostConfig, ImageConfig,
    ImageInspect, Network, NetworkCreateRequest, NetworkSettings, PortBinding, PortMap, RestartPolicy, RestartPolicyNameEnum,
};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use oci_spec::image::{Platform, PlatformBuilder};
use rstest::rstest;
use serde_json::{Value, json};
use tiny_http::{Method, Response, Server};
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::container::Container;
use zirbana::errors::Refusal;
use zirbana::host::Os;
use zirbana::names::Name;
use zirbana::project::DocumentError;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::containers::declared;
use zirbana_deployment::ownership::project;
use zirbana_docker::containers::comparison::Difference;
use zirbana_docker::containers::health::probe_image;
use zirbana_docker::expiry::Deadline;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan};
use zirbana_docker::{Conflict, ConflictOwner, ContainerSpec, Docker, DockerError, Gateway, ImageReference, Project};
use zirbana_placement::PlanError;
use zirbana_placement::resources::resolved;
use zirbana_registry::credentials::HostCredential;
use zirbana_registry::{Credential, Host, PinnedImage, RegistryError};

use crate::document::decode;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const IMAGE: &str = "docker.io/library/busybox@sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

const DIGEST: &str = "sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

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
    Refused(#[from] Refusal),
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
    #[error("the reverse proxy holds no fronts file")]
    Unfronted,
    #[error("`parts` gave no machine of the one part it was handed")]
    Machineless,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

pub(crate) fn tools() -> Result<Project, Failure> { Ok(project(&Name::try_new("tools")?, &Name::try_new("local")?)) }

pub(crate) fn platform(arch: &str) -> Result<Platform, Failure> { Ok(PlatformBuilder::default().os("linux").architecture(arch).build()?) }

pub(crate) fn labels<const N: usize>(pairs: [(&str, &str); N]) -> HashMap<String, String> { pairs.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

fn docker_peer() -> Result<(tempfile::TempDir, Docker, Server), Failure> {
    let home = tempfile::tempdir_in("/tmp")?;
    let socket = home.path().join("docker.sock");
    let peer = Server::http_unix(&socket).map_err(io::Error::other)?;
    Ok((home, Docker::connect(zirbana_docker::Host::socket(&socket))?, peer))
}

pub(crate) fn row(name: &str, fields: &str, system: Os) -> Result<Container<Supervision<Start, Restart, NonZero<u16>>>, Failure> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"containers":[{{"id":"container:{name}","image":"busybox:1.37.0"{fields}}}]}}}}"#))?;
    let resources = resolved(&document, system).map_err(Failure::Resolved)?;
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
    Ok(declared(&tools()?, container, gateway, &ImageReference::from(&pinned(IMAGE)?), NOW, (observed, deadlines))?)
}

pub(crate) fn search(fields: &str, system: Os) -> Result<ContainerSpec, Failure> { spec_of(&row("search", fields, system)?, system, &[], &BTreeMap::new()) }

pub(crate) fn holding(spec: &ContainerSpec) -> Result<ContainerInspectResponse, DockerError> {
    let ContainerSpec { name, image, body, .. } = spec;
    Ok(ContainerInspectResponse {
        id: Some(format!("id-{name}")),
        name: Some(format!("/{name}")),
        config: Some(ContainerConfig {
            image: Some(image.name.clone()),
            labels: Some(spec.labels()?),
            env: body.env.clone(),
            cmd: body.cmd.clone(),
            entrypoint: body.entrypoint.clone(),
            user: body.user.clone(),
            working_dir: body.working_dir.clone(),
            healthcheck: body.healthcheck.clone(),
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

fn recreated(spec: ContainerSpec, reason: Difference) -> Change { Change::Recreate { id: format!("id-{}", spec.name), spec: Box::new(spec), reasons: NEVec::new(reason) } }

fn created(held: ContainerInspectResponse) -> ContainerInspectResponse {
    ContainerInspectResponse { state: Some(ContainerState { status: Some(ContainerStateStatusEnum::CREATED), ..ContainerState::default() }), ..held }
}

fn limited(spec: ContainerSpec, limits: fn(HostConfig) -> HostConfig) -> ContainerSpec {
    let ContainerCreateBody { host_config, .. } = spec.body.clone();
    ContainerSpec { body: ContainerCreateBody { host_config: host_config.map(limits), ..spec.body.clone() }, ..spec }
}

fn restarting(name: RestartPolicyNameEnum, retries: i64) -> RestartPolicy { RestartPolicy { name: Some(name), maximum_retry_count: Some(retries) } }

// --- [BODIES]

#[rstest]
#[case::linux(Os::Linux, Some(vec!["host.docker.internal:172.17.0.1".to_owned()]))]
#[case::mac(Os::Macos, None)]
fn a_bare_container_starts_with_a_project_address_and_a_host_route(#[case] system: Os, #[case] extra_hosts: Option<Vec<String>>) -> Result<(), Failure> {
    let requested = search("", system)?;
    let body = requested.body;
    let host = body.host_config.unwrap_or_default();
    let aliases = body.networking_config.and_then(|network| network.endpoints_config).and_then(|mut endpoints| endpoints.remove("zirbana.tools.local")).and_then(|endpoint| endpoint.aliases);
    assert_eq!((requested.name.as_str(), requested.started, requested.image.name.as_str(), body.stop_timeout), (SEARCH, true, IMAGE, Some(10)));
    assert_eq!((host.network_mode.as_deref(), aliases, host.extra_hosts), (Some("zirbana.tools.local"), Some(vec!["search".to_owned()]), extra_hosts));
    assert_eq!(host.restart_policy, Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0)));
    Ok(())
}

#[rstest]
#[case::manual_and_never_stopped_by_int(r#","keep":{"start":"manual","restart":"never","stop":{"signal":"INT","within":"1s 1us"}}"#, Some(restarting(RestartPolicyNameEnum::NO, 0)), 2, Some("SIGINT"))]
#[case::on_failure_thrice(r#","keep":{"start":"manual","restart":"on-failure","attempts":3,"stop":{"within":"1us"}}"#, Some(restarting(RestartPolicyNameEnum::ON_FAILURE, 3)), 1, None)]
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
    assert_eq!((plan.create.as_slice(), plan.remove.as_slice()), (&[][..], &[][..]), "ancillary operations for {stated}");
    let change = match plan.levels.as_slice() {
        [level] => level.as_slice(),
        _ => &[],
    };
    match (in_place, change) {
        (true, [Change::Update { id: held, name, body }]) => {
            let updated = serde_json::to_value(body)?;
            let applied = patch.keys().filter_map(|field| Some((field.clone(), updated.get(field)?.clone()))).collect::<serde_json::Map<_, _>>();
            assert_eq!((held, name.as_str(), &applied), (&id, SEARCH, patch), "live update for {stated}");
        }
        (false, [Change::Recreate { id: held, reasons, .. }]) => assert_eq!((held, reasons.last()), (&id, &difference("HostConfig.Ulimits")), "creation settings for {stated}"),
        (_, other) => return Err(io::Error::other(format!("live update {in_place} for {stated}, got {other:?}")).into()),
    }
    Ok(())
}

// --- [PLANS]

#[rstest]
#[case::as_held(identity, identity, |spec: ContainerSpec| Change::Unchanged { name: spec.name })]
#[case::config_hash_differs(identity, |held| relabelled(held, "zirbana.config-hash", &"0".repeat(64)), |spec| recreated(spec, difference("Config.Labels.zirbana.config-hash")))]
#[case::uploads_held_where_none_are_wanted(identity, |held| relabelled(held, "zirbana.uploads", &"0".repeat(64)), |spec| recreated(spec, difference("Config.Labels.zirbana.uploads")))]
#[case::deadline_alone_differs(identity, |held| relabelled(held, "zirbana.deadline", "2026-11-30T00:00:00Z"), |spec: ContainerSpec| Change::Unchanged { name: spec.name })]
#[case::made_and_never_started(identity, created, |spec: ContainerSpec| Change::Start { id: format!("id-{}", spec.name), spec: Box::new(spec), update: None })]
#[case::made_and_never_started_where_a_supervisor_starts_it(|spec: ContainerSpec| ContainerSpec { started: false, ..spec }, created, |spec: ContainerSpec| Change::Unchanged { name: spec.name })]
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
#[case::image_drift(identity, |held: ContainerInspectResponse| ContainerInspectResponse {
    config: held.config.map(|config| ContainerConfig { image: Some("docker.io/library/busybox:1.36.1".to_owned()), ..config }),
    ..held
}, |spec| recreated(spec, difference("Config.Image")))]
#[case::unrelated_label(identity, |held| relabelled(held, "com.example.owner", "ops"), |spec: ContainerSpec| Change::Unchanged { name: spec.name })]
#[case::restore_default_restart_policy(
    identity,
    |held: ContainerInspectResponse| ContainerInspectResponse {
        host_config: held.host_config.map(|host| HostConfig { restart_policy: Some(restarting(RestartPolicyNameEnum::ALWAYS, 0)), ..host }),
        ..held
    },
    |spec: ContainerSpec| Change::Update {
        id: format!("id-{}", spec.name), name: spec.name,
        body: Box::new(ContainerUpdateBody { restart_policy: Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0)), ..ContainerUpdateBody::default() })
    }
)]
#[case::resource_held_that_the_row_leaves_unset(
    identity,
    |held: ContainerInspectResponse| ContainerInspectResponse { host_config: held.host_config.map(|host| HostConfig { memory: Some(67_108_864), ..host }), ..held },
    |spec| recreated(spec, difference("HostConfig"))
)]
#[case::memory_rising_with_its_swap(
    |spec| limited(spec, |host| HostConfig { memory: Some(268_435_456), memory_swap: Some(268_435_456), ..host }),
    |held: ContainerInspectResponse| ContainerInspectResponse { host_config: held.host_config.map(|host| HostConfig { memory: Some(134_217_728), memory_swap: Some(268_435_456), ..host }), ..held },
    |spec: ContainerSpec| Change::Update {
        id: format!("id-{}", spec.name),
        name: spec.name,
        body: Box::new(ContainerUpdateBody {
            memory: Some(268_435_456),
            memory_swap: Some(268_435_456),
            ..ContainerUpdateBody::default()
        }),
    }
)]
fn held_container_is_planned_from_its_labels_and_the_settings_docker_changes_in_place(
    #[case] stated: fn(ContainerSpec) -> ContainerSpec,
    #[case] observed: fn(ContainerInspectResponse) -> ContainerInspectResponse,
    #[case] want: fn(ContainerSpec) -> Change,
) -> Result<(), Failure> {
    let bare = search(r#","command":["sleep","300"]"#, Os::Linux)?;
    let (held, stated) = (observed(holding(&bare)?), stated(bare));
    let plan = Plan::new(&tools()?, slice::from_ref(&stated), &[], &Observation { containers: vec![held.clone()], networks: vec![owned()], ..Observation::default() })?;
    assert_eq!(plan.levels, vec![vec![want(stated)]], "held as {held:?}");
    Ok(())
}

#[test]
fn native_drift_distinguishes_image_identity_from_inherited_settings_and_assigned_ports() -> Result<(), Failure> {
    const CONTAINER: &str = "3e534fe22763";
    const IMAGE_ID: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mut requested = search("", Os::Linux)?;
    requested.body.env = Some(vec!["APP_MODE=production".to_owned()]);
    let binding = PortBinding { host_ip: None, host_port: None };
    requested.body.host_config.get_or_insert_default().port_bindings = Some(HashMap::from([("8080/tcp".to_owned(), Some(vec![binding]))]));
    let observed = holding(&requested)?;
    let live = |port: &str| {
        serde_path_to_error::deserialize::<_, PortMap>(json!({
            "8080/tcp": [{"HostIp":"0.0.0.0","HostPort":"49160"}, {"HostIp":"::","HostPort":port}]
        }))
    };
    let observed = ContainerInspectResponse {
        id: Some(CONTAINER.to_owned()),
        image: Some(IMAGE_ID.to_owned()),
        config: Some(ContainerConfig {
            image: Some(format!("busybox@{DIGEST}")),
            env: Some(vec!["LANG=C.UTF-8".to_owned(), "APP_MODE=production".to_owned()]),
            cmd: Some(vec!["serve".to_owned()]),
            ..observed.config.unwrap_or_default()
        }),
        state: Some(ContainerState { running: Some(true), status: Some(ContainerStateStatusEnum::RUNNING), ..ContainerState::default() }),
        network_settings: Some(serde_path_to_error::deserialize(json!({
            "Ports": live("49160")?,
            "Networks": {"zirbana.tools.local": {"Aliases": ["search"], "NetworkID": "project-bridge", "IPAddress": "172.31.0.2"}}
        }))?),
        ..observed
    };
    let image = ImageInspect {
        repo_digests: Some(vec![IMAGE.to_owned()]),
        config: Some(ImageConfig { env: Some(vec!["APP_MODE=development".to_owned(), "LANG=C.UTF-8".to_owned()]), cmd: Some(vec!["serve".to_owned()]), ..ImageConfig::default() }),
        ..ImageInspect::default()
    };
    let project = tools()?;
    let plan = |held, inspected| {
        Plan::new(
            &project,
            slice::from_ref(&requested),
            &[],
            &Observation { containers: vec![held], networks: vec![owned()], images: BTreeMap::from([(IMAGE_ID.to_owned(), inspected)]), ..Observation::default() },
        )
    };
    let replace = |reasons| vec![vec![Change::Recreate { id: CONTAINER.to_owned(), spec: Box::new(requested.clone()), reasons }]];
    assert_eq!(requested.differences(&observed, Some(&image))?, []);
    assert_eq!(plan(observed.clone(), image.clone())?, Plan { levels: vec![vec![Change::Unchanged { name: SEARCH.to_owned() }]], ..Plan::default() });

    let other = ImageInspect { repo_digests: Some(vec![format!("docker.io/library/busybox@{IMAGE_ID}")]), ..image.clone() };
    assert_eq!(requested.differences(&observed, Some(&other))?, [Difference::IMAGE]);
    assert_eq!(plan(observed.clone(), other)?.levels, replace(nev![Difference::IMAGE]));

    let misconnected = ContainerInspectResponse {
        network_settings: Some(serde_path_to_error::deserialize(json!({
            "Ports": live("49160")?,
            "Networks": {"zirbana.tools.local": {"Aliases": ["search"], "NetworkID": "previous-bridge", "IPAddress": "172.31.0.2"}}
        }))?),
        ..observed.clone()
    };
    assert_eq!(plan(misconnected, image.clone())?.levels, replace(nev![Difference::NETWORKS]), "the alias survives the bridge, but the running attachment still points to its prior ID");

    let amended = ContainerInspectResponse {
        config: Some(ContainerConfig {
            env: Some(vec!["LANG=C.UTF-8".to_owned(), "APP_MODE=development".to_owned()]),
            cmd: Some(vec!["maintenance".to_owned()]),
            ..observed.config.clone().unwrap_or_default()
        }),
        network_settings: Some(NetworkSettings { ports: Some(live("0")?), ..observed.network_settings.clone().unwrap_or_default() }),
        ..observed
    };
    assert_eq!(plan(amended, image)?.levels, replace(nev![difference("Config.Env"), difference("Config.Cmd"), difference("HostConfig.PortBindings")]));
    Ok(())
}

#[rstest]
#[case::started_and_probed_by_its_helper(r#","keep":{"ready":{"tcp":8080}}"#, true)]
#[case::left_stopped(r#","keep":{"start":"manual","ready":{"tcp":8080}}"#, false)]
#[case::probed_in_itself(r#","keep":{"ready":{"exec":["true"]}}"#, false)]
fn first_container_of_a_project_takes_its_pulls_and_network_before_it(#[case] fields: &str, #[case] helped: bool) -> Result<(), Failure> {
    let search = search(fields, Os::Linux)?;
    let application = pinned(IMAGE)?;
    let pulled = [application.clone()].into_iter().chain(helped.then(probe_image).transpose()?).collect::<Vec<_>>();
    let bridge =
        NetworkCreateRequest { name: "zirbana.tools.local".to_owned(), driver: Some("bridge".to_owned()), labels: Some(labels([("zirbana.project", PROJECT)])), ..NetworkCreateRequest::default() };
    let want = Plan { create: vec![Change::CreateNetwork(Box::new(bridge))], levels: vec![vec![Change::Create(Box::new(search.clone()))]], ..Plan::default() };
    let plan = Plan::new(&tools()?, slice::from_ref(&search), &[], &Observation::default())?;
    let other_revision = PinnedImage { digest: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse()?, ..application.clone() };
    assert_eq!((plan.images([&other_revision, &application, &application])?, plan), (pulled, want), "fields: {fields}");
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
    let want = Plan {
        create: vec![
            Change::Remove { name: format!("a1b2c3d4e5f6_{SEARCH}"), id: format!("id-a1b2c3d4e5f6_{SEARCH}") },
            Change::Remove { name: "zirbana.tools.local.old".to_owned(), id: "id-zirbana.tools.local.old".to_owned() },
        ],
        levels: vec![vec![Change::Unchanged { name: SEARCH.to_owned() }]],
        remove: vec![Change::RemoveNetwork { name: "zirbana.tools.local.old".to_owned(), id: "old-network".to_owned() }],
        ..Plan::default()
    };
    assert_eq!(
        Plan::new(&tools()?, slice::from_ref(&search), &[], &Observation { containers: observed.clone(), networks: networks.to_vec(), network_members, ..Observation::default() })?,
        want,
        "observed {observed:?}"
    );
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
        Conflict { name: "zirbana.tools.local.cache".to_owned(), owner: ConflictOwner::Container(Some("bc3456789abc".to_owned())) },
        Conflict { name: SEARCH.to_owned(), owner: ConflictOwner::Container(Some("ab23456789ab".to_owned())) },
        Conflict { name: "zirbana.tools.local".to_owned(), owner: ConflictOwner::Network(Some("project-brid".to_owned())) }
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

// --- [IMAGES]

#[rstest]
#[case::basic(Credential::new("Aladdin".to_owned(), "open sesame".into()), [Some("Aladdin"), Some("open sesame"), None])]
#[case::bearer(Credential::bearer("fixture-bearer-scope:pull".into()), [None, None, Some("fixture-bearer-scope:pull")])]
#[tokio::test]
async fn a_signed_pull_sends_the_credential_to_docker_and_checks_the_acquired_identity(#[case] credential: Credential, #[case] expected: [Option<&str>; 3]) -> Result<(), Box<dyn core::error::Error>> {
    let application = pinned(IMAGE)?;
    let image = PinnedImage { credential: Some(HostCredential { host: Host::DOCKER_HUB, credential }), ..application };
    let search = search("", Os::Linux)?;
    let plan = Plan::new(&tools()?, slice::from_ref(&search), &[], &Observation::default())?;
    let acquired = plan.images([&image])?;
    let [image] = acquired.as_slice() else { return Err("one acquisition for the requested image".into()) };
    assert_eq!(image.to_string(), format!("{IMAGE} with the credential of docker.io"));
    let shown = format!("{image:?}");
    assert!(expected.into_iter().flatten().all(|piece| !shown.contains(piece)));

    let (_home, docker, peer) = docker_peer()?;
    let deadline = Duration::from_secs(8);
    let server = tokio::task::spawn_blocking(move || {
        let replies = [
            (404, r#"{"message":"No such image"}"#.to_owned()),
            (200, "{\"status\":\"Pull complete\"}\n".to_owned()),
            (200, json!({"Id": format!("sha256:{}", "1".repeat(64)), "RepoDigests": [IMAGE]}).to_string()),
        ];
        replies
            .into_iter()
            .map(|(status, reply)| {
                let request = peer.recv_timeout(deadline)?.ok_or_else(|| io::Error::other("Docker did not request the next image operation"))?;
                let auth = request.headers().iter().find(|header| header.field.equiv("X-Registry-Auth")).map(|header| header.value.as_str().to_owned());
                let observed = (request.method().clone(), request.url().to_owned(), auth);
                request.respond(Response::from_string(reply).with_status_code(status))?;
                Ok(observed)
            })
            .collect::<io::Result<Vec<_>>>()
    });
    let (attempted, observed) = tokio::join!(tokio::time::timeout(deadline, docker.acquire(image, None)), server);
    attempted??;
    let observed = observed??;
    let [(Method::Get, before, None), (Method::Post, pull, Some(auth)), (Method::Get, after, None)] = observed.as_slice() else {
        return Err("expected inspect, signed image creation, and verification requests".into());
    };
    let inspected = format!("/images/{IMAGE}/json");
    assert!(before.ends_with(&inspected) || before.ends_with(&inspected.replace('@', "%40")), "image inspection {before}");
    assert_eq!(after, before);
    let (path, query) = pull.split_once('?').ok_or("Docker's image creation query")?;
    assert!(path.ends_with("/images/create"), "image acquisition {path}");
    assert_eq!(url::form_urlencoded::parse(query.as_bytes()).find_map(|(key, value)| (key == "fromImage").then_some(value)).as_deref(), Some(IMAGE));
    let author: DockerCredentials = zirbana::decoding::read(&URL_SAFE.decode(auth)?)?;
    assert_eq!([author.username.as_deref(), author.password.as_deref(), author.registrytoken.as_deref()], expected);
    Ok(())
}

// --- [DOCKER]

#[rstest]
#[case::too_new_a_client(400, "client version 1.53 is too new. Maximum supported API version is 1.47", true)]
#[case::another_refusal(400, "invalid filter 'labl'", false)]
#[case::another_status(500, "client version 1.53 is too new. Maximum supported API version is 1.47", false)]
fn docker_older_than_the_api_the_engine_names_is_known_by_its_refusal(#[case] status: u16, #[case] message: &str, #[case] older: bool) {
    let refusal = DockerError::from(Error::DockerResponseServerError { status_code: status, message: message.to_owned() });
    assert_eq!(matches!(refusal, DockerError::Outdated { .. }), older, "{status}: {message}");
}

#[rstest]
#[case::held_loopback_port(
    500,
    "driver failed programming external connectivity on endpoint zirbana.shop.local.postgres (8d3f0e5a7c1b2d4e6f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6): \
     Bind for 127.0.0.1:54321 failed: port is already allocated",
    Some(const { NonZero::new(54_321).unwrap() })
)]
#[case::another_status(
    400,
    "driver failed programming external connectivity on endpoint zirbana.shop.local.postgres (8d3f0e5a7c1b2d4e6f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6): \
     Bind for 127.0.0.1:54321 failed: port is already allocated",
    None
)]
#[case::an_older_daemon(500, "client version 1.53 is too new. Maximum supported API version is 1.47", None)]
fn loopback_port_another_container_holds_is_named_by_dockers_refused_start(#[case] status: u16, #[case] message: &str, #[case] port: Option<NonZero<u16>>) {
    let refusal = DockerError::from(Error::DockerResponseServerError { status_code: status, message: message.to_owned() });
    let named = match refusal {
        DockerError::PortAllocated { port, .. } => Some(port),
        _ => None,
    };
    assert_eq!(named, port, "{status}: {message}");
}
