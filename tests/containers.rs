mod access;
mod bases;
mod deadline;
mod execution;
mod guest;
mod members;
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
use std::path::{Path, PathBuf};
use std::slice;

use bollard_stubs::models::{
    ContainerConfig, ContainerCreateBody, ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, ContainerSummary, ContainerUpdateBody, EndpointSettings, HealthConfig, HostConfig,
    HostConfigLogConfig, Mount, MountType, Network, NetworkCreateRequest, NetworkSettings, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum,
};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use oci_spec::image::{Digest, Platform, PlatformBuilder};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_docker::container::{ImageSelector, Wanted, wanted};
use zirbana_docker::deadline::Record;
use zirbana_docker::endpoint::{Daemon, Gateway, Store, allocated, endpoint, outdated};
use zirbana_docker::error::{DockerError, Held, Holder};
use zirbana_docker::project::{Project, project};
use zirbana_docker::readiness::{PIN, tried};
use zirbana_docker::rollout::{Change, ProjectObservation, Steps, planned};
use zirbana_image::registry::Digests;
use zirbana_document::error::{DocumentError, Refusal};
use zirbana_document::host::Os;
use zirbana_document::local::Container;
use zirbana_document::names::Name;
use zirbana_document::process::{Keep, Restart, Start};
use zirbana_document::registry::Registry;
use zirbana_image::acquisition::{Image, ImageSource, RegistryAuth, select_acquisitions};
use zirbana_image::error::ImageError;
use zirbana_image::registry::{AuthConfig, AuthConfigError, want_registry};
use zirbana_plan::folder::EngineHome;
use zirbana_plan::resources::resolved;

use crate::document::decode;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const IMAGE: &str = "docker.io/library/busybox@sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

pub(crate) const DIGEST: &str = "sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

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
    Image(#[from] ImageError),
    #[error(transparent)]
    Shares(#[from] zirbana_shares::error::SharesError),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Oci(#[from] OciSpecError),
    #[error(transparent)]
    Reference(#[from] oci_spec::distribution::ParseError),
    #[error("{0} containers where the document declares one")]
    Containers(usize),
    #[error(transparent)]
    Auth(#[from] AuthConfigError),
    #[error("the auth config holds no credential")]
    Unheld,
    #[error("{}", _0.first())]
    Dockers(NEVec<DockerError>),
    #[error("the reverse proxy holds no fronts file")]
    Unfronted,
    #[error("`parts` gave no machine of the one part it was handed")]
    Machineless,
}

impl From<NEVec<DockerError>> for Failure {
    fn from(value: NEVec<DockerError>) -> Self { Self::Dockers(value) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

pub(crate) fn tools() -> Result<Project, Failure> { Ok(project(&Name::try_new("tools")?, &Name::try_new("local")?)) }

pub(crate) fn platform(arch: &str) -> Result<Platform, Failure> { Ok(PlatformBuilder::default().os("linux").architecture(arch).build()?) }

pub(crate) fn labels<const N: usize>(pairs: [(&str, &str); N]) -> HashMap<String, String> { pairs.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

pub(crate) fn logs() -> HostConfigLogConfig {
    let options = [("max-size", "50000000"), ("max-file", "1"), ("tag", "{{.Name}}"), ("labels", "zirbana.project,zirbana.name")];
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(labels(options)) }
}

pub(crate) fn row(name: &str, fields: &str, system: Os) -> Result<Container<Keep<Start, Restart, NonZero<u16>>>, Failure> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"containers":[{{"id":"container:{name}","image":"busybox:1.37.0"{fields}}}]}}}}"#))?;
    let resources = resolved(&document, system).map_err(Failure::Resolved)?;
    let [container] = <[Container<Keep<Start, Restart, NonZero<u16>>>; 1]>::try_from(resources.containers).map_err(|containers| Failure::Containers(containers.len()))?;
    Ok(container)
}

fn wanted_of(container: &Container<Keep<Start, Restart, NonZero<u16>>>, system: Os, observed: &[ContainerInspectResponse], records: &BTreeMap<String, Record>) -> Result<Wanted, Failure> {
    let gateway = match system {
        Os::Linux => Gateway::Bridge(BRIDGE.into()),
        Os::Macos => Gateway::Native,
    };
    let selected = Image::from_reference(IMAGE, DIGEST).selector();
    Ok(wanted(&tools()?, container, gateway, &selected, NOW, observed, records)?)
}

pub(crate) fn search(fields: &str, system: Os) -> Result<Wanted, Failure> { wanted_of(&row("search", fields, system)?, system, &[], &BTreeMap::new()) }

