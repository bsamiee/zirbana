//! The pure half of the Docker driver: the create body the engine sends Docker for a resolved container, the labels of each Docker object, the config hash and what it covers,
//! and the plan of each container from what is wanted and what a driver observed, with no Docker and no clock.
//!
//! Interface these tests are written against, in `zirbana_drivers::docker`, over `bollard::models`:
//! - `wanted(backend: &Name, container: &Container, system: System, digest: &str) -> Result<Wanted, _>`: the name and create body of one resolved container of `local`, pulled at `digest`
//! - `Wanted { name: String, body: ContainerCreateBody }`
//! - `config_hash(body: &ContainerCreateBody) -> Result<String, _>`: decisions [214] and [215] of `DESIGN.md` section 16
//! - `network(backend: &Name) -> NetworkCreateRequest`: the bridge network of `local`
//! - `planned(backend: &Name, wanted: &[Wanted], observed: &[ContainerInspectResponse]) -> Vec<Change>`: one change per container, in no stated order
//! - `Change::{Create(Wanted), Recreate(Wanted), Update { name: String, body: ContainerUpdateBody }, Unchanged { name: String }, Remove { name: String }}`, each `name` a Docker name with no `/`

use core::convert::identity;
use core::error::Error;
use core::slice;
use std::collections::{BTreeMap, HashMap};

use bollard::models::{
    ContainerConfig, ContainerCreateBody, ContainerInspectResponse, ContainerUpdateBody, EndpointSettings, HealthConfig, HostConfig, HostConfigLogConfig, NetworkingConfig, ResourcesUlimits,
    RestartPolicy, RestartPolicyNameEnum,
};
use nonempty_collections::NEVec;
use proptest::collection::{btree_map, hash_map, vec};
use proptest::option;
use proptest::prelude::{Just, Strategy as _, prop_assert, prop_assert_eq, prop_assert_ne, prop_oneof, proptest};
use proptest::sample::select;
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use zirbana_document::{Container, Document, DocumentError, decoded};
use zirbana_drivers::docker::{Change, Wanted, config_hash, network, planned, wanted};
use zirbana_resolver::{System, resolved};
use zirbana_types::{Name, Refusal};

const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// A digest a pull of `<image>` gave, written by hand.
const DIGEST: &str = "sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

/// A second digest of the same reference, after its tag moved.
const MOVED: &str = "sha256:0e9d8c7b6a5f4e3d2c1b0a9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b";

/// Labels of DESIGN [212] that a declared container of `local` either carries or leaves out, read whole; `lifetime`, `deadline`, and `renew` belong to lifetimes and sit outside this slice.
const LABELS: [&str; 6] = ["zirbana.project", "zirbana.name", "zirbana.config-hash", "zirbana.image", "zirbana.session", "zirbana.engine"];

/// Why a document gave no single resolved container.
#[derive(Debug, thiserror::Error)]
enum Unresolved {
    #[error("refused at resolve: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    Refused(NEVec<Refusal>),
    #[error("{0} containers where the document declares one")]
    Count(usize),
}

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, DocumentError> { decoded(document.replace("<version>", ENGINE).as_bytes()) }

/// The one container the resolver gives a document on a system.
fn container(document: &Document, system: System) -> Result<Container, Unresolved> {
    let resources = resolved(document, system).map_err(Unresolved::Refused)?;
    <[Container; 1]>::try_from(resources.containers).map(|[container]| container).map_err(|containers| Unresolved::Count(containers.len()))
}

/// What the driver wants for the one container of a document of backend `tools`, on a system, pulled at a digest.
fn wanted_of(document: &Document, system: System, digest: &str) -> Result<Wanted, Box<dyn Error>> { Ok(wanted(&Name::try_new("tools")?, &container(document, system)?, system, digest)?) }

