use core::assert_matches;
use core::convert::identity;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::slice;

use bollard_stubs::models::{
    ContainerConfig, ContainerCreateBody, ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, ContainerSummary, ContainerUpdateBody, EndpointSettings, HealthConfig, HostConfig,
    HostConfigLogConfig, Mount, MountType, Network, NetworkCreateRequest, NetworkSettings, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum,
};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::{Digest, Platform, PlatformBuilder};
use rstest::rstest;
use serde_json::error::Category;
use serde_json::{Value, json};
use zirbana_docker::{
    Change, Daemon, DockerError, Gateway, Held, Holder, ImageSelector, Project, ProjectObservation, Record, Steps, Store, Wanted, allocated, config_hash, endpoint, outdated, planned, project, tried,
    wanted,
};
use zirbana_document::{Container, Digests, DocumentError, Member, Name, Os, Refusal, Registry};
use zirbana_image::{AuthConfig, AuthConfigError, Authenticated, Image, ImageError, ImageSource, RegistryAuth, resolve_images, select_acquisitions, want_registry};
use zirbana_plan::{EngineHome, Keep, resolved};

use crate::document::decode;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const PIN: &str = "quay.io/curl/curl:8.23.0@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";

pub(crate) const IMAGE: &str = "docker.io/library/busybox:1.37.0";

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
    Shares(#[from] zirbana_shares::SharesError),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Reference(#[from] ParseError),
    #[error(transparent)]
    Oci(#[from] OciSpecError),
    #[error("{0} containers where the document declares one")]
    Containers(usize),
    #[error("`images` gave no image of `{0}`")]
    Imageless(Reference),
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
    let options = [("max-size", "50000000"), ("max-file", "5"), ("tag", "{{.Name}}"), ("labels", "zirbana.project,zirbana.name")];
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(labels(options)) }
}

pub(crate) fn row(name: &str, fields: &str, system: Os) -> Result<Container<Keep>, Failure> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"containers":[{{"id":"container:{name}","image":"busybox:1.37.0"{fields}}}]}}}}"#))?;
    let resources = resolved(&document, system).map_err(Failure::Resolved)?;
    let [container] = <[Container<Keep>; 1]>::try_from(resources.containers).map_err(|containers| Failure::Containers(containers.len()))?;
    Ok(container)
}

fn wanted_of(container: &Container<Keep>, system: Os, observed: &[ContainerInspectResponse], records: &BTreeMap<String, Record>) -> Result<Wanted, Failure> {
    let gateway = match system {
        Os::Linux => Gateway::Bridge(BRIDGE),
        Os::Macos => Gateway::Lima,
    };
    let read = resolve_images([(&container.image, &Authenticated::Anonymous { digest: DIGEST.parse()? })], Ok(AuthConfig::default()))?;
    let selected = read.get(&container.image).ok_or_else(|| Failure::Imageless(container.image.clone()))?.selector();
    Ok(wanted(&tools()?, container, gateway, &selected, NOW, observed, records)?)
}

pub(crate) fn search(fields: &str, system: Os) -> Result<Wanted, Failure> { wanted_of(&row("search", fields, system)?, system, &[], &BTreeMap::new()) }

pub(crate) fn holding(wanted: &Wanted) -> ContainerInspectResponse {
    ContainerInspectResponse {
        id: Some(format!("id-{}", wanted.name)),
        name: Some(format!("/{}", wanted.name)),
        config: Some(ContainerConfig { image: wanted.body.image.clone(), labels: wanted.body.labels.clone(), ..ContainerConfig::default() }),
        host_config: wanted.body.host_config.clone(),
        network_settings: Some(NetworkSettings { networks: wanted.body.networking_config.as_ref().and_then(|config| config.endpoints_config.clone()), ..NetworkSettings::default() }),
        ..ContainerInspectResponse::default()
    }
}

pub(crate) fn owned() -> Network { Network { name: Some("zirbana.tools.local".to_owned()), labels: Some(labels([("zirbana.project", PROJECT)])), ..Network::default() } }