pub(crate) fn holding(wanted: &Wanted) -> ContainerInspectResponse {
    ContainerInspectResponse {
        id: Some(format!("id-{}", wanted.name)),
        name: Some(format!("/{}", wanted.name)),
        config: Some(ContainerConfig {
            image: wanted.body.image.clone(),
            labels: wanted.body.labels.clone(),
            env: wanted.body.env.clone(),
            cmd: wanted.body.cmd.clone(),
            entrypoint: wanted.body.entrypoint.clone(),
            user: wanted.body.user.clone(),
            working_dir: wanted.body.working_dir.clone(),
            healthcheck: wanted.body.healthcheck.clone(),
            stop_signal: wanted.body.stop_signal.clone(),
            stop_timeout: wanted.body.stop_timeout,
            ..ContainerConfig::default()
        }),
        host_config: wanted.body.host_config.clone(),
        network_settings: Some(NetworkSettings { networks: wanted.body.networking_config.as_ref().and_then(|config| config.endpoints_config.clone()), ..NetworkSettings::default() }),
        ..ContainerInspectResponse::default()
    }
}

pub(crate) fn owned() -> Network {
    Network { name: Some("zirbana.tools.local".to_owned()), id: Some("project-bridge".to_owned()), labels: Some(labels([("zirbana.project", PROJECT)])), ..Network::default() }
}

fn relabelled(held: ContainerInspectResponse, key: &str, value: &str) -> ContainerInspectResponse {
    let config = held.config.unwrap_or_default();
    let labels = config.labels.into_iter().flatten().chain([(key.to_owned(), value.to_owned())]).collect();
    ContainerInspectResponse { config: Some(ContainerConfig { labels: Some(labels), ..config }), ..held }
}

fn recreated(wanted: Wanted) -> Change { Change::Recreate { id: format!("id-{}", wanted.name), wanted: Box::new(wanted) } }

fn created(held: ContainerInspectResponse) -> ContainerInspectResponse {
    ContainerInspectResponse { state: Some(ContainerState { status: Some(ContainerStateStatusEnum::CREATED), ..ContainerState::default() }), ..held }
}

fn limited(row: Wanted, limits: fn(HostConfig) -> HostConfig) -> Wanted { Wanted { body: ContainerCreateBody { host_config: row.body.host_config.clone().map(limits), ..row.body.clone() }, ..row } }

fn restarting(name: RestartPolicyNameEnum, retries: i64) -> RestartPolicy { RestartPolicy { name: Some(name), maximum_retry_count: Some(retries) } }

// --- [BODIES]

#[rstest]
#[case::linux(Os::Linux, Some(vec!["host.docker.internal:172.17.0.1".to_owned()]))]
#[case::mac(Os::Macos, None)]
fn bare_container_reaches_docker_named_labelled_and_kept_by_the_defaults_of_this_product(#[case] system: Os, #[case] extra_hosts: Option<Vec<String>>) -> Result<(), Failure> {
    let alias = EndpointSettings { aliases: Some(vec!["search".to_owned()]), ..EndpointSettings::default() };
    let want = Wanted {
        name: SEARCH.to_owned(),
        body: ContainerCreateBody {
            image: Some(IMAGE.to_owned()),
            healthcheck: Some(HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() }),
            stop_timeout: Some(10),
            labels: Some(labels([("zirbana.project", PROJECT), ("zirbana.name", "container:search"), ("zirbana.image", DIGEST), ("zirbana.lifetime", "stable")])),
            networking_config: Some(NetworkingConfig { endpoints_config: Some(HashMap::from([("zirbana.tools.local".to_owned(), alias)])) }),
            host_config: Some(HostConfig {
                restart_policy: Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0)),
                log_config: Some(logs()),
                network_mode: Some("zirbana.tools.local".to_owned()),
                extra_hosts,
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        },
        started: true,
        gate: None,
        image: ImageSelector { name: IMAGE.to_owned(), digest: DIGEST.parse()? },
        uploads: Vec::new(),
    };
    let mut requested = search("", system)?;
    assert!(requested.body.labels.as_mut().and_then(|labels| labels.remove("zirbana.config-hash")).is_some(), "a managed container needs a configuration fingerprint for drift repair");
    assert_eq!(requested, want, "defaults of a bare container of `busybox:1.37.0` on {system:?}");
    Ok(())
}