/// What the driver wants for the container `search` of image `<image>`, with these fields after its image, on a system, pulled at `DIGEST`.
fn search(fields: &str, system: System) -> Result<Wanted, Box<dyn Error>> {
    let document = decoded(format!(r#"{{"schema":"{ENGINE}","backend":"tools","local":{{"containers":[{{"id":"container:search","image":"<image>"{fields}}}]}}}}"#).as_bytes())?;
    wanted_of(&document, system, DIGEST)
}

/// What the driver wants for a container of image `<image>` under this name, with no other field, on Linux, pulled at `DIGEST`.
fn named(name: &str) -> Result<Wanted, Box<dyn Error>> {
    let document = decoded(format!(r#"{{"schema":"{ENGINE}","backend":"tools","local":{{"containers":[{{"id":"container:{name}","image":"<image>"}}]}}}}"#).as_bytes())?;
    wanted_of(&document, System::Linux, DIGEST)
}

/// Each label of `LABELS` a body carries, `None` where it carries none.
fn labelled(body: &ContainerCreateBody) -> BTreeMap<&'static str, Option<String>> { LABELS.map(|key| (key, body.labels.as_ref().and_then(|labels| labels.get(key).cloned()))).into_iter().collect() }

/// The restart policy of a body as Docker reads it: its name, and its retry count with absence read as 0, which Docker reads as unlimited (`research/this-computer.md` section 04 [04]).
fn restarting(body: &ContainerCreateBody) -> (Option<RestartPolicyNameEnum>, i64) {
    let policy = body.host_config.as_ref().and_then(|host| host.restart_policy.clone()).unwrap_or_default();
    (policy.name, policy.maximum_retry_count.unwrap_or_default())
}

/// The restart policy a body states, as it reaches Docker.
fn policy(body: &ContainerCreateBody) -> Option<RestartPolicy> { body.host_config.as_ref().and_then(|host| host.restart_policy.clone()) }

/// The container Docker holds once it creates the wanted body and the engine renames it: its name with Docker's leading `/`, its labels, image, and host config as sent.
fn holding(wanted: &Wanted) -> ContainerInspectResponse {
    ContainerInspectResponse {
        id: Some(format!("id-{}", wanted.name)),
        name: Some(format!("/{}", wanted.name)),
        config: Some(ContainerConfig { image: wanted.body.image.clone(), labels: wanted.body.labels.clone(), ..ContainerConfig::default() }),
        host_config: wanted.body.host_config.clone(),
        ..ContainerInspectResponse::default()
    }
}

/// A held container with one label set to a value.
fn relabelled(held: ContainerInspectResponse, key: &str, value: &str) -> ContainerInspectResponse {
    let config = held.config.unwrap_or_default();
    let labels = config.labels.unwrap_or_default().into_iter().chain([(key.to_owned(), value.to_owned())]).collect();
    ContainerInspectResponse { config: Some(ContainerConfig { labels: Some(labels), ..config }), ..held }
}

/// A held container with its restart policy replaced.
fn restarted(held: ContainerInspectResponse, policy: Option<RestartPolicy>) -> ContainerInspectResponse {
    let host = held.host_config.unwrap_or_default();
    ContainerInspectResponse { host_config: Some(HostConfig { restart_policy: policy, ..host }), ..held }
}

/// A labelled container no wanted row names: `old` under a project, with Docker's name for it.
fn stranger(project: Option<&str>, name: &str) -> ContainerInspectResponse {
    let labels = project.map(|project| HashMap::from([("zirbana.project".to_owned(), project.to_owned()), ("zirbana.name".to_owned(), "container:old".to_owned())]));
    ContainerInspectResponse {
        id: Some("id-old".to_owned()),
        name: Some(format!("/{name}")),
        config: Some(ContainerConfig { image: Some("<image>".to_owned()), labels, ..ContainerConfig::default() }),
        ..ContainerInspectResponse::default()
    }
}

/// The name a change acts on.
fn acted_on(change: &Change) -> &str {
    match change {
        Change::Create(wanted) | Change::Recreate(wanted) => &wanted.name,
        Change::Update { name, body: _ } | Change::Unchanged { name } | Change::Remove { name } => name,
    }
}

/// Changes in one order, by the name each acts on, since no line orders a plan.
fn settled(mut changes: Vec<Change>) -> Vec<Change> {
    changes.sort_by(|one, other| acted_on(one).cmp(acted_on(other)));
    changes
}

/// The plan of backend `tools` for these wanted and observed containers, settled.
fn plan(wanted: &[Wanted], observed: &[ContainerInspectResponse]) -> Result<Vec<Change>, Box<dyn Error>> { Ok(settled(planned(&Name::try_new("tools")?, wanted, observed))) }

/// A body of the fields a hash covers, beside a label, a restart policy, and a memory limit it leaves out: the body of the second golden hash.
fn small() -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some("redis:8".to_owned()),
        env: Some(vec!["LOG=warn".to_owned()]),
        labels: Some(HashMap::from([("zirbana.project".to_owned(), "tools.local".to_owned()), ("zirbana.name".to_owned(), "container:cache".to_owned())])),
        stop_timeout: Some(10),
        host_config: Some(HostConfig {
            restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), maximum_retry_count: None }),
            log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: None }),
            memory: Some(1_073_741_824),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    }
}

/// `small` with its host config changed.
fn hosted(change: fn(HostConfig) -> HostConfig) -> ContainerCreateBody {
    let body = small();
    ContainerCreateBody { host_config: body.host_config.map(change), ..body }
}

/// A networking config that joins one network under one alias.
fn aliased(network: &str, alias: &str) -> NetworkingConfig {
    let endpoint = EndpointSettings { aliases: Some(vec![alias.to_owned()]), ..EndpointSettings::default() };
    NetworkingConfig { endpoints_config: Some(HashMap::from([(network.to_owned(), endpoint)])) }
}

// --- [GOLDEN_HASH]

#[test]
fn empty_create_body_hashes_to_the_digest_of_an_empty_object() -> Result<(), Box<dyn Error>> {
    // printf '%s' '{}' | shasum -a 256
    assert_eq!(config_hash(&ContainerCreateBody::default())?, "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a", "DESIGN [214] and [215]: the RFC 8785 bytes of no field");
    Ok(())
}