fn relabelled(held: ContainerInspectResponse, key: &str, value: &str) -> ContainerInspectResponse {
    let config = held.config.unwrap_or_default();
    let labels = config.labels.into_iter().flatten().chain([(key.to_owned(), value.to_owned())]).collect();
    ContainerInspectResponse { config: Some(ContainerConfig { labels: Some(labels), ..config }), ..held }
}

fn created(held: ContainerInspectResponse) -> ContainerInspectResponse {
    ContainerInspectResponse { state: Some(ContainerState { status: Some(ContainerStateStatusEnum::CREATED), ..ContainerState::default() }), ..held }
}

fn limited(row: Wanted, limits: fn(HostConfig) -> HostConfig) -> Wanted { Wanted { body: ContainerCreateBody { host_config: row.body.host_config.clone().map(limits), ..row.body.clone() }, ..row } }

fn restarting(name: RestartPolicyNameEnum, retries: i64) -> RestartPolicy { RestartPolicy { name: Some(name), maximum_retry_count: Some(retries) } }

// --- [BODIES]

#[rstest]
#[case::linux(Os::Linux, Some(vec!["host.docker.internal:172.17.0.1".to_owned()]), "a3e41658c7f3a4699b03844306fe3ad35d11518574603f210e4ed480705ffe88")]
#[case::mac(Os::Macos, None, "7162e0c0f77b8d858c76263bc1c67c64d994554e144fab8231392e4752dd76cd")]
fn bare_container_reaches_docker_named_labelled_and_kept_by_the_defaults_of_this_product(#[case] system: Os, #[case] extra_hosts: Option<Vec<String>>, #[case] hash: &str) -> Result<(), Failure> {
    let alias = EndpointSettings { aliases: Some(vec!["search".to_owned()]), ..EndpointSettings::default() };
    let want = Wanted {
        name: SEARCH.to_owned(),
        body: ContainerCreateBody {
            image: Some(IMAGE.to_owned()),
            healthcheck: Some(HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() }),
            stop_timeout: Some(10),
            labels: Some(labels([("zirbana.project", PROJECT), ("zirbana.name", "container:search"), ("zirbana.config-hash", hash), ("zirbana.image", DIGEST), ("zirbana.lifetime", "stable")])),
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
    assert_eq!(search("", system)?, want, "a bare container of `busybox:1.37.0` on {system:?}");
    Ok(())
}

#[rstest]
#[case::boot_and_always_by_default("", Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0)), None, true, 10, None)]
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
#[case::memory_swap(json!({ "MemorySwap": 134_217_728 }), true)]
#[case::nano_cpus(json!({ "NanoCpus": 1_500_000_000 }), true)]
#[case::pids_limit(json!({ "PidsLimit": 512 }), true)]
#[case::restart_policy(json!({ "RestartPolicy": { "Name": "always", "MaximumRetryCount": 0 } }), true)]
#[case::cgroup_parent(json!({ "CgroupParent": "zirbana.slice" }), false)]
#[case::blkio_weight_device(json!({ "BlkioWeightDevice": [{ "Path": "/dev/vda", "Weight": 500 }] }), false)]
#[case::blkio_device_read_bps(json!({ "BlkioDeviceReadBps": [{ "Path": "/dev/vda", "Rate": 4096 }] }), false)]
#[case::blkio_device_write_bps(json!({ "BlkioDeviceWriteBps": [{ "Path": "/dev/vda", "Rate": 4096 }] }), false)]
#[case::blkio_device_read_iops(json!({ "BlkioDeviceReadIOps": [{ "Path": "/dev/vda", "Rate": 100 }] }), false)]
#[case::blkio_device_write_iops(json!({ "BlkioDeviceWriteIOps": [{ "Path": "/dev/vda", "Rate": 100 }] }), false)]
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
fn setting_docker_changes_in_place_leaves_the_config_hash_and_one_it_fixes_at_create_enters_it(#[case] stated: Value, #[case] in_place: bool) -> Result<(), Failure> {
    let bare = ContainerCreateBody { image: Some(IMAGE.to_owned()), host_config: Some(HostConfig::default()), ..ContainerCreateBody::default() };
    let set = ContainerCreateBody { host_config: Some(serde_path_to_error::deserialize(stated.clone())?), ..bare.clone() };
    assert_eq!(config_hash(&set)? == config_hash(&bare)?, in_place, "host config {stated}");
    Ok(())
}

// --- [PLANS]

#[rstest]
#[case::as_held(identity, identity, |row: Wanted| Change::Unchanged { name: row.name })]
#[case::config_hash_differs(identity, |held| relabelled(held, "zirbana.config-hash", &"0".repeat(64)), Change::Recreate)]
#[case::image_digest_differs(identity, |held| relabelled(held, "zirbana.image", "sha256:0e9d8c7b6a5f4e3d2c1b0a9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b"), Change::Recreate)]
#[case::uploads_held_where_none_are_wanted(identity, |held| relabelled(held, "zirbana.uploads", &"0".repeat(64)), Change::Recreate)]
#[case::deadline_alone_differs(identity, |held| relabelled(held, "zirbana.deadline", "2026-11-30T00:00:00Z"), |row: Wanted| Change::Unchanged { name: row.name })]
#[case::made_and_never_started(identity, created, Change::Recreate)]
#[case::made_and_never_started_where_a_supervisor_starts_it(|row: Wanted| Wanted { started: false, ..row }, created, |row: Wanted| Change::Unchanged { name: row.name })]
#[case::inspected_past_its_labels(identity, |held| {
    let held = relabelled(held, "com.example.owner", "ops");
    ContainerInspectResponse { config: held.config.map(|config| ContainerConfig { image: Some("docker.io/library/busybox:1.36.1".to_owned()), cmd: Some(vec!["other".to_owned()]), ..config }), ..held }
}, |row: Wanted| Change::Unchanged { name: row.name })]
#[case::restart_policy_differs(
    identity,
    |held: ContainerInspectResponse| {
        let always = Some(restarting(RestartPolicyNameEnum::ALWAYS, 0));
        ContainerInspectResponse { host_config: held.host_config.map(|host| HostConfig { restart_policy: always, ..host }), ..held }
    },
    |row: Wanted| Change::Update { name: row.name, body: ContainerUpdateBody { restart_policy: Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0)), ..ContainerUpdateBody::default() } }
)]
#[case::resource_held_that_the_row_leaves_unset(
    identity,
    |held: ContainerInspectResponse| ContainerInspectResponse { host_config: held.host_config.map(|host| HostConfig { memory: Some(67_108_864), ..host }), ..held },
    Change::Recreate
)]
#[case::resource_stated_and_held_unset(
    |row| limited(row, |host| HostConfig { nano_cpus: Some(1_000_000_000), ..host }),
    identity,
    |row: Wanted| Change::Update {
        name: row.name,
        body: ContainerUpdateBody { nano_cpus: Some(1_000_000_000), restart_policy: Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0)), ..ContainerUpdateBody::default() },
    }
)]
#[case::memory_rising_with_its_swap(
    |row| limited(row, |host| HostConfig { memory: Some(268_435_456), memory_swap: Some(268_435_456), ..host }),
    |held: ContainerInspectResponse| ContainerInspectResponse { host_config: held.host_config.map(|host| HostConfig { memory: Some(134_217_728), memory_swap: Some(268_435_456), ..host }), ..held },
    |row: Wanted| Change::Update {
        name: row.name,
        body: ContainerUpdateBody {
            memory: Some(268_435_456),
            memory_swap: Some(268_435_456),
            restart_policy: Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED, 0)),
            ..ContainerUpdateBody::default()
        },
    }
)]
fn held_container_is_planned_from_its_labels_and_the_settings_docker_changes_in_place(
    #[case] stated: fn(Wanted) -> Wanted,
    #[case] observed: fn(ContainerInspectResponse) -> ContainerInspectResponse,
    #[case] want: fn(Wanted) -> Change,
) -> Result<(), Failure> {
    let bare = search("", Os::Linux)?;
    let (held, stated) = (observed(holding(&bare)), stated(bare));
    let steps = planned(&tools()?, slice::from_ref(&stated), &[], &ProjectObservation { containers: vec![held.clone()], networks: vec![owned()], ..ProjectObservation::default() })?;
    assert_eq!(steps.waves, vec![vec![want(stated)]], "held as {held:?}");
    Ok(())
}