#[rstest]
#[case::manual_and_never_stopped_by_int(
    r#","keep":{"start":"manual","restart":"never","stop":{"signal":"INT","within":"1s 1us"}}"#,
    Some(restarting(RestartPolicyNameEnum::NO, 0)),
    None,
    false,
    2,
    Some("SIGINT")
)]
#[case::on_failure_thrice(r#","keep":{"start":"manual","restart":"on-failure","attempts":3,"stop":{"within":"1us"}}"#, Some(restarting(RestartPolicyNameEnum::ON_FAILURE, 3)), None, false, 1, None)]
#[case::ephemeral_removed_at_its_stop(r#","lifetime":"ephemeral","keep":{"stop":{"within":"1s"}}"#, Some(restarting(RestartPolicyNameEnum::NO, 0)), Some(true), false, 1, None)]
fn keep_and_lifetime_reach_docker_as_its_restart_policy_removal_start_and_stop(
    #[case] fields: &str,
    #[case] policy: Option<RestartPolicy>,
    #[case] auto_remove: Option<bool>,
    #[case] started: bool,
    #[case] stop_timeout: i64,
    #[case] stop_signal: Option<&str>,
) -> Result<(), Failure> {
    let wanted = search(fields, Os::Linux)?;
    let host = wanted.body.host_config.unwrap_or_default();
    let got = (host.restart_policy, host.auto_remove, wanted.started, wanted.body.stop_timeout, wanted.body.stop_signal);
    assert_eq!(got, (policy, auto_remove, started, Some(stop_timeout), stop_signal.map(str::to_owned)), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::expiring(r#","lifetime":{"expiring":{"time":"1h 30m"}}"#, "expiring", None)]
#[case::expiring_renewed_by_activity(r#","lifetime":{"expiring":{"time":"1h 30m","renew":"activity"}}"#, "expiring", Some(("activity", "1h 30m")))]
fn lifetime_and_its_renewal_reach_docker_as_labels(#[case] fields: &str, #[case] lifetime: &str, #[case] renewal: Option<(&str, &str)>) -> Result<(), Failure> {
    let labels = search(fields, Os::Linux)?.body.labels.unwrap_or_default();
    let label = |key: &str| labels.get(key).map(String::as_str);
    assert_eq!((label("zirbana.lifetime"), label("zirbana.renew").zip(label("zirbana.time"))), (Some(lifetime), renewal), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::cpu_shares(json!({ "CpuShares": 512 }), true)]
#[case::memory(json!({ "Memory": 67_108_864 }), true)]
#[case::blkio_weight(json!({ "BlkioWeight": 500 }), true)]
#[case::cpu_period(json!({ "CpuPeriod": 100_000 }), true)]
#[case::cpu_quota(json!({ "CpuQuota": 50_000 }), true)]
#[case::cpu_realtime_period(json!({ "CpuRealtimePeriod": 1_000_000 }), true)]
#[case::cpu_realtime_runtime(json!({ "CpuRealtimeRuntime": 950_000 }), true)]
#[case::cpuset_cpus(json!({ "CpusetCpus": "0-1" }), true)]
#[case::cpuset_mems(json!({ "CpusetMems": "0" }), true)]
#[case::memory_reservation(json!({ "MemoryReservation": 33_554_432 }), true)]
#[case::memory_with_explicit_swap(json!({ "Memory": 67_108_864, "MemorySwap": 100_663_296 }), true)]
#[case::nano_cpus(json!({ "NanoCpus": 1_500_000_000 }), true)]
#[case::pids_limit(json!({ "PidsLimit": 512 }), true)]
#[case::restart_policy(json!({ "RestartPolicy": { "Name": "always", "MaximumRetryCount": 0 } }), true)]
#[case::cgroup_parent(json!({ "CgroupParent": "zirbana.slice" }), false)]
#[case::blkio_weight_device(json!({ "BlkioWeightDevice": [{ "Path": "/dev/vda", "Weight": 500 }] }), true)]
#[case::blkio_device_read_bps(json!({ "BlkioDeviceReadBps": [{ "Path": "/dev/vda", "Rate": 4096 }] }), true)]
#[case::blkio_device_write_bps(json!({ "BlkioDeviceWriteBps": [{ "Path": "/dev/vda", "Rate": 4096 }] }), true)]
#[case::blkio_device_read_iops(json!({ "BlkioDeviceReadIOps": [{ "Path": "/dev/vda", "Rate": 100 }] }), true)]
#[case::blkio_device_write_iops(json!({ "BlkioDeviceWriteIOps": [{ "Path": "/dev/vda", "Rate": 100 }] }), true)]
#[case::devices(json!({ "Devices": [{ "PathOnHost": "/dev/fuse", "PathInContainer": "/dev/fuse", "CgroupPermissions": "rwm" }] }), false)]
#[case::device_cgroup_rules(json!({ "DeviceCgroupRules": ["c 10:229 rwm"] }), false)]
#[case::device_requests(json!({ "DeviceRequests": [{ "Driver": "nvidia", "Count": -1, "Capabilities": [["gpu"]] }] }), false)]
#[case::memory_swappiness(json!({ "MemorySwappiness": 60 }), false)]
#[case::oom_kill_disable(json!({ "OomKillDisable": true }), false)]
#[case::init(json!({ "Init": true }), false)]
#[case::ulimits(json!({ "Ulimits": [{ "Name": "nofile", "Soft": 1024, "Hard": 2048 }] }), false)]
#[case::cpu_count(json!({ "CpuCount": 2 }), false)]
#[case::cpu_percent(json!({ "CpuPercent": 50 }), false)]
#[case::io_maximum_iops(json!({ "IOMaximumIOps": 1000 }), false)]
#[case::io_maximum_bandwidth(json!({ "IOMaximumBandwidth": 1_048_576 }), false)]
fn docker_mutability_determines_whether_a_container_keeps_its_id(#[case] stated: Value, #[case] in_place: bool) -> Result<(), Failure> {
    let current = search("", Os::Linux)?;
    let observed = ProjectObservation { containers: vec![holding(&current)], networks: vec![owned()], ..ProjectObservation::default() };
    let patch: serde_json::Map<String, Value> = serde_json::from_value(stated.clone())?;
    let mut settings = serde_json::to_value(current.body.host_config.as_ref()).and_then(serde_json::from_value::<serde_json::Map<String, Value>>)?;
    settings.extend(patch.clone());
    let wanted = Wanted {
        body: ContainerCreateBody { host_config: Some(serde_json::from_value(Value::Object(settings))?), ..current.body },
        ..current
    };
    let steps = planned(&tools()?, slice::from_ref(&wanted), &[], &observed)?;
    let id = format!("id-{SEARCH}");
    assert_eq!((steps.prepared.as_slice(), steps.cleared.as_slice()), (&[][..], &[][..]), "ancillary operations for {stated}");
    let change = match steps.waves.as_slice() {
        [wave] => wave.as_slice(),
        _ => &[],
    };
    match (in_place, change) {
        (true, [Change::Update { id: held, name, body }]) => {
            let updated = serde_json::to_value(body)?;
            let applied = patch.keys().map(|field| (field.clone(), updated[field].clone())).collect::<serde_json::Map<_, _>>();
            assert_eq!((held, name.as_str(), applied), (&id, SEARCH, patch), "live update for {stated}");
        }
        (false, _) => assert_eq!(change, [recreated(wanted)], "creation settings for {stated}"),
        (true, _) => panic!("expected a live update for {stated}, got {change:?}"),
    };
    Ok(())
}

// --- [PLANS]

#[rstest]
#[case::as_held(identity, identity, |row: Wanted| Change::Unchanged { name: row.name })]
#[case::config_hash_differs(identity, |held| relabelled(held, "zirbana.config-hash", &"0".repeat(64)), recreated)]
#[case::image_digest_differs(identity, |held| relabelled(held, "zirbana.image", "sha256:0e9d8c7b6a5f4e3d2c1b0a9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b"), recreated)]
#[case::uploads_held_where_none_are_wanted(identity, |held| relabelled(held, "zirbana.uploads", &"0".repeat(64)), recreated)]
#[case::deadline_alone_differs(identity, |held| relabelled(held, "zirbana.deadline", "2026-11-30T00:00:00Z"), |row: Wanted| Change::Unchanged { name: row.name })]
#[case::made_and_never_started(identity, created, |wanted: Wanted| Change::Start { id: format!("id-{}", wanted.name), wanted: Box::new(wanted), update: None })]
#[case::made_and_never_started_where_a_supervisor_starts_it(|row: Wanted| Wanted { started: false, ..row }, created, |row: Wanted| Change::Unchanged { name: row.name })]
#[case::dead_even_with_current_revision(
    identity,
    |held| ContainerInspectResponse { state: Some(ContainerState { status: Some(ContainerStateStatusEnum::DEAD), ..ContainerState::default() }), ..held },
    recreated
)]
#[case::alias_drift(identity, |held: ContainerInspectResponse| {
    let network_settings = held.network_settings.map(|settings| {
        let networks = settings.networks.map(|networks| networks.into_iter().map(|(name, endpoint)| (name, EndpointSettings {
            aliases: Some(vec!["different".to_owned()]), ..endpoint
        })).collect());
        NetworkSettings { networks, ..settings }
    });
    ContainerInspectResponse { network_settings, ..held }
}, recreated)]
#[case::image_drift(identity, |held: ContainerInspectResponse| ContainerInspectResponse {
    config: held.config.map(|config| ContainerConfig { image: Some("docker.io/library/busybox:1.36.1".to_owned()), ..config }),
    ..held
}, recreated)]
#[case::command_drift(identity, |held: ContainerInspectResponse| ContainerInspectResponse {
    config: held.config.map(|config| ContainerConfig { cmd: Some(vec!["other".to_owned()]), ..config }),
    ..held
}, recreated)]
#[case::unrelated_label(identity, |held| relabelled(held, "com.example.owner", "ops"), |row: Wanted| Change::Unchanged { name: row.name })]
#[case::restart_policy_differs(
    identity,
    |held: ContainerInspectResponse| {
        let always = Some(restarting(RestartPolicyNameEnum::ALWAYS, 0));
        ContainerInspectResponse { host_config: held.host_config.map(|host| HostConfig { restart_policy: always, ..host }), ..held }
    },
    |row: Wanted| {
        let restart_policy = Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0));
        Change::Update { id: format!("id-{}", row.name), name: row.name, body: Box::new(ContainerUpdateBody { restart_policy, ..ContainerUpdateBody::default() }) }
    }
)]
#[case::resource_held_that_the_row_leaves_unset(
    identity,
    |held: ContainerInspectResponse| ContainerInspectResponse { host_config: held.host_config.map(|host| HostConfig { memory: Some(67_108_864), ..host }), ..held },
    recreated
)]
#[case::resource_stated_and_held_unset(
    |row| limited(row, |host| HostConfig { nano_cpus: Some(1_000_000_000), ..host }),
    identity,
    |row: Wanted| Change::Update {
        id: format!("id-{}", row.name),
        name: row.name,
        body: Box::new(ContainerUpdateBody { nano_cpus: Some(1_000_000_000), ..ContainerUpdateBody::default() }),
    }
)]
#[case::memory_rising_with_its_swap(
    |row| limited(row, |host| HostConfig { memory: Some(268_435_456), memory_swap: Some(268_435_456), ..host }),
    |held: ContainerInspectResponse| ContainerInspectResponse { host_config: held.host_config.map(|host| HostConfig { memory: Some(134_217_728), memory_swap: Some(268_435_456), ..host }), ..held },
    |row: Wanted| Change::Update {
        id: format!("id-{}", row.name),
        name: row.name,
        body: Box::new(ContainerUpdateBody {
            memory: Some(268_435_456),
            memory_swap: Some(268_435_456),
            ..ContainerUpdateBody::default()
        }),
    }
)]
fn held_container_is_planned_from_its_labels_and_the_settings_docker_changes_in_place(
    #[case] stated: fn(Wanted) -> Wanted,
    #[case] observed: fn(ContainerInspectResponse) -> ContainerInspectResponse,
    #[case] want: fn(Wanted) -> Change,
) -> Result<(), Failure> {
    let bare = search(r#","command":["sleep","300"]"#, Os::Linux)?;
    let (held, stated) = (observed(holding(&bare)), stated(bare));
    let steps = planned(&tools()?, slice::from_ref(&stated), &[], &ProjectObservation { containers: vec![held.clone()], networks: vec![owned()], ..ProjectObservation::default() })?;
    assert_eq!(steps.waves, vec![vec![want(stated)]], "held as {held:?}");
    Ok(())
}

#[rstest]
#[case::started_and_probed_by_its_helper(r#","keep":{"ready":{"tcp":8080}}"#, &[(IMAGE, DIGEST), (PIN, zirbana_docker::readiness::DIGEST)])]
#[case::left_stopped(r#","keep":{"start":"manual","ready":{"tcp":8080}}"#, &[(IMAGE, DIGEST)])]
#[case::probed_in_itself(r#","keep":{"ready":{"exec":["true"]}}"#, &[(IMAGE, DIGEST)])]
fn first_container_of_a_project_takes_its_pulls_and_network_before_it(#[case] fields: &str, #[case] pulls: &[(&str, &str)]) -> Result<(), Failure> {
    let search = search(fields, Os::Linux)?;
    let pulled = pulls.iter().map(|(name, digest)| Image::from_reference(name, digest)).collect::<Vec<_>>();
    let bridge =
        NetworkCreateRequest { name: "zirbana.tools.local".to_owned(), driver: Some("bridge".to_owned()), labels: Some(labels([("zirbana.project", PROJECT)])), ..NetworkCreateRequest::default() };
    let want = Steps { prepared: vec![Change::CreateNetwork(Box::new(bridge))], waves: vec![vec![Change::Create(Box::new(search.clone()))]], ..Steps::default() };
    let steps = planned(&tools()?, slice::from_ref(&search), &[], &ProjectObservation::default())?;
    let application = Image::from_reference(IMAGE, DIGEST);
    let other_revision = Image::from_reference(IMAGE, "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    let acquired = select_acquisitions(&steps, [&other_revision, &application, &application]);
    assert_eq!((acquired, steps), (pulled, want), "fields: {fields}");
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
        holding(&search),
        held("zirbana.tools.local.old", &[("zirbana.project", PROJECT)]),
        held(&format!("a1b2c3d4e5f6_{SEARCH}"), &[("zirbana.project", PROJECT)]),
        held("zirbana.tools.local.valkey", &[("zirbana.project", PROJECT), ("zirbana.session", PROJECT)]),
        held("zirbana.tools.local.extra", &[("zirbana.project", "tools.local.extra")]),
        held("zirbana.tools.local.bare", &[]),
    ];
    let network = |name: &str, id: &str| Network { name: Some(name.to_owned()), id: Some(id.to_owned()), labels: Some(labels([("zirbana.project", PROJECT)])), ..Network::default() };
    let networks = [owned(), network("zirbana.tools.local.old", "old-network"), network("zirbana.tools.local.foreign-connection", "occupied")];
    let network_members = BTreeMap::from([("occupied".to_owned(), BTreeSet::from(["outside-the-project".to_owned()]))]);
    let want = Steps {
        prepared: vec![
            Change::Remove { name: format!("a1b2c3d4e5f6_{SEARCH}"), id: format!("id-a1b2c3d4e5f6_{SEARCH}") },
            Change::Remove { name: "zirbana.tools.local.old".to_owned(), id: "id-zirbana.tools.local.old".to_owned() },
        ],
        waves: vec![vec![Change::Unchanged { name: SEARCH.to_owned() }]],
        cleared: vec![Change::RemoveNetwork { name: "zirbana.tools.local.old".to_owned(), id: "old-network".to_owned() }],
        ..Steps::default()
    };
    assert_eq!(
        planned(&tools()?, slice::from_ref(&search), &[], &ProjectObservation { containers: observed.clone(), networks: networks.to_vec(), network_members, ..ProjectObservation::default() })?,
        want,
        "observed {observed:?}"
    );
    Ok(())
}

#[rstest]
#[case::nothing_session_held(identity, || Steps {
    prepared: vec![Change::Remove { name: SEARCH.to_owned(), id: format!("id-{SEARCH}") }],
    cleared: vec![Change::RemoveNetwork { name: "zirbana.tools.local".to_owned(), id: "project-bridge".to_owned() }],
    ..Steps::default()
})]
#[case::a_part_its_session_holds(|held| relabelled(held, "zirbana.session", PROJECT), Steps::default)]
fn backend_with_no_row_leaves_nothing_in_docker_but_what_a_session_holds(
    #[case] observed: fn(ContainerInspectResponse) -> ContainerInspectResponse,
    #[case] want: fn() -> Steps,
) -> Result<(), Failure> {
    let held = observed(holding(&search("", Os::Linux)?));
    assert_eq!(planned(&tools()?, &[], &[], &ProjectObservation { containers: vec![held.clone()], networks: vec![owned()], ..ProjectObservation::default() })?, want(), "held {held:?}");
    Ok(())
}