#[test]
fn small_create_body_hashes_its_canonical_bytes_with_labels_restart_policy_and_memory_cleared() -> Result<(), Box<dyn Error>> {
    // printf '%s' '{"Env":["LOG=warn"],"HostConfig":{"LogConfig":{"Type":"local"}},"Image":"redis:8","StopTimeout":10}' | shasum -a 256
    assert_eq!(config_hash(&small())?, "823630984c60f1669a0d7674bb8047ebc91401ebd60dec1537efdd30322b129d", "DESIGN [214] and [215]: keys in UTF-16 order, `HostConfig` before `Image`");
    Ok(())
}

#[test]
fn nested_create_body_hashes_sorted_keys_whole_nanoseconds_and_unescaped_text() -> Result<(), Box<dyn Error>> {
    let body = ContainerCreateBody {
        image: Some("search:2".to_owned()),
        env: Some(vec!["MOTD=é <b>".to_owned()]),
        healthcheck: Some(HealthConfig { test: Some(vec!["CMD".to_owned(), "true".to_owned()]), start_period: Some(60_000_000_000), ..HealthConfig::default() }),
        labels: Some(HashMap::from([("zirbana.config-hash".to_owned(), "0".repeat(64))])),
        host_config: Some(HostConfig {
            restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ON_FAILURE), maximum_retry_count: Some(3) }),
            nano_cpus: Some(2_000_000_000),
            pids_limit: Some(100),
            log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: None }),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    // printf '%s' '{"Env":["MOTD=é <b>"],"Healthcheck":{"StartPeriod":60000000000,"Test":["CMD","true"]},"HostConfig":{"LogConfig":{"Type":"local"}},"Image":"search:2"}' | shasum -a 256
    assert_eq!(config_hash(&body)?, "1e0806621359ec50981ea4d667e9c0d1a0a4a63e9c8989cc6f8464122526a3b7", "DESIGN [214] and [215]: nested keys sorted, integers whole, `é` and `<` as UTF-8");
    Ok(())
}

// --- [HASH_COVERS]

#[rstest]
#[case::labels_replaced(ContainerCreateBody { labels: Some(HashMap::from([("zirbana.project".to_owned(), "shop.local".to_owned())])), ..small() })]
#[case::labels_left_out(ContainerCreateBody { labels: None, ..small() })]
#[case::restart_policy_replaced(hosted(|host| HostConfig { restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ON_FAILURE), maximum_retry_count: Some(5) }), ..host }))]
#[case::restart_policy_left_out(hosted(|host| HostConfig { restart_policy: None, ..host }))]
#[case::memory_replaced(hosted(|host| HostConfig { memory: Some(536_870_912), ..host }))]
#[case::memory_left_out(hosted(|host| HostConfig { memory: None, ..host }))]
#[case::processors(hosted(|host| HostConfig { nano_cpus: Some(1_500_000_000), ..host }))]
#[case::processor_shares(hosted(|host| HostConfig { cpu_shares: Some(512), ..host }))]
#[case::processor_quota(hosted(|host| HostConfig { cpu_quota: Some(50_000), cpu_period: Some(100_000), ..host }))]
#[case::processor_set(hosted(|host| HostConfig { cpuset_cpus: Some("0-1".to_owned()), ..host }))]
#[case::memory_reservation(hosted(|host| HostConfig { memory_reservation: Some(268_435_456), memory_swap: Some(2_147_483_648), ..host }))]
#[case::process_count(hosted(|host| HostConfig { pids_limit: Some(100), ..host }))]
#[case::open_files(hosted(|host| HostConfig { ulimits: Some(vec![ResourcesUlimits { name: Some("nofile".to_owned()), soft: Some(4096), hard: Some(4096) }]), ..host }))]
#[case::block_weight(hosted(|host| HostConfig { blkio_weight: Some(300), ..host }))]
#[case::out_of_memory_killer(hosted(|host| HostConfig { oom_kill_disable: Some(true), ..host }))]
#[case::init(hosted(|host| HostConfig { init: Some(true), ..host }))]
fn hash_leaves_out_labels_restart_policy_and_every_resource_field_docker_updates_in_place(#[case] changed: ContainerCreateBody) -> Result<(), Box<dyn Error>> {
    // DESIGN [214]: `labels`, `host_config.restart_policy`, and the resource fields of `ContainerUpdateBody` are cleared.
    assert_eq!(config_hash(&changed)?, config_hash(&small())?, "changed body: {changed:?}");
    Ok(())
}