#[rstest]
#[case::started_and_probed_by_its_helper(r#","keep":{"ready":{"tcp":8080}}"#, &[(IMAGE, DIGEST), (PIN, "sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93")])]
#[case::left_stopped(r#","keep":{"start":"manual","ready":{"tcp":8080}}"#, &[(IMAGE, DIGEST)])]
#[case::probed_in_itself(r#","keep":{"ready":{"exec":["true"]}}"#, &[(IMAGE, DIGEST)])]
fn first_container_of_a_project_takes_its_pulls_and_network_before_it(#[case] fields: &str, #[case] pulls: &[(&str, &str)]) -> Result<(), Failure> {
    let search = search(fields, Os::Linux)?;
    let pulled = pulls.iter().map(|(name, digest)| Image::from_reference(name, digest)).collect::<Vec<_>>();
    let bridge =
        NetworkCreateRequest { name: "zirbana.tools.local".to_owned(), driver: Some("bridge".to_owned()), labels: Some(labels([("zirbana.project", PROJECT)])), ..NetworkCreateRequest::default() };
    let want = Steps { prepared: vec![Change::CreateNetwork(bridge)], waves: vec![vec![Change::Create(search.clone())]], cleared: Vec::new() };
    let steps = planned(&tools()?, slice::from_ref(&search), &[], &ProjectObservation::default())?;
    let acquired = select_acquisitions(&steps, [&Image::from_reference(IMAGE, DIGEST)]);
    assert_eq!((acquired, steps), (pulled, want), "fields: {fields}");
    Ok(())
}