#[test]
fn name_held_outside_its_project_fails_the_plan_naming_each_holder() -> Result<(), Failure> {
    let rows = [search("", Os::Linux)?, wanted_of(&row("cache", "", Os::Linux)?, Os::Linux, &[], &BTreeMap::new())?];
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
        Held { name: "zirbana.tools.local.cache".to_owned(), holder: Holder::Container(Some("bc3456789abc".to_owned())) },
        Held { name: SEARCH.to_owned(), holder: Holder::Container(Some("ab23456789ab".to_owned())) },
        Held { name: "zirbana.tools.local".to_owned(), holder: Holder::Network(Some("project-brid".to_owned())) }
    ];
    let observed = ProjectObservation { networks: networks.to_vec(), listed: listed.to_vec(), ..ProjectObservation::default() };
    assert_matches!(planned(&tools()?, &rows, &[], &observed), Err(DockerError::Held(held)) if held == want, "`search`, `cache`, and the network held, `indexer` listed");
    Ok(())
}

// --- [DEADLINES]

#[rstest]
#[case::created(EXPIRING, None, &[], Some("2026-11-26T10:00:00Z"))]
#[case::held_under_its_label(EXPIRING, Some((SEARCH, "2026-11-25T08:00:00Z")), &[], Some("2026-11-25T08:00:00Z"))]
#[case::renewed_in_its_file(EXPIRING, Some((SEARCH, "2026-11-25T08:00:00Z")), &[(SEARCH, "2026-11-27T08:00:00Z")], Some("2026-11-27T08:00:00Z"))]
#[case::file_is_authoritative_even_when_label_is_later(
    EXPIRING,
    Some((SEARCH, "2026-11-28T08:00:00Z")),
    &[(SEARCH, "2026-11-27T08:00:00Z")],
    Some("2026-11-27T08:00:00Z")
)]
#[case::renewed_to_a_fraction_of_a_second(
    EXPIRING,
    Some((SEARCH, "2026-11-25T08:00:00Z")),
    &[(SEARCH, "2026-11-27T08:00:00.25Z")],
    Some("2026-11-27T08:00:00.25Z")
)]
#[case::file_of_another_container(EXPIRING, Some((SEARCH, "2026-11-25T08:00:00Z")), &[("zirbana.tools.local.other", "2026-11-27T08:00:00Z")], Some("2026-11-25T08:00:00Z"))]
#[case::label_no_instant(EXPIRING, Some((SEARCH, "soon")), &[], Some("2026-11-26T10:00:00Z"))]
#[case::held_under_another_name(EXPIRING, Some(("zirbana.tools.local.other", "2026-11-25T08:00:00Z")), &[], Some("2026-11-26T10:00:00Z"))]
#[case::stable("", Some((SEARCH, "2026-11-25T08:00:00Z")), &[(SEARCH, "2026-11-27T08:00:00Z")], None)]
#[case::ephemeral(r#","lifetime":"ephemeral""#, Some((SEARCH, "2026-11-25T08:00:00Z")), &[(SEARCH, "2026-11-27T08:00:00Z")], None)]
fn expiring_container_takes_the_deadline_in_force_of_the_one_it_replaces_and_no_other_takes_one(
    #[case] fields: &str,
    #[case] labelled: Option<(&str, &str)>,
    #[case] filed: &[(&str, &str)],
    #[case] want: Option<&str>,
) -> Result<(), Failure> {
    let held = labelled.map(|(name, deadline)| ContainerInspectResponse {
        id: Some(format!("id-{name}")),
        name: Some(format!("/{name}")),
        config: Some(ContainerConfig { labels: Some(labels([("zirbana.project", PROJECT), ("zirbana.lifetime", "expiring"), ("zirbana.deadline", deadline)])), ..ContainerConfig::default() }),
        ..ContainerInspectResponse::default()
    });
    let records = filed.iter().map(|(name, deadline)| Ok((format!("id-{name}"), Record { deadline: deadline.parse()?, accepted: 0 }))).collect::<Result<BTreeMap<_, _>, Failure>>()?;
    let wanted = wanted_of(&row("search", fields, Os::Linux)?, Os::Linux, held.as_slice(), &records)?;
    let deadline = wanted.body.labels.as_ref().and_then(|labels| labels.get("zirbana.deadline")).map(String::as_str);
    assert_eq!(deadline, want, "fields {fields}, held {labelled:?}, files {filed:?}, at {NOW}");
    Ok(())
}