#[rstest]
#[case::image(ContainerCreateBody { image: Some("redis:9".to_owned()), ..small() })]
#[case::variable_value(ContainerCreateBody { env: Some(vec!["LOG=debug".to_owned()]), ..small() })]
#[case::variable_added(ContainerCreateBody { env: Some(vec!["CACHE=off".to_owned(), "LOG=warn".to_owned()]), ..small() })]
#[case::variables_left_out(ContainerCreateBody { env: None, ..small() })]
#[case::command(ContainerCreateBody { cmd: Some(vec!["redis-server".to_owned()]), ..small() })]
#[case::entry_point(ContainerCreateBody { entrypoint: Some(vec!["redis-server".to_owned()]), ..small() })]
#[case::stop_time(ContainerCreateBody { stop_timeout: Some(11), ..small() })]
#[case::stop_signal(ContainerCreateBody { stop_signal: Some("SIGINT".to_owned()), ..small() })]
#[case::health_check(ContainerCreateBody { healthcheck: Some(HealthConfig { test: Some(vec!["CMD".to_owned(), "true".to_owned()]), ..HealthConfig::default() }), ..small() })]
#[case::networking(ContainerCreateBody { networking_config: Some(aliased("zirbana.tools.local", "cache")), ..small() })]
#[case::log_driver(hosted(|host| HostConfig { log_config: Some(HostConfigLogConfig { typ: Some("json-file".to_owned()), config: None }), ..host }))]
#[case::extra_host(hosted(|host| HostConfig { extra_hosts: Some(vec!["host.docker.internal:host-gateway".to_owned()]), ..host }))]
#[case::removal_at_stop(hosted(|host| HostConfig { auto_remove: Some(true), ..host }))]
#[case::network_mode(hosted(|host| HostConfig { network_mode: Some("zirbana.tools.local".to_owned()), ..host }))]
fn hash_covers_every_other_field_docker_fixes_at_create(#[case] changed: ContainerCreateBody) -> Result<(), Box<dyn Error>> {
    // DESIGN [214]: the hash covers exactly what Docker receives, but for the cleared fields.
    assert_ne!(config_hash(&changed)?, config_hash(&small())?, "changed body: {changed:?}");
    Ok(())
}

#[test]
fn hash_reads_the_order_of_a_list() -> Result<(), Box<dyn Error>> {
    let first = ContainerCreateBody { env: Some(vec!["CACHE=off".to_owned(), "LOG=warn".to_owned()]), ..small() };
    let second = ContainerCreateBody { env: Some(vec!["LOG=warn".to_owned(), "CACHE=off".to_owned()]), ..small() };
    // DESIGN [214]: a list is sent in its order, so its order is part of what Docker receives.
    assert_ne!(config_hash(&first)?, config_hash(&second)?, "variables in two orders");
    Ok(())
}

// --- [CREATE_BODY]

#[rstest]
fn bare_container_is_named_labelled_and_kept_by_the_defaults_of_this_product(#[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn Error>> {
    let wanted = wanted_of(&golden(include_str!("../fixtures/container-bare/document.json"))?, system, DIGEST)?;
    assert_eq!(wanted.name, "zirbana.tools.local.search", "DESIGN [213] on {system:?}");
    assert_eq!(wanted.body.image.as_deref(), Some("<image>"), "DESIGN [214]: the image as its row writes it, on {system:?}");
    let labels = BTreeMap::from([
        ("zirbana.project", Some("tools.local".to_owned())),
        ("zirbana.name", Some("container:search".to_owned())),
        ("zirbana.config-hash", Some(config_hash(&wanted.body)?)),
        ("zirbana.image", Some(DIGEST.to_owned())),
        ("zirbana.session", None),
        ("zirbana.engine", None),
    ]);
    assert_eq!(labelled(&wanted.body), labels, "DESIGN [212] and [217] on {system:?}");
    assert_eq!(restarting(&wanted.body), (Some(RestartPolicyNameEnum::UNLESS_STOPPED), 0), "DESIGN 08.2[02]: `'always'` is `unless-stopped`, on {system:?}");
    assert_eq!(wanted.body.host_config.and_then(|host| host.log_config).and_then(|log| log.typ).as_deref(), Some("local"), "DESIGN [211] and 08.2: Docker's `local` driver, on {system:?}");
    assert_eq!(wanted.body.stop_timeout, Some(10), "DESIGN 08.2[05] and [220]: 10 seconds, on {system:?}");
    Ok(())
}

#[test]
fn full_container_reaches_docker_as_it_states() -> Result<(), Box<dyn Error>> {
    let wanted = wanted_of(&golden(include_str!("../fixtures/container-full/document.json"))?, System::Linux, DIGEST)?;
    assert_eq!(wanted.body.env, Some(vec!["CACHE=off".to_owned(), "LOG=warn".to_owned()]), "Docker's `KEY=VALUE`, in key order by rule [11] of `STANDARD.md` section 02");
    let check = HealthConfig {
        test: Some(vec!["CMD".to_owned(), "search".to_owned(), "--check".to_owned()]),
        interval: Some(30_000_000_000),
        timeout: Some(5_000_000_000),
        retries: Some(3),
        start_period: Some(30_000_000_000),
        start_interval: Some(1_000_000_000),
    };
    assert_eq!(wanted.body.healthcheck, Some(check), "DESIGN [221]: `CMD`, start period of `within`, 1 s, 30 s, 5 s, and 3 retries, in nanoseconds");
    assert_eq!(wanted.body.stop_timeout, Some(2), "DESIGN [220]: 1500 ms rounded up");
    assert_eq!(restarting(&wanted.body), (Some(RestartPolicyNameEnum::ON_FAILURE), 3), "DESIGN 08.2[02] and [03]: `on-failure:3`");
    assert_eq!(labelled(&wanted.body).get("zirbana.config-hash").cloned().flatten(), Some(config_hash(&wanted.body)?), "DESIGN [212] and [214]: the label holds the hash of its own body");
    Ok(())
}