#[test]
fn objects_of_its_project_no_row_wants_are_removed_and_every_other_is_left() -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let held = |name: &str, pairs: &[(&str, &str)]| ContainerInspectResponse {
        name: Some(format!("/{name}")),
        config: Some(ContainerConfig { labels: Some(pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()), ..ContainerConfig::default() }),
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
    let network = |name: &str, project: &str| Network { name: Some(name.to_owned()), labels: Some(labels([("zirbana.project", project)])), ..Network::default() };
    let networks = [owned(), network("zirbana.tools.local.old", PROJECT), network("zirbana.shop.local", "shop.local")];
    let want = Steps {
        prepared: vec![Change::Remove { name: format!("a1b2c3d4e5f6_{SEARCH}") }, Change::Remove { name: "zirbana.tools.local.old".to_owned() }],
        waves: vec![vec![Change::Unchanged { name: SEARCH.to_owned() }]],
        cleared: vec![Change::RemoveNetwork { name: "zirbana.tools.local.old".to_owned() }],
    };
    assert_eq!(
        planned(&tools()?, slice::from_ref(&search), &[], &ProjectObservation { containers: observed.clone(), networks: networks.to_vec(), ..ProjectObservation::default() })?,
        want,
        "observed {observed:?}"
    );
    Ok(())
}

#[rstest]
#[case::nothing_session_held(identity, || Steps {
    prepared: vec![Change::Remove { name: SEARCH.to_owned() }],
    waves: Vec::new(),
    cleared: vec![Change::RemoveNetwork { name: "zirbana.tools.local".to_owned() }],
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
        Held { name: "zirbana.tools.local".to_owned(), holder: Holder::Network(None) }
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

// --- [IMAGES]