#[test]
fn only_the_same_expiry_policy_and_project_carry_a_prior_deadline_across_replacement() -> Result<(), Failure> {
    let earlier = search(EXPIRING, Os::Linux)?;
    let held = relabelled(holding(&earlier), "zirbana.deadline", "2026-11-25T08:00:00Z");
    let wrong_owner = relabelled(held.clone(), "zirbana.project", "another.local");
    let replacement = r#","lifetime":{"expiring":{"time":"2d"}},"command":["sleep","300"]"#;
    let changed_policy = r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#;
    let attempts = [
        (replacement, held.clone(), "2026-11-25T08:00:00Z"),
        (changed_policy, held, "2026-11-26T10:00:00Z"),
        (replacement, wrong_owner, "2026-11-26T10:00:00Z"),
    ];
    let (measured, expected): (Vec<_>, Vec<_>) = attempts.into_iter().map(|(fields, held, expected)| {
        let candidate = wanted_of(&row("search", fields, Os::Linux)?, Os::Linux, &[held], &BTreeMap::new())?;
        Ok::<_, Failure>((candidate.body.labels.and_then(|mut labels| labels.remove("zirbana.deadline")), Some(expected.to_owned())))
    }).collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
    assert_eq!(measured, expected);
    Ok(())
}

// --- [IMAGES]