#[rstest]
#[case::command(r#","command":["search","--serve"]"#)]
#[case::variable(r#","env":{"LOG":"warn"}"#)]
#[case::stop_time(r#","keep":{"stop":{"within":"30s"}}"#)]
#[case::stop_signal(r#","keep":{"stop":{"signal":"INT"}}"#)]
#[case::health_check(r#","keep":{"ready":{"exec":["true"]}}"#)]
fn each_field_docker_fixes_at_create_changes_the_config_hash(#[case] fields: &str, #[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn Error>> {
    let (plain, stated) = (search("", system)?, search(fields, system)?);
    // DESIGN [214]: the hash covers what Docker receives, and each of these reaches it.
    assert_ne!(labelled(&stated.body).get("zirbana.config-hash"), labelled(&plain.body).get("zirbana.config-hash"), "fields: {fields} on {system:?}");
    Ok(())
}

#[test]
fn image_as_its_row_writes_it_changes_the_config_hash() -> Result<(), Box<dyn Error>> {
    let (first, second) = (search("", System::Linux)?, search("", System::Linux)?);
    let other =
        wanted_of(&decoded(format!(r#"{{"schema":"{ENGINE}","backend":"tools","local":{{"containers":[{{"id":"container:search","image":"<other>"}}]}}}}"#).as_bytes())?, System::Linux, DIGEST)?;
    assert_eq!(labelled(&first.body), labelled(&second.body), "one document gives one body twice");
    assert_ne!(labelled(&other.body).get("zirbana.config-hash"), labelled(&first.body).get("zirbana.config-hash"), "DESIGN [214]: the image as its row writes it");
    Ok(())
}

#[test]
fn digest_of_a_pull_moves_the_image_label_and_leaves_the_config_hash() -> Result<(), Box<dyn Error>> {
    let document = golden(include_str!("../fixtures/container-bare/document.json"))?;
    let (pulled, moved) = (wanted_of(&document, System::Linux, DIGEST)?, wanted_of(&document, System::Linux, MOVED)?);
    assert_eq!(labelled(&moved.body).get("zirbana.image").cloned().flatten().as_deref(), Some(MOVED), "DESIGN [217]: the digest as pulled");
    assert_eq!(labelled(&moved.body).get("zirbana.config-hash"), labelled(&pulled.body).get("zirbana.config-hash"), "DESIGN [214]: labels sit outside the hash");
    Ok(())
}

#[rstest]
#[case::always_by_default("", RestartPolicyNameEnum::UNLESS_STOPPED, 0)]
#[case::always_stated(r#","keep":{"restart":"always"}"#, RestartPolicyNameEnum::UNLESS_STOPPED, 0)]
#[case::never(r#","keep":{"start":"manual","restart":"never"}"#, RestartPolicyNameEnum::NO, 0)]
#[case::on_failure_unlimited_by_default(r#","keep":{"start":"manual","restart":"on-failure"}"#, RestartPolicyNameEnum::ON_FAILURE, 0)]
#[case::on_failure_unlimited_stated(r#","keep":{"start":"manual","restart":"on-failure","attempts":"unlimited"}"#, RestartPolicyNameEnum::ON_FAILURE, 0)]
#[case::on_failure_once(r#","keep":{"start":"manual","restart":"on-failure","attempts":1}"#, RestartPolicyNameEnum::ON_FAILURE, 1)]
#[case::on_failure_thrice(r#","keep":{"start":"manual","restart":"on-failure","attempts":3}"#, RestartPolicyNameEnum::ON_FAILURE, 3)]
fn restart_and_attempts_reach_docker_as_its_restart_policy(
    #[case] fields: &str,
    #[case] name: RestartPolicyNameEnum,
    #[case] retries: i64,
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn Error>> {
    // DESIGN 08.2[02] and [03]: `no`, `on-failure`, `unless-stopped`, and `on-failure:N` alone.
    assert_eq!(restarting(&search(fields, system)?.body), (Some(name), retries), "fields: {fields} on {system:?}");
    Ok(())
}

#[test]
fn restart_and_attempts_leave_the_config_hash() -> Result<(), Box<dyn Error>> {
    let hashes = [
        r#","keep":{"start":"manual"}"#,
        r#","keep":{"start":"manual","restart":"never"}"#,
        r#","keep":{"start":"manual","restart":"on-failure"}"#,
        r#","keep":{"start":"manual","restart":"on-failure","attempts":3}"#,
    ]
    .map(|fields| search(fields, System::Linux).map(|wanted| labelled(&wanted.body).get("zirbana.config-hash").cloned().flatten()));
    let [always, never, unlimited, thrice] = hashes;
    let always = always?;
    // DESIGN [214] and [218]: Docker changes a restart policy in place, so no change to it recreates a container.
    assert_eq!([never?, unlimited?, thrice?], [always.clone(), always.clone(), always], "four restart policies of one container");
    Ok(())
}

#[rstest]
#[case::left_out("", 10)]
#[case::one_millisecond(r#","keep":{"stop":{"within":"1ms"}}"#, 1)]
#[case::just_under_a_second(r#","keep":{"stop":{"within":"999ms"}}"#, 1)]
#[case::one_second(r#","keep":{"stop":{"within":"1s"}}"#, 1)]
#[case::just_over_a_second(r#","keep":{"stop":{"within":"1001ms"}}"#, 2)]
#[case::half_past(r#","keep":{"stop":{"within":"1500ms"}}"#, 2)]
#[case::one_minute(r#","keep":{"stop":{"within":"1m"}}"#, 60)]
fn stop_time_reaches_docker_rounded_up_to_whole_seconds(#[case] fields: &str, #[case] seconds: i64) -> Result<(), Box<dyn Error>> {
    // DESIGN [220], with 10 seconds where `within` is left out (DESIGN 08.2[05]).
    assert_eq!(search(fields, System::Linux)?.body.stop_timeout, Some(seconds), "fields: {fields}");
    Ok(())
}

#[test]
fn two_stop_signals_reach_docker_as_two_signals() -> Result<(), Box<dyn Error>> {
    let (interrupt, quit) = (search(r#","keep":{"stop":{"signal":"INT"}}"#, System::Linux)?, search(r#","keep":{"stop":{"signal":"QUIT"}}"#, System::Linux)?);
    assert!(interrupt.body.stop_signal.is_some(), "DESIGN 08.2[05]: a stated signal reaches Docker");
    assert_ne!(interrupt.body.stop_signal, quit.body.stop_signal, "DESIGN 08.2[05]: `INT` and `QUIT`");
    Ok(())
}

#[rstest]
#[case::within_left_out(r#","keep":{"ready":{"exec":["true"]}}"#, 60_000_000_000)]
#[case::half_a_minute(r#","keep":{"ready":{"exec":["true"],"within":"30s"}}"#, 30_000_000_000)]
#[case::part_of_a_second(r#","keep":{"ready":{"exec":["true"],"within":"1500ms"}}"#, 1_500_000_000)]
#[case::two_minutes(r#","keep":{"ready":{"exec":["true"],"within":"2m"}}"#, 120_000_000_000)]
fn exec_probe_is_a_health_check_whose_start_period_is_its_time(#[case] fields: &str, #[case] start_period: i64) -> Result<(), Box<dyn Error>> {
    let check = HealthConfig {
        test: Some(vec!["CMD".to_owned(), "true".to_owned()]),
        interval: Some(30_000_000_000),
        timeout: Some(5_000_000_000),
        retries: Some(3),
        start_period: Some(start_period),
        start_interval: Some(1_000_000_000),
    };
    // DESIGN [221], and 60 seconds where `within` is left out (DESIGN [222]).
    assert_eq!(search(fields, System::Linux)?.body.healthcheck, Some(check), "fields: {fields}");
    Ok(())
}

#[test]
fn container_of_local_reaches_the_host_by_name_on_linux_and_through_colima_on_a_mac() -> Result<(), Box<dyn Error>> {
    let extra = |system| search("", system).map(|wanted| wanted.body.host_config.and_then(|host| host.extra_hosts).unwrap_or_default());
    let gateway = "host.docker.internal:host-gateway".to_owned();
    assert!(extra(System::Linux)?.contains(&gateway), "DESIGN [256]: the engine adds the alias on Linux");
    assert!(!extra(System::Mac)?.contains(&gateway), "DESIGN [256]: Colima provides the alias on a Mac");
    Ok(())
}

#[test]
fn network_of_local_is_a_bridge_labelled_by_its_project_with_no_config_hash() -> Result<(), Box<dyn Error>> {
    let network = network(&Name::try_new("tools")?);
    assert_eq!(network.name, "zirbana.tools.local", "DESIGN [213]");
    assert_eq!(network.driver.as_deref(), Some("bridge"), "DESIGN [213]");
    let labels = network.labels.unwrap_or_default();
    assert_eq!(labels.get("zirbana.project").map(String::as_str), Some("tools.local"), "DESIGN [216]");
    assert!(!labels.contains_key("zirbana.config-hash"), "DESIGN [216]: a network holds no config hash");
    Ok(())
}

// --- [PLAN]

#[test]
fn container_docker_lacks_is_created() -> Result<(), Box<dyn Error>> {
    let search = search("", System::Linux)?;
    assert_eq!(plan(slice::from_ref(&search), &[])?, vec![Change::Create(search)], "DESIGN [218]: a wanted container with no observed one");
    Ok(())
}

#[test]
fn container_docker_holds_as_wanted_is_left_as_it_is() -> Result<(), Box<dyn Error>> {
    let search = search("", System::Linux)?;
    assert_eq!(plan(slice::from_ref(&search), &[holding(&search)])?, vec![Change::Unchanged { name: search.name }], "DESIGN [218]: hash, image, and restart policy all equal");
    Ok(())
}

#[rstest]
#[case::always_where_unless_stopped_is_wanted(Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ALWAYS), maximum_retry_count: None }))]
#[case::no(Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None }))]
#[case::on_failure_five_times(Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ON_FAILURE), maximum_retry_count: Some(5) }))]
#[case::left_out(None)]
fn container_whose_restart_policy_differs_is_updated_in_place(#[case] observed: Option<RestartPolicy>) -> Result<(), Box<dyn Error>> {
    let search = search("", System::Linux)?;
    let want = Change::Update { name: search.name.clone(), body: ContainerUpdateBody { restart_policy: policy(&search.body), ..ContainerUpdateBody::default() } };
    assert_eq!(plan(slice::from_ref(&search), &[restarted(holding(&search), observed.clone())])?, vec![want], "DESIGN [218]: observed policy {observed:?}");
    Ok(())
}

#[test]
fn container_whose_retry_count_alone_differs_is_updated_in_place() -> Result<(), Box<dyn Error>> {
    let search = search(r#","keep":{"start":"manual","restart":"on-failure","attempts":3}"#, System::Linux)?;
    let observed = restarted(holding(&search), Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ON_FAILURE), maximum_retry_count: Some(5) }));
    let want = Change::Update { name: search.name.clone(), body: ContainerUpdateBody { restart_policy: policy(&search.body), ..ContainerUpdateBody::default() } };
    assert_eq!(plan(slice::from_ref(&search), &[observed])?, vec![want], "DESIGN [218]: `on-failure:5` held where `on-failure:3` is wanted");
    Ok(())
}

#[rstest]
#[case::config_hash("zirbana.config-hash", "0000000000000000000000000000000000000000000000000000000000000000", identity)]
#[case::image_digest("zirbana.image", MOVED, identity)]
#[case::config_hash_beside_a_restart_policy(
    "zirbana.config-hash",
    "0000000000000000000000000000000000000000000000000000000000000000",
    |held| restarted(held, Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None }))
)]
#[case::image_digest_beside_a_restart_policy("zirbana.image", MOVED, |held| restarted(held, Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), maximum_retry_count: None })))]
fn container_whose_config_hash_or_image_differs_is_created_again(
    #[case] key: &str,
    #[case] value: &str,
    #[case] beside: fn(ContainerInspectResponse) -> ContainerInspectResponse,
) -> Result<(), Box<dyn Error>> {
    let search = search("", System::Linux)?;
    let observed = beside(relabelled(holding(&search), key, value));
    // DESIGN [218]: a recreate takes the restart policy with every other field, so a differing policy beside it names no update.
    assert_eq!(plan(slice::from_ref(&search), slice::from_ref(&observed))?, vec![Change::Recreate(search)], "DESIGN [218]: observed {observed:?}");
    Ok(())
}