#[rstest]
#[case::containerd(Store::Containerd, "sha256:1111111111111111111111111111111111111111111111111111111111111111")]
#[case::graph_driver(Store::Graph, "sha256:2222222222222222222222222222222222222222222222222222222222222222")]
fn app_image_is_pulled_through_the_tunnel_at_its_manifest_and_held_under_its_stores_digest(#[case] store: Store, #[case] held: &str) -> Result<(), Failure> {
    let digests = Digests {
        manifest: "sha256:1111111111111111111111111111111111111111111111111111111111111111".parse::<Digest>()?,
        config: "sha256:2222222222222222222222222222222222222222222222222222222222222222".parse::<Digest>()?,
    };
    let daemon = Daemon { platform: platform("amd64")?, store, loopback: true, gateway: Gateway::Lima };
    let reference = "127.0.0.1:43901/tools/web@sha256:1111111111111111111111111111111111111111111111111111111111111111".to_owned();
    let want = Image { name: held.to_owned(), digest: held.parse()?, routes: nev![ImageSource::Registry { reference, signer: None }] };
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
fn member_built_here_is_pulled_from_each_registry_at_its_manifest_then_built_and_held_under_its_stores_digest() -> Result<(), Failure> {
    let on = |arch: &str, store| Ok::<_, Failure>(Image::resolve(Member::Postgres, &Daemon { platform: platform(arch)?, store, loopback: true, gateway: Gateway::Lima }));
    let (containerd, graph) = (on("arm64", Store::Containerd)??, on("arm64", Store::Graph)??);
    let routes = containerd.routes.iter().map(ImageSource::to_string).collect::<Vec<_>>();
    let [ghcr, docker] = ["ghcr.io/bsamiee/zirbana-postgres:19", "docker.io/bsamiee/zirbana-postgres:19"].map(|repository| format!("{repository}@{}", containerd.name));
    assert_eq!(routes, [ghcr, docker, "a build of ghcr.io/bsamiee/zirbana-postgres:19 for linux/arm64".to_owned()], "routes on containerd");
    assert_eq!((graph.routes == containerd.routes, graph.name.parse::<Digest>()? == graph.digest, graph.name != containerd.name), (true, true, true), "graph {graph:?}, containerd {containerd:?}");
    let riscv = platform("riscv64")?;
    assert_matches!(on("riscv64", Store::Containerd)?, Err(ImageError::Unbuilt { platform }) if *platform == riscv, "a platform the pin builds no image of");
    Ok(())
}

#[test]
fn engines_registry_is_pulled_at_its_pin_and_publishes_on_loopback_alone_over_its_own_volume_with_bounded_logs() -> Result<(), Failure> {
    const DISTRIBUTION: &str = "ghcr.io/distribution/distribution:3.1.2@sha256:d106962e6fe3fa69c178cec77eeeee5edb626b8df6535b7bd6b95e658a0a5ca9";
    let wanted = want_registry(Gateway::Bridge(BRIDGE))?;
    let image = ImageSelector { name: DISTRIBUTION.to_owned(), digest: "sha256:d106962e6fe3fa69c178cec77eeeee5edb626b8df6535b7bd6b95e658a0a5ca9".parse()? };
    let loopback = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
    let volume = Mount { target: Some("/var/lib/registry".to_owned()), source: Some("zirbana.registry.distribution".to_owned()), typ: Some(MountType::VOLUME), ..Mount::default() };
    let host = wanted.body.host_config.clone().unwrap_or_default();
    let labelled = |key: &str| wanted.body.labels.as_ref().and_then(|labels| labels.get(key)).cloned();
    let probed = wanted.gate.as_ref().map(|gate| tried(&gate.probe, Duration::from_secs(1)).last().clone());
    assert_eq!(
        (wanted.name.as_str(), &wanted.image, wanted.started, host.port_bindings, host.mounts, host.log_config, labelled("zirbana.project"), probed),
        (
            "zirbana.registry.distribution",
            &image,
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

fn pulled_at_three_registries(decoded: Result<AuthConfig, AuthConfigError>) -> Result<Result<(), ImageError>, Failure> {
    let [public, hub, ghcr] = ["busybox:1.37.0", "docker.io/bsamiee/zirbana-trial-private:1", "ghcr.io/bsamiee/zirbana-trial-private:1"].map(str::parse::<Reference>);
    let (public, hub, ghcr) = (public?, hub?, ghcr?);
    let (anonymous, at_hub, at_ghcr) = (
        Authenticated::Anonymous { digest: DIGEST.parse()? },
        Authenticated::Unauthorized { host: Registry::try_new("docker.io")? },
        Authenticated::Unauthorized { host: Registry::try_new("ghcr.io")? },
    );
    Ok(resolve_images([(&ghcr, &at_ghcr), (&public, &anonymous), (&hub, &at_hub)], decoded).map(drop))
}

#[test]
fn a_pull_a_registry_signs_with_no_credential_held_is_refused_naming_each_image_and_its_registry() -> Result<(), Failure> {
    let refused = pulled_at_three_registries(Ok(AuthConfig::default()))?;
    assert_matches!(
        &refused,
        Err(ImageError::Refused(refusals)) if refusals.iter().map(Refusal::to_string).eq([
            "image `docker.io/bsamiee/zirbana-trial-private:1` names registry `docker.io`, which secret `DOCKER_AUTH_CONFIG` does not hold",
            "image `ghcr.io/bsamiee/zirbana-trial-private:1` names registry `ghcr.io`, which secret `DOCKER_AUTH_CONFIG` does not hold",
        ]),
        "one anonymous pull and one at each registry, each signed pull refused in the order of its reference"
    );
    Ok(())
}

#[test]
fn a_pull_a_registry_signs_beside_a_held_value_that_does_not_decode_is_refused_naming_each_image_and_the_decode() -> Result<(), Failure> {
    let undecoded = r#"{"auths":{"ghcr.io":"Aladdin:open sesame"}}"#.parse::<AuthConfig>();
    let refused = pulled_at_three_registries(undecoded)?;
    assert_matches!(
        &refused,
        Err(unsigned @ ImageError::Unsigned { pulls: _, source: AuthConfigError::Unread { path, category: Category::Data } })
            if path.to_string() == "auths.ghcr.io"
                && unsigned.to_string()
                    == "image `docker.io/bsamiee/zirbana-trial-private:1` is signed by registry `docker.io`, image `ghcr.io/bsamiee/zirbana-trial-private:1` is signed by \
                        registry `ghcr.io`, where the credentials held to sign each do not decode",
        "one anonymous pull and one at each registry, refused together beside the value's own decode at `auths.ghcr.io`"
    );
    Ok(())
}

#[test]
fn a_held_value_that_does_not_decode_leaves_a_plan_that_signs_nothing_to_run() -> Result<(), Failure> {
    let undecoded = r#"{"auths":{"ghcr.io":"Aladdin:open sesame"}}"#.parse::<AuthConfig>();
    let public = "busybox:1.37.0".parse::<Reference>()?;
    let read = resolve_images([(&public, &Authenticated::Anonymous { digest: DIGEST.parse()? })], undecoded)?;
    let want = Image { name: IMAGE.to_owned(), digest: DIGEST.parse()?, routes: nev![ImageSource::Registry { reference: IMAGE.to_owned(), signer: None }] };
    assert_eq!(read.get(&public), Some(&want), "`busybox:1.37.0` read anonymously beside a value refused at `auths.ghcr.io`");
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
    let pulled = Authenticated::Signed { digest: DIGEST.parse()?, signer: signer()? };
    let read = resolve_images([(&container.image, &pulled)], Ok(AuthConfig::default()))?;
    let selected = read.get(&container.image).ok_or_else(|| Failure::Imageless(container.image.clone()))?.selector();
    let search = wanted(&tools()?, &container, Gateway::Bridge(BRIDGE), &selected, NOW, &[], &BTreeMap::new())?;
    let steps = planned(&tools()?, slice::from_ref(&search), &[], &ProjectObservation::default())?;
    let acquired = select_acquisitions(&steps, read.values());
    let route = ImageSource::Registry { reference: IMAGE.to_owned(), signer: Some(signer()?) };
    #[cfg_attr(dylint_lib = "rasm_lints", expect(stringified_error, reason = "What its `Debug` prints is the behavior under test, which shows no credential"))]
    let shown = format!("{acquired:?}");
    assert_eq!(acquired, vec![Image { name: IMAGE.to_owned(), digest: DIGEST.parse()?, routes: nev![route.clone()] }], "acquisitions {shown}");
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
    NonZero::new(54_321)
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