#[rstest]
#[case::containerd(Store::Containerd, "sha256:1111111111111111111111111111111111111111111111111111111111111111")]
#[case::graph_driver(Store::Graph, "sha256:2222222222222222222222222222222222222222222222222222222222222222")]
fn app_image_is_pulled_through_the_tunnel_at_its_manifest_and_held_under_its_stores_digest(#[case] store: Store, #[case] held: &str) -> Result<(), Failure> {
    let digests = Digests {
        manifest: "sha256:1111111111111111111111111111111111111111111111111111111111111111".parse::<Digest>()?,
        config: "sha256:2222222222222222222222222222222222222222222222222222222222222222".parse::<Digest>()?,
    };
    let daemon = Daemon { platform: platform("amd64")?, store, loopback: true, gateway: Gateway::Native };
    let reference = "127.0.0.1:43901/tools/web@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_owned();
    let want = Image { name: held.to_owned(), digest: held.parse()?, source: ImageSource { reference, signer: None } };
    assert_eq!(Image::from_tunnel(&Name::try_new("tools")?, &Name::try_new("web")?, 43901, &digests, &daemon)?, want, "the image of `web` on {store:?}");
    let untunnelled = Daemon { loopback: false, ..daemon };
    assert_matches!(
        Image::from_tunnel(&Name::try_new("tools")?, &Name::try_new("web")?, 43901, &digests, &untunnelled),
        Err(ImageError::Untunnelled),
        "a Docker that pulls no plain HTTP from loopback"
    );
    Ok(())
}