#[test]
fn labelled_container_of_its_own_project_no_row_wants_is_removed() -> Result<(), Box<dyn Error>> {
    let search = search("", System::Linux)?;
    let want = settled(vec![Change::Unchanged { name: search.name.clone() }, Change::Remove { name: "zirbana.tools.local.old".to_owned() }]);
    // DESIGN 07.1 and [219]: an orphan is found by its labels and removed at apply.
    assert_eq!(plan(slice::from_ref(&search), &[holding(&search), stranger(Some("tools.local"), "zirbana.tools.local.old")])?, want, "`container:old` of project `tools.local`");
    Ok(())
}

#[rstest]
#[case::another_backend(Some("shop.local"), "zirbana.shop.local.old")]
#[case::another_environment_of_its_backend(Some("tools.staging"), "zirbana.tools.staging.old")]
#[case::a_sandbox(Some("sandbox"), "old")]
#[case::a_session(Some("session"), "old")]
#[case::a_probe(Some("probe"), "old")]
#[case::no_label(None, "old")]
fn container_outside_its_own_project_is_never_planned(#[case] project: Option<&str>, #[case] name: &str) -> Result<(), Box<dyn Error>> {
    let search = search("", System::Linux)?;
    // DESIGN [212] and [219]: a project value holds its backend and environment, and one with no dot never equals a backend's.
    assert_eq!(plan(slice::from_ref(&search), &[holding(&search), stranger(project, name)])?, vec![Change::Unchanged { name: search.name }], "project {project:?}, container {name}");
    Ok(())
}