#[test]
fn engines_registry_is_pulled_at_its_pin_and_publishes_on_loopback_alone_over_its_own_volume_with_bounded_logs() -> Result<(), Failure> {
    let wanted = want_registry(Gateway::Bridge(BRIDGE.into()))?;
    let image: oci_spec::distribution::Reference = wanted.image.name.parse()?;
    assert_eq!((image.registry(), image.repository(), image.digest()), ("ghcr.io", "distribution/distribution", Some(wanted.image.digest.as_ref())));
    let loopback = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
    let volume = Mount { target: Some("/var/lib/registry".to_owned()), source: Some("zirbana.registry.distribution".to_owned()), typ: Some(MountType::VOLUME), ..Mount::default() };
    let host = wanted.body.host_config.clone().unwrap_or_default();
    let labelled = |key: &str| wanted.body.labels.as_ref().and_then(|labels| labels.get(key)).cloned();
    let probed = wanted.gate.as_ref().map(|gate| tried(&gate.probe, Duration::from_secs(1)).last().clone());
    assert_eq!(
        (wanted.name.as_str(), wanted.body.image.as_deref(), wanted.started, host.port_bindings, host.mounts, host.log_config, labelled("zirbana.project"), probed),
        (
            "zirbana.registry.distribution",
            Some(wanted.image.name.as_str()),
            true,
            Some(HashMap::from([("5000/tcp".to_owned(), Some(vec![loopback]))])),
            Some(vec![volume]),
            Some(logs()),
            Some("registry".to_owned()),
            Some("http://127.0.0.1:5000/v2/".to_owned())
        ),
        "`zirbana.registry.distribution` of project `registry`, outside every backend's project"
    );
    Ok(())
}

#[test]
fn a_signed_pull_carries_its_signer_into_the_pull_and_prints_only_its_host() -> Result<(), Failure> {
    fn signer() -> Result<RegistryAuth, Failure> {
        let held = r#"{"auths":{"https://index.docker.io/v1/":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="}}}"#.parse::<AuthConfig>()?;
        let credential = held.auths.into_values().next().ok_or(Failure::Unheld)?;
        Ok(RegistryAuth { host: Registry::try_new("docker.io")?, credential })
    }
    let container = row("search", "", Os::Linux)?;
    let pulled = Image { source: ImageSource { reference: IMAGE.to_owned(), signer: Some(signer()?) }, ..Image::from_reference(IMAGE, DIGEST) };
    let selected = pulled.selector();
    let search = wanted(&tools()?, &container, Gateway::Bridge(BRIDGE.into()), &selected, NOW, &[], &BTreeMap::new())?;
    let steps = planned(&tools()?, slice::from_ref(&search), &[], &ProjectObservation::default())?;
    let acquired = select_acquisitions(&steps, [&pulled]);
    let route = ImageSource { reference: IMAGE.to_owned(), signer: Some(signer()?) };
    let shown = format!("{acquired:?}");
    assert_eq!(acquired, vec![Image { name: IMAGE.to_owned(), digest: DIGEST.parse()?, source: route.clone() }], "acquisitions {shown}");
    assert_eq!(
        (route.to_string(), shown.contains("Aladdin") || shown.contains("open sesame")),
        (format!("{IMAGE} signed by docker.io"), false),
        "a route signed by `docker.io` as `Aladdin` with `open sesame`"
    );
    Ok(())
}

// --- [DOCKER]

#[rstest]
#[case::mac(Os::Macos, "/Users/ada/.zirbana/lima/zirbana/sock/docker.sock")]
#[case::linux(Os::Linux, "/var/run/docker.sock")]
fn docker_of_this_computer_answers_at_the_socket_its_system_holds(#[case] os: Os, #[case] socket: &str) {
    assert_eq!(endpoint(os, EngineHome::User(Path::new("/Users/ada"))), PathBuf::from(socket), "on {os:?}");
}

#[rstest]
#[case::too_new_a_client(400, "client version 1.53 is too new. Maximum supported API version is 1.47", true)]
#[case::another_refusal(400, "invalid filter 'labl'", false)]
#[case::another_status(500, "client version 1.53 is too new. Maximum supported API version is 1.47", false)]
fn docker_older_than_the_api_the_engine_names_is_known_by_its_refusal(#[case] status: u16, #[case] message: &str, #[case] older: bool) {
    assert_eq!(outdated(status, message), older, "{status}: {message}");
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
    assert_eq!(allocated(status, message), port, "{status}: {message}");
}