#[test]
fn nothing_wanted_and_nothing_held_plans_nothing() -> Result<(), Box<dyn Error>> {
    assert_eq!(plan(&[], &[])?, Vec::new(), "no row and no container");
    Ok(())
}

#[test]
fn every_container_of_its_project_is_removed_when_no_row_is_left() -> Result<(), Box<dyn Error>> {
    let (search, cache) = (named("search")?, named("cache")?);
    let want = vec![Change::Remove { name: cache.name.clone() }, Change::Remove { name: search.name.clone() }];
    // DESIGN [219]: a merge that deletes every row ends every container of its project.
    assert_eq!(plan(&[], &[holding(&search), holding(&cache)])?, want, "two held containers and no row");
    Ok(())
}

#[test]
fn each_container_is_planned_on_its_own() -> Result<(), Box<dyn Error>> {
    let (search, cache, index) = (named("search")?, named("cache")?, named("index")?);
    let observed = [holding(&search), relabelled(holding(&index), "zirbana.image", MOVED)];
    let want = vec![Change::Create(cache.clone()), Change::Recreate(index.clone()), Change::Unchanged { name: search.name.clone() }];
    assert_eq!(plan(&[search, cache, index], &observed)?, want, "DESIGN [218]: one held as wanted, one missing, one pulled at another digest");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// A body's hash is the hash of that body with its labels, restart policy, and resource fields cleared, whatever values those hold (DESIGN [214]).
    #[test]
    fn hash_ignores_every_value_of_a_cleared_field(
        image in "[a-z]{1,8}(:[0-9]{1,2})?",
        labels in option::of(hash_map("zirbana\\.[a-z-]{1,12}", "[ -~]{0,16}", 0..4)),
        name in option::of(select(vec![RestartPolicyNameEnum::NO, RestartPolicyNameEnum::ALWAYS, RestartPolicyNameEnum::UNLESS_STOPPED, RestartPolicyNameEnum::ON_FAILURE])),
        retries in option::of(0_i64..=10),
        memory in option::of(1_i64..=(1_i64 << 40)),
        nano_cpus in option::of(1_i64..=64_000_000_000),
        pids_limit in option::of(1_i64..=100_000),
    ) {
        let bare = ContainerCreateBody { image: Some(image), ..small() };
        let host = bare.host_config.clone().unwrap_or_default();
        let held = ContainerCreateBody {
            labels,
            host_config: Some(HostConfig { restart_policy: Some(RestartPolicy { name, maximum_retry_count: retries }), memory, nano_cpus, pids_limit, ..host.clone() }),
            ..bare.clone()
        };
        let cleared = ContainerCreateBody { labels: None, host_config: Some(HostConfig { restart_policy: None, memory: None, nano_cpus: None, pids_limit: None, ..host }), ..bare };
        prop_assert_eq!(config_hash(&held).map_err(|error| TestCaseError::fail(error.to_string()))?, config_hash(&cleared).map_err(|error| TestCaseError::fail(error.to_string()))?);
    }

    /// Every hash is 64 lowercase hex digits (DESIGN [215]), and two bodies that differ in their image differ in their hash (DESIGN [214]).
    #[test]
    fn every_hash_is_lowercase_hex_and_follows_its_image(
        (image, other) in ("[a-z]{1,8}(:[0-9]{1,2})?", "[a-z]{1,8}(:[0-9]{1,2})?").prop_filter("two images", |(image, other)| image != other),
        env in vec("[A-Z]{1,6}=[ -~]{0,12}", 0..4),
    ) {
        let body = ContainerCreateBody { image: Some(image), env: Some(env), ..small() };
        let hash = config_hash(&body).map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert!(hash.len() == 64 && hash.bytes().all(|digit| digit.is_ascii_digit() || (b'a'..=b'f').contains(&digit)), "hash {} of {:?}", hash, body);
        let moved = config_hash(&ContainerCreateBody { image: Some(other), ..body }).map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert_ne!(hash, moved);
    }

    /// Every variable reaches Docker once as `KEY=VALUE`, in key order (rule [11] of `STANDARD.md` section 02).
    #[test]
    fn every_variable_reaches_docker_once_in_key_order(env in btree_map("[A-Z][A-Z_]{0,7}", "[a-z0-9]{0,8}", 1..6)) {
        let stated = env.iter().map(|(key, value)| format!(r#""{key}":"{value}""#)).collect::<Vec<_>>().join(",");
        let wanted = search(&format!(r#","env":{{{stated}}}"#), System::Linux).map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert_eq!(wanted.body.env, Some(env.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>()));
    }

    /// Every stop time reaches Docker as the least whole count of seconds that holds it (DESIGN [220]).
    #[test]
    fn every_stop_time_reaches_docker_rounded_up(milliseconds in 1_u64..=86_400_000) {
        let wanted = search(&format!(r#","keep":{{"stop":{{"within":"{milliseconds}ms"}}}}"#), System::Linux).map_err(|error| TestCaseError::fail(error.to_string()))?;
        let seconds = i64::try_from(milliseconds.div_ceil(1000)).map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert_eq!(wanted.body.stop_timeout, Some(seconds));
    }

    /// Every container Docker honors, held as its wanted body states, is left as it is, and held under any other restart policy is updated in place (DESIGN [218]).
    #[test]
    fn every_container_held_as_wanted_is_left_and_held_otherwise_is_updated(
        keep in prop_oneof![
            Just(String::new()),
            select(vec!["never", "on-failure", "always"]).prop_map(|restart| format!(r#","keep":{{"start":"manual","restart":"{restart}"}}"#)),
            (1_u32..=20).prop_map(|count| format!(r#","keep":{{"start":"manual","restart":"on-failure","attempts":{count}}}"#)),
        ],
        system in select(vec![System::Mac, System::Linux]),
        held_count in 21_i64..=30,
    ) {
        let search = search(&keep, system).map_err(|error| TestCaseError::fail(error.to_string()))?;
        let unchanged = plan(slice::from_ref(&search), &[holding(&search)]).map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert_eq!(unchanged, vec![Change::Unchanged { name: search.name.clone() }], "keep: {}", keep);
        // `on-failure` with 21 or more retries differs from every policy the generator wants: another name, unlimited, or 20 retries at most.
        let held = restarted(holding(&search), Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ON_FAILURE), maximum_retry_count: Some(held_count) }));
        let update = Change::Update { name: search.name.clone(), body: ContainerUpdateBody { restart_policy: policy(&search.body), ..ContainerUpdateBody::default() } };
        prop_assert_eq!(plan(&[search], &[held]).map_err(|error| TestCaseError::fail(error.to_string()))?, vec![update], "keep: {}", keep);
    }
}
