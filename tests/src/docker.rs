//! The pure half of the Docker driver: the create body the engine sends Docker for a resolved container, the labels of each Docker object, the config hash and what it covers,
//! and the plan of each container from what is wanted and what a driver observed, with no Docker and no clock.
//!
//! Interface these tests are written against, in `zirbana_planner::docker`, over `bollard_stubs::models`:
//! - `wanted(project: &str, container: &zirbana_document::Container<zirbana_resolver::Keep>, base: ContainerCreateBody, system: Os, digest: &str,
//!   deadline: Option<Timestamp>) -> Result<Wanted, _>`: the name and create body of one resolved container of `local` over the fields of `base` it
//!   leaves, which a declared container passes empty, pulled at `digest`, an expiring one carrying its deadline as the label `zirbana.deadline`, in
//!   RFC 3339 in UTC (decision 226), and a stated `renew` its time as `zirbana.time`, in jiff's friendly form (decision 212)
//! - `carried(backend: &Name, container: &Container<Keep>, observed: &[ContainerInspectResponse], now: Timestamp) -> Result<Option<Timestamp>, jiff::Error>`:
//!   the deadline `wanted` takes, none for a container that is not expiring, the readable `zirbana.deadline` label of the held container of its name, or
//!   `now` plus its time (decision 432)
//! - `Wanted { name: String, body: ContainerCreateBody, started: bool, helper: Option<ContainerCreateBody>, uploads: Vec<Upload>, routes: NEVec<Route> }`,
//!   a declared container's one route the pull of its image (decision 217)
//! - `config_hash(body: &ContainerCreateBody) -> Result<String, _>`: decisions 214 and 215 of `DESIGN.md` section 16
//! - `network(project: &str) -> NetworkCreateRequest`: the bridge network of a Docker project
//! - `planned(project: &str, wanted: &[Wanted], parts: &[Machine<Wanted>], observed: &[ContainerInspectResponse], networks: &[Network], listed:
//!   &[ContainerSummary], volumes: &[Volume]) -> Result<Steps, NEVec<HeldError>>`: the changes in their steps, each run after the one before
//!   it ends, in no stated order inside a step, or each wanted name a container outside the project holds; `parts.rs` tests a part's
//! - `Steps { prepared: Vec<Change>, wanted: Vec<Change>, pooled: Vec<Change>, cleared: Vec<Change> }`, the steps of decisions 399 and 460, empty by
//!   default
//! - `HeldError { name: String, holder: Holder }`, a wanted name of a container or of the project's network held outside the project, and
//!   `Holder::{Container(Option<String>), Network(Option<String>), Volume}`, its holder with the first 12 digits of its id, none where Docker
//!   gives it none
//! - `Change::{Pull(Image { name: String, digest: String, routes: NEVec<Route> }), CreateNetwork(NetworkCreateRequest), RemoveNetwork { name: String }, Create(Wanted), Recreate(Wanted),
//!   Update { name: String, body: ContainerUpdateBody }, Unchanged { name: String }, Remove { name: String }}`, each `name` a Docker name with no `/`
//!
//! A refusal of a `ready.within` past 2^53 − 1 nanoseconds (decision 359) is the resolver's, tested in `resolver.rs`. No container of `local`
//! states a resource, so a case that wants one writes it into the planner's body by hand. Docker 29.5.2 reports `MaximumRetryCount` of 0 and `Name`
//! of `no` for a container created with no count or no policy, so no case holds an observed policy without them.
//!
//! Left open by the specs, and tested nowhere here:
//! - A deadline given to a container that is not expiring, and none given to an expiring one
//! - The text of a deadline holding a fraction of a second, which RFC 3339 writes with any count of digits
//! - A `ready.within` below the 1 millisecond floor of Docker's health check
//! - A held container of a wanted row under the temporary name of an interrupted recreate (decision 213)
//! - The order of the changes inside one step

use core::convert::identity;
use core::{iter, slice};
use std::collections::HashMap;

use bollard_stubs::models::{
    ContainerConfig, ContainerCreateBody, ContainerInspectResponse, ContainerSummary, ContainerUpdateBody, EndpointSettings, HealthConfig, HostConfig, HostConfigLogConfig, Mount, MountType, Network,
    NetworkCreateRequest, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum,
};
use jiff::{Timestamp, ToSpan as _};
use nonempty_collections::{NEVec, nev};
use proptest::collection::{btree_map, hash_map, vec};
use proptest::option;
use proptest::prelude::{Just, prop_assert, prop_assert_eq, prop_assert_ne, prop_assume, prop_oneof, proptest};
use proptest::sample::select;
use proptest::strategy::Strategy;
use rstest::rstest;
use serde_json::error::Category;
use serde_json::{Value, json};
use zirbana_document::{Container, Document, DocumentError};
use zirbana_planner::docker::{Change, HeldError, Holder, Image, PartError, Route, Steps, Wanted, carried, config_hash, network, planned, project, wanted};
use zirbana_resolver::{Keep, resolved};
use zirbana_types::{Name, Os, Refusal};

use crate::document::golden;

/// The image of the helper that probes a container's `{ http }` or `{ tcp }`: `quay.io/curl/curl:8.23.0` of 2026-10-28 by its digest
/// (`phase-05-plan.md` 04.3[01]), written as `Rule::Reference` writes an image by digest.
pub(crate) const PIN: &str = "quay.io/curl/curl@sha256:3fb7e13e5d179a845c97d78204f3f1064d1907037f26a3ebf91710571151fd93";

/// A digest a pull of `<image>` gave, written by hand.
pub(crate) const DIGEST: &str = "sha256:5f1d3c9a2b7e4f60a8c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f7081";

/// A second digest of the same reference, after its tag moved.
const MOVED: &str = "sha256:0e9d8c7b6a5f4e3d2c1b0a9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c5b";

/// The hash of `small`, by hand, `LOG` the log config of `logs` in RFC 8785's order,
/// `{"Config":{"labels":"zirbana.project,zirbana.name","max-file":"5","max-size":"50000000","tag":"{{.Name}}"},"Type":"json-file"}`:
/// `printf '%s' '{"Env":["LOG=warn"],"HostConfig":{"LogConfig":LOG},"Image":"redis:8","StopTimeout":10}' | shasum -a 256`.
const SMALL_HASH: &str = "ea8cec3b275c00b9e53d2f060dfa269033ea57f34ea5b72203e7057908bff249";

/// Docker's name for the container `search` of backend `tools`.
const SEARCH: &str = "zirbana.tools.local.search";

/// The hash of the bare `search` of backend `tools` on Linux, by hand, over its RFC 8785 bytes with its labels and restart policy cleared:
/// `printf '%s' '{"HostConfig":{"ExtraHosts":["host.docker.internal:host-gateway"],"LogConfig":LOG,"NetworkMode":"zirbana.tools.local"},' \
///   '"Image":"<image>","NetworkingConfig":{"EndpointsConfig":{"zirbana.tools.local":{"Aliases":["search"]}}},"StopTimeout":10}' | shasum -a 256`, `LOG` as
/// `SMALL_HASH` writes it.
const BARE_LINUX_HASH: &str = "c96c1bd3e2dc5930b5217fa03ce20d116cb47a4abfdcf9a90a08636216ae3b19";

/// The container `search` of backend `tools`, expiring two days after it is made.
const EXPIRING: &str = r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"2d"}}}"#;

/// 2026-11-26T10:00:00Z, as seconds since the epoch.
const NOV_26: Timestamp = Timestamp::constant(1_795_687_200, 0);

/// 2027-01-01T00:00:00Z, as seconds since the epoch.
const NEW_YEAR: Timestamp = Timestamp::constant(1_798_761_600, 0);

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("{0} containers where the document declares one")]
    Containers(usize),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error("refused: {0:?}")]
    Held(NEVec<HeldError>),
    #[error(transparent)]
    Part(#[from] PartError),
    #[error("the catalog states no `machine` form of this member in this category")]
    Unformed,
}

/// A document of a backend whose `local` holds this one container, decoded.
pub(crate) fn document(backend: &str, container: &str) -> Result<Document, DocumentError> {
    golden(&format!(r#"{{"schema":"<version>","backend":"{backend}","local":{{"containers":[{container}]}}}}"#))
}

/// The one container the resolver gives a document on a system: the only place the suite names the resolver's output, and it reads no field of it.
pub(crate) fn resolved_of(document: &Document, system: Os) -> Result<Container<Keep>, Failure> {
    let resources = resolved(document, system).map_err(DocumentError::Rules)?;
    let [container] = <[Container<Keep>; 1]>::try_from(resources.containers).map_err(|containers| Failure::Containers(containers.len()))?;
    Ok(container)
}

/// What the driver wants for the one container the resolver gives a document, under the document's backend, on a system, pulled at a digest, with a
/// deadline.
fn wanted_of(document: &Document, system: Os, digest: &str, deadline: Option<Timestamp>) -> Result<Wanted, Failure> {
    Ok(wanted(&project(&document.backend), &resolved_of(document, system)?, ContainerCreateBody::default(), system, digest, deadline)?)
}

/// What the driver wants for a container of backend `tools` on Linux, pulled at `DIGEST`, with a deadline.
fn dated(stated: &str, deadline: Option<Timestamp>) -> Result<Wanted, Failure> { wanted_of(&document("tools", stated)?, Os::Linux, DIGEST, deadline) }

/// The deadline a container of backend `tools` carries at `now`, from what Docker holds.
fn carried_of(stated: &str, observed: &[ContainerInspectResponse], now: Timestamp) -> Result<Option<Timestamp>, Failure> {
    Ok(carried(&Name::try_new("tools")?, &resolved_of(&document("tools", stated)?, Os::Linux)?, observed, now)?)
}

/// What the driver wants for the container `search` of image `<image>` of backend `tools`, with these fields after its image, on a system, pulled at `DIGEST`.
pub(crate) fn search(fields: &str, system: Os) -> Result<Wanted, Failure> { wanted_of(&document("tools", &format!(r#"{{"id":"container:search","image":"<image>"{fields}}}"#))?, system, DIGEST, None) }

/// What the driver wants for a container of image `<image>` of backend `tools` under this name, with no other field, on Linux, pulled at `DIGEST`.
fn named(name: &str) -> Result<Wanted, Failure> { wanted_of(&document("tools", &format!(r#"{{"id":"container:{name}","image":"<image>"}}"#))?, Os::Linux, DIGEST, None) }

/// Labels as Docker holds them.
fn labels<const N: usize>(pairs: [(&str, &str); N]) -> HashMap<String, String> { pairs.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }

/// The value of one label a body carries.
fn label<'body>(body: &'body ContainerCreateBody, key: &str) -> Option<&'body str> { body.labels.as_ref()?.get(key).map(String::as_str) }

/// Docker's `json-file` driver, which every create body states (decisions 211 and 581): rotated at 50 MB, the size a daemon's log rotates at
/// unless stated, keeping five files, as `tend` keeps `<name>.log` and four more of a daemon's, each line tagged with the container's name and
/// carrying its `zirbana.project` and `zirbana.name` labels, by which a Collector keeps its backend's records.
pub(crate) fn logs() -> HostConfigLogConfig {
    let options = [("max-size", "50000000"), ("max-file", "5"), ("tag", "{{.Name}}"), ("labels", "zirbana.project,zirbana.name")];
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(labels(options)) }
}

/// A health check of `CMD` and these words, under decision 221's interval, timeout, retries, and start interval, waiting `start_period` nanoseconds.
fn check(words: &[&str], start_period: i64) -> HealthConfig {
    let test = Some(iter::once("CMD").chain(words.iter().copied()).map(str::to_owned).collect());
    HealthConfig { test, interval: Some(30_000_000_000), timeout: Some(5_000_000_000), retries: Some(3), start_period: Some(start_period), start_interval: Some(1_000_000_000) }
}

/// A count of nanoseconds up to a day, a whole count of seconds drawn as often as any time, since a uniform draw meets one once in a billion.
pub(crate) fn nanoseconds() -> impl Strategy<Value = u64> { prop_oneof![(1_u64..=86_400).prop_map(|seconds| seconds * 1_000_000_000), 1_u64..=86_400_000_000_000] }

/// The host config of a body, empty where it states none.
fn host(body: &ContainerCreateBody) -> HostConfig { body.host_config.clone().unwrap_or_default() }

/// A restart policy as Docker reads it: its name and its count of retries, 0 standing for no limit (`research/this-computer.md` section 04, row 04).
const fn policy(name: RestartPolicyNameEnum, retries: i64) -> RestartPolicy { RestartPolicy { name: Some(name), maximum_retry_count: Some(retries) } }

/// A host config as Docker reports one under a restart policy, with no resource past its zero.
fn restarting(name: RestartPolicyNameEnum, retries: i64) -> HostConfig { HostConfig { restart_policy: Some(policy(name, retries)), ..HostConfig::default() } }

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
    let labels = iter::chain(config.labels.unwrap_or_default(), [(key.to_owned(), value.to_owned())]).collect();
    ContainerInspectResponse { config: Some(ContainerConfig { labels: Some(labels), ..config }), ..held }
}

/// A held container with one label taken away.
fn unlabelled(held: ContainerInspectResponse, key: &str) -> ContainerInspectResponse {
    let config = held.config.unwrap_or_default();
    let labels = config.labels.unwrap_or_default().into_iter().filter(|(name, _)| name != key).collect();
    ContainerInspectResponse { config: Some(ContainerConfig { labels: Some(labels), ..config }), ..held }
}

/// A held container under a Docker name, carrying these labels alone.
fn held<const N: usize>(name: &str, pairs: [(&str, &str); N]) -> ContainerInspectResponse {
    ContainerInspectResponse { name: Some(format!("/{name}")), config: Some(ContainerConfig { labels: Some(labels(pairs)), ..ContainerConfig::default() }), ..ContainerInspectResponse::default() }
}

/// A container no wanted row names, `container:old` under a project where it carries one, with Docker's name for it.
fn stranger(project: Option<&str>, name: &str) -> ContainerInspectResponse {
    let labels = project.map_or_else(HashMap::new, |project| labels([("zirbana.project", project), ("zirbana.name", "container:old")]));
    ContainerInspectResponse {
        id: Some("id-old".to_owned()),
        name: Some(format!("/{name}")),
        config: Some(ContainerConfig { image: Some("<image>".to_owned()), labels: Some(labels), ..ContainerConfig::default() }),
        ..ContainerInspectResponse::default()
    }
}

/// A network as Docker lists it: its name and labels, `zirbana.project` set to a project where it carries one.
fn listed(project: Option<&str>, name: &str) -> Network {
    Network { name: Some(name.to_owned()), driver: Some("bridge".to_owned()), labels: Some(project.map_or_else(HashMap::new, |project| labels([("zirbana.project", project)]))), ..Network::default() }
}

/// The bridge network of a backend's `local`, by hand: named for its project and labelled by it alone (decisions 213 and 216).
pub(crate) fn bridge(backend: &str) -> NetworkCreateRequest {
    NetworkCreateRequest {
        name: format!("zirbana.{backend}.local"),
        driver: Some("bridge".to_owned()),
        labels: Some(labels([("zirbana.project", format!("{backend}.local").as_str())])),
        ..NetworkCreateRequest::default()
    }
}

/// A container as Docker lists it under its names, with its id and labels as Docker gives them.
fn summary(names: &[&str], id: &str, labels: Option<HashMap<String, String>>) -> ContainerSummary {
    ContainerSummary { id: Some(id.to_owned()), names: Some(names.iter().map(|name| format!("/{name}")).collect()), labels, ..ContainerSummary::default() }
}

/// Changes in one order, by the image and digest or name each acts on, since no line orders the changes of a step.
pub(crate) fn sorted(mut changes: Vec<Change>) -> Vec<Change> {
    changes.sort_by_cached_key(|change| match change {
        Change::Pull(Image { name, digest, routes: _ }) => format!("{name}@{digest}"),
        Change::CreateNetwork(network) => network.name.clone(),
        Change::Create(wanted) | Change::Recreate(wanted) => wanted.name.clone(),
        Change::RemoveNetwork { name } | Change::CreateVolume { name, body: _ } | Change::Update { name, body: _ } | Change::Unchanged { name } | Change::Remove { name } => name.clone(),
    });
    changes
}

/// The steps of backend `tools` for these wanted and observed containers and these listed networks, each settled.
fn steps(wanted: &[Wanted], observed: &[ContainerInspectResponse], networks: &[Network]) -> Result<Steps, Failure> {
    let Steps { prepared, wanted, pooled, cleared } = planned(&project(&Name::try_new("tools")?), wanted, &[], observed, networks, &[], &[]).map_err(Failure::Held)?;
    Ok(Steps { prepared: sorted(prepared), wanted: sorted(wanted), pooled: sorted(pooled), cleared: sorted(cleared) })
}

/// The network of backend `tools` as Docker lists it.
fn listed_network() -> Network { listed(Some("tools.local"), "zirbana.tools.local") }

/// The pull of a declared container's image at a digest, by the one route its reference names (decision 217).
pub(crate) fn pulled(image: &str, digest: &str) -> Change { Change::Pull(Image { name: image.to_owned(), digest: digest.to_owned(), routes: nev![Route::Registry(image.to_owned())] }) }

/// The pull of `<image>` at `DIGEST`, which each create and recreate of these tests runs.
fn pull() -> Change { pulled("<image>", DIGEST) }

/// The steps of a plan that leaves `search` of backend `tools` as Docker holds it and changes nothing else.
fn kept() -> Steps { Steps { wanted: vec![Change::Unchanged { name: SEARCH.to_owned() }], ..Steps::default() } }

/// The steps of a plan that creates a wanted container of `<image>` at `DIGEST` and changes nothing else.
fn created(wanted: &Wanted) -> Steps { Steps { prepared: vec![pull()], wanted: vec![Change::Create(wanted.clone())], ..Steps::default() } }

/// The steps of a plan that recreates a wanted container of `<image>` at `DIGEST` and changes nothing else.
fn remade(wanted: &Wanted) -> Steps { Steps { prepared: vec![pull()], wanted: vec![Change::Recreate(wanted.clone())], ..Steps::default() } }

/// A body of the fields a hash covers, beside a label, a restart policy, and a memory limit it leaves out: the body of `SMALL_HASH`.
fn small() -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some("redis:8".to_owned()),
        env: Some(vec!["LOG=warn".to_owned()]),
        labels: Some(labels([("zirbana.project", "tools.local"), ("zirbana.name", "container:cache")])),
        stop_timeout: Some(10),
        host_config: Some(HostConfig {
            restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), maximum_retry_count: None }),
            log_config: Some(logs()),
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

#[rstest]
// printf '%s' '{}' | shasum -a 256
#[case::empty(ContainerCreateBody::default(), "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a")]
// Labels, restart policy, and memory cleared, keys in UTF-16 order, `HostConfig` before `Image`.
#[case::small(small(), SMALL_HASH)]
// printf '%s' '{"Env":["MOTD=é <b>"],"Healthcheck":{"StartPeriod":60000000000,"Test":["CMD","true"]},"HostConfig":{"LogConfig":LOG},"Image":"search:2"}' | shasum -a 256,
// `LOG` as `SMALL_HASH` writes it
#[case::nested_keys_sorted_integers_whole_and_text_unescaped(
    ContainerCreateBody {
        image: Some("search:2".to_owned()),
        env: Some(vec!["MOTD=é <b>".to_owned()]),
        healthcheck: Some(HealthConfig { test: Some(vec!["CMD".to_owned(), "true".to_owned()]), start_period: Some(60_000_000_000), ..HealthConfig::default() }),
        labels: Some(labels([("zirbana.config-hash", "0000000000000000000000000000000000000000000000000000000000000000")])),
        host_config: Some(HostConfig {
            restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::ON_FAILURE), maximum_retry_count: Some(3) }),
            nano_cpus: Some(2_000_000_000),
            pids_limit: Some(100),
            log_config: Some(logs()),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    },
    "947ebaeaa064da6ff5f623232c387b583540fdd30af6ac5303b2b71312d4e234"
)]
// U+1F600 is 0xD83D 0xDE00 in UTF-16 and sorts before U+E000, which UTF-8 bytes sort first (5d391da2... in that order):
// printf '%s' '{"HostConfig":{"LogConfig":{"Config":{"😀":"b","":"a"},"Type":"local"}}}' | shasum -a 256
#[case::keys_in_utf16_order(
    ContainerCreateBody {
        host_config: Some(HostConfig {
            log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: Some(labels([("\u{E000}", "a"), ("\u{1F600}", "b")])) }),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    },
    "3a838d02e625e7d0a2163400bc108b7cb79cb938bdb36c05236afef19d505330"
)]
// The create body of the byte half of trial 02 (`ARCHITECTURE.md` section 09), as `closures/row-21/src/main.rs` filled it: an image by digest,
// text past ASCII, exposed ports, a health check in nanoseconds, port bindings with an empty port and a null one, and a volume mount, beside labels,
// a restart policy, and three resources the hash clears. The trial printed `393ad1b8…` over this body whole, on macOS and Linux, in a debug and a
// `dist` build (open row [21]); the same bytes with `Labels`, `RestartPolicy`, `Memory`, `MemorySwap`, and `NanoCpus` taken out by hand:
// printf '%s' '{"Cmd":["postgres","-c","shared_buffers=128MB"],"Env":["POSTGRES_PASSWORD=x","TZ=UTC é😀"],"ExposedPorts":{"5432/tcp":{},"8080/tcp":{}},' \
//   '"Healthcheck":{"Interval":30000000000,"Retries":3,"StartInterval":1000000000,"StartPeriod":60000000000,"Test":["CMD","pg_isready"],"Timeout":5000000000},' \
//   '"HostConfig":{"Mounts":[{"Source":"zirbana.b.local.main","Target":"/var/lib/postgresql","Type":"volume"}],' \
//   '"PortBindings":{"5432/tcp":[{"HostIp":"127.0.0.1","HostPort":""}],"8080/tcp":null}},"Image":"postgres@sha256:0123","StopSignal":"SIGTERM","StopTimeout":10}' | shasum -a 256
#[case::trial_of_the_byte_half(
    {
        let bound = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(String::new()) };
        let mount = Mount { target: Some("/var/lib/postgresql".to_owned()), source: Some("zirbana.b.local.main".to_owned()), typ: Some(MountType::VOLUME), ..Mount::default() };
        ContainerCreateBody {
            image: Some("postgres@sha256:0123".to_owned()),
            env: Some(vec!["POSTGRES_PASSWORD=x".to_owned(), "TZ=UTC \u{e9}\u{1f600}".to_owned()]),
            cmd: Some(vec!["postgres".to_owned(), "-c".to_owned(), "shared_buffers=128MB".to_owned()]),
            exposed_ports: Some(vec!["5432/tcp".to_owned(), "8080/tcp".to_owned()]),
            stop_timeout: Some(10),
            stop_signal: Some("SIGTERM".to_owned()),
            labels: Some(labels([("zirbana.project", "v"), ("zirbana.name", "v"), ("zirbana.config-hash", "v"), ("zirbana.image", "v")])),
            healthcheck: Some(check(&["pg_isready"], 60_000_000_000)),
            host_config: Some(HostConfig {
                memory: Some(68_719_476_736),
                nano_cpus: Some(4_000_000_000),
                memory_swap: Some(-1),
                port_bindings: Some(HashMap::from([("5432/tcp".to_owned(), Some(vec![bound])), ("8080/tcp".to_owned(), None)])),
                restart_policy: Some(RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), maximum_retry_count: None }),
                mounts: Some(vec![mount]),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        }
    },
    "b5e1b1b8393d7cd3c882577ee88840e410b9265e29f758ba95ce4d3ffc2fd402"
)]
// printf '%s' '{"StopTimeout":9007199254740991}' | shasum -a 256
#[case::largest_safe_integer(ContainerCreateBody { stop_timeout: Some(9_007_199_254_740_991), ..ContainerCreateBody::default() }, "d8edf5f6a4d3d968993e492f2cfe0433784f8bd27859c2b2d508a2a9abe16392")]
// 2^53 is a double's own, so RFC 8785 writes it whole: printf '%s' '{"StopTimeout":9007199254740992}' | shasum -a 256
#[case::two_to_the_fifty_third(ContainerCreateBody { stop_timeout: Some(9_007_199_254_740_992), ..ContainerCreateBody::default() }, "15591d683df663c61fadd11eb03575353a4303d1c3ee1a4835874774ae6772ee")]
fn create_body_hashes_to_the_digest_of_its_rfc8785_bytes(#[case] body: ContainerCreateBody, #[case] digest: &str) -> Result<(), Failure> {
    assert_eq!(config_hash(&body)?, digest, "DESIGN [214] and [215]: body {body:?}");
    Ok(())
}

#[rstest]
#[case::above(9_007_199_254_740_993)]
#[case::below(-9_007_199_254_740_993)]
fn hash_refuses_an_integer_past_two_to_the_fifty_third_that_a_double_changes(#[case] stop_timeout: i64) {
    // 2^53 + 1 is odd and past 2^53, so no `f64` holds it, and RFC 8785 writes every number as one (DESIGN [214]): `serde_jcs` 0.4.0 refuses it at
    // `src/lib.rs:261-266` and hands its refusal to `serde_json` as data at `src/lib.rs:180-193`.
    let body = ContainerCreateBody { stop_timeout: Some(stop_timeout), ..ContainerCreateBody::default() };
    // `case::two_to_the_fifty_third` of the golden hashes holds the other side of the bound.
    assert_eq!(config_hash(&body).map_err(|error| error.classify()), Err(Category::Data), "DESIGN [214]: body {body:?}");
}

// --- [HASH_COVERS]

#[rstest]
#[case::entry_point(ContainerCreateBody { entrypoint: Some(vec!["redis-server".to_owned()]), ..small() })]
#[case::terminal(ContainerCreateBody { tty: Some(true), ..small() })]
#[case::user(ContainerCreateBody { user: Some("1001".to_owned()), ..small() })]
#[case::working_folder(ContainerCreateBody { working_dir: Some("/srv/app".to_owned()), ..small() })]
#[case::networking(ContainerCreateBody { networking_config: Some(aliased("zirbana.tools.local", "cache")), ..small() })]
#[case::log_driver(hosted(|host| HostConfig { log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), ..logs() }), ..host }))]
#[case::log_options(hosted(|host| HostConfig { log_config: Some(HostConfigLogConfig { config: Some(labels([("max-size", "10m"), ("max-file", "5"), ("tag", "{{.Name}}")])), ..logs() }), ..host }))]
#[case::extra_host(hosted(|host| HostConfig { extra_hosts: Some(vec!["host.docker.internal:host-gateway".to_owned()]), ..host }))]
#[case::network_mode(hosted(|host| HostConfig { network_mode: Some("zirbana.tools.local".to_owned()), ..host }))]
#[case::privileged(hosted(|host| HostConfig { privileged: Some(true), ..host }))]
#[case::removal_at_stop(hosted(|host| HostConfig { auto_remove: Some(true), ..host }))]
fn hash_covers_every_other_field_docker_fixes_at_create(#[case] changed: ContainerCreateBody) -> Result<(), Failure> {
    // DESIGN [214]: the hash covers exactly what Docker receives, but for the cleared fields, where a field the create body of `wanted` fills is
    // tested through the hashes of the bare and the full container, but for `AutoRemove`, here, and an image and a variable by a property.
    assert_ne!(config_hash(&changed)?, SMALL_HASH, "changed body: {changed:?}");
    Ok(())
}

// Moby's update applies these at API 1.53 and fixes every other resource at create (`daemon/container/container_unix.go:244-335`).
#[rstest]
#[case::cpu_shares("CpuShares", json!(512), json!(0))]
#[case::memory("Memory", json!(67_108_864), json!(0))]
#[case::blkio_weight("BlkioWeight", json!(500), json!(0))]
#[case::cpu_period("CpuPeriod", json!(100_000), json!(0))]
#[case::cpu_quota("CpuQuota", json!(50_000), json!(0))]
#[case::cpu_realtime_period("CpuRealtimePeriod", json!(1_000_000), json!(0))]
#[case::cpu_realtime_runtime("CpuRealtimeRuntime", json!(950_000), json!(0))]
#[case::cpuset_cpus("CpusetCpus", json!("0-1"), json!(""))]
#[case::cpuset_mems("CpusetMems", json!("0"), json!(""))]
#[case::memory_reservation("MemoryReservation", json!(33_554_432), json!(0))]
#[case::memory_swap("MemorySwap", json!(134_217_728), json!(0))]
#[case::nano_cpus("NanoCpus", json!(1_500_000_000), json!(0))]
#[case::pids_limit("PidsLimit", json!(512), json!(0))]
fn resource_docker_updates_in_place_sits_outside_the_hash_and_is_planned_as_an_update_or_a_recreate(#[case] field: &str, #[case] limit: Value, #[case] zero: Value) -> Result<(), Failure> {
    let (search, only) = (named("search")?, |value: &Value| serde_path_to_error::deserialize::<_, HostConfig>(json!({ field: value })));
    let (limited, unset) = (only(&limit)?, only(&zero)?);
    // DESIGN [214] clears each resource Docker updates in place: printf '%s' '{"HostConfig":{}}' | shasum -a 256
    let hash = config_hash(&ContainerCreateBody { host_config: Some(limited.clone()), ..ContainerCreateBody::default() })?;
    assert_eq!(hash, "8cbcb6cc585ff0b34f1fce07d506c3557123fa387d3c61d5b64da63028dfd6e2", "{field} held at {limited:?}");
    let policy = policy(RestartPolicyNameEnum::UNLESS_STOPPED, 0);
    let host = |limits: &HostConfig| Some(HostConfig { restart_policy: Some(policy.clone()), ..limits.clone() });
    let held = |limits: &HostConfig| ContainerInspectResponse { host_config: host(limits), ..holding(&search) };
    let stated = |limits: &HostConfig| [Wanted { body: ContainerCreateBody { host_config: host(limits), ..search.body.clone() }, ..search.clone() }];
    // DESIGN [218]: no update clears a limit no row wants, Docker's zero, empty text, or empty list reads as unset on either side, and a limit held as
    // stated is no change.
    assert_eq!(steps(slice::from_ref(&search), &[held(&limited)], &[listed_network()])?, remade(&search), "{field} held past its zero");
    assert_eq!(steps(slice::from_ref(&search), &[held(&unset)], &[listed_network()])?, kept(), "{field} held at its zero");
    assert_eq!(steps(&stated(&unset), &[held(&HostConfig::default())], &[listed_network()])?, kept(), "{field} stated at its zero, held unset");
    assert_eq!(steps(&stated(&limited), &[held(&limited)], &[listed_network()])?, kept(), "{field} stated and held as {limit}");
    // DESIGN [218] and [392]: a resource a row states and Docker holds otherwise is an update holding it beside the wanted restart policy.
    let update = serde_path_to_error::deserialize::<_, ContainerUpdateBody>(json!({ field: limit, "RestartPolicy": { "Name": "unless-stopped", "MaximumRetryCount": 0 } }))?;
    let want = Steps { wanted: vec![Change::Update { name: SEARCH.to_owned(), body: update }], ..Steps::default() };
    assert_eq!(steps(&stated(&limited), &[held(&HostConfig::default())], &[listed_network()])?, want, "{field} stated as {limit}, held unset");
    Ok(())
}

#[test]
fn memory_an_update_changes_takes_the_swap_its_row_states_beside_it() -> Result<(), Failure> {
    let search = named("search")?;
    let host = |memory: i64, memory_swap: i64| HostConfig {
        memory: Some(memory),
        memory_swap: Some(memory_swap),
        restart_policy: Some(policy(RestartPolicyNameEnum::UNLESS_STOPPED, 0)),
        ..HostConfig::default()
    };
    let stated = Wanted { body: ContainerCreateBody { host_config: Some(host(268_435_456, 268_435_456)), ..search.body.clone() }, ..search.clone() };
    let held = ContainerInspectResponse { host_config: Some(host(134_217_728, 268_435_456)), ..holding(&search) };
    let body =
        ContainerUpdateBody { memory: Some(268_435_456), memory_swap: Some(268_435_456), restart_policy: Some(policy(RestartPolicyNameEnum::UNLESS_STOPPED, 0)), ..ContainerUpdateBody::default() };
    // DESIGN [392]: Docker refuses an update of memory past its swap unless the swap is updated with it, so a swap equal to the held one goes beside.
    assert_eq!(
        steps(&[stated], &[held], &[listed_network()])?,
        Steps { wanted: vec![Change::Update { name: SEARCH.to_owned(), body }], ..Steps::default() },
        "256 MiB of memory and swap wanted, 128 MiB held"
    );
    Ok(())
}

// Docker fixes these at create, and an inspection reports a daemon's defaults for some of them, `Ulimits` of `--default-ulimit` among them, on a
// container created with none (`moby daemon/inspect.go:89-90`).
#[rstest]
#[case::cgroup_parent("CgroupParent", json!("zirbana.slice"))]
#[case::blkio_weight_device("BlkioWeightDevice", json!([{ "Path": "/dev/vda", "Weight": 500 }]))]
// An update of API 1.53 drops the five per-device lists (`moby daemon/server/router/container/container_routes.go:523-529`).
#[case::blkio_device_read_bps("BlkioDeviceReadBps", json!([{ "Path": "/dev/vda", "Rate": 4096 }]))]
#[case::blkio_device_write_bps("BlkioDeviceWriteBps", json!([{ "Path": "/dev/vda", "Rate": 4096 }]))]
#[case::blkio_device_read_iops("BlkioDeviceReadIOps", json!([{ "Path": "/dev/vda", "Rate": 100 }]))]
#[case::blkio_device_write_iops("BlkioDeviceWriteIOps", json!([{ "Path": "/dev/vda", "Rate": 100 }]))]
#[case::devices("Devices", json!([{ "PathOnHost": "/dev/fuse", "PathInContainer": "/dev/fuse", "CgroupPermissions": "rwm" }]))]
#[case::device_cgroup_rules("DeviceCgroupRules", json!(["c 10:229 rwm"]))]
#[case::device_requests("DeviceRequests", json!([{ "Driver": "nvidia", "Count": -1, "Capabilities": [["gpu"]] }]))]
#[case::memory_swappiness("MemorySwappiness", json!(60))]
#[case::oom_kill_disable("OomKillDisable", json!(true))]
#[case::init("Init", json!(true))]
#[case::ulimits("Ulimits", json!([{ "Name": "nofile", "Soft": 1024, "Hard": 2048 }]))]
#[case::cpu_count("CpuCount", json!(2))]
#[case::cpu_percent("CpuPercent", json!(50))]
#[case::io_maximum_iops("IOMaximumIOps", json!(1000))]
#[case::io_maximum_bandwidth("IOMaximumBandwidth", json!(1_048_576))]
fn resource_docker_fixes_at_create_sits_in_the_hash_and_a_held_one_changes_no_plan(#[case] field: &str, #[case] limit: Value) -> Result<(), Failure> {
    let (search, limited) = (named("search")?, serde_path_to_error::deserialize::<_, HostConfig>(json!({ field: limit }))?);
    let hash = config_hash(&ContainerCreateBody { host_config: Some(limited.clone()), ..ContainerCreateBody::default() })?;
    // DESIGN [214]: a resource no update changes reaches the hash, so a row that states one recreates its container.
    assert_ne!(hash, "8cbcb6cc585ff0b34f1fce07d506c3557123fa387d3c61d5b64da63028dfd6e2", "{field} stated as {limit}");
    let held = ContainerInspectResponse { host_config: Some(HostConfig { restart_policy: Some(policy(RestartPolicyNameEnum::UNLESS_STOPPED, 0)), ..limited }), ..holding(&search) };
    // DESIGN [434]: the labels are the record, so a daemon's default an inspection reports recreates nothing.
    assert_eq!(steps(slice::from_ref(&search), &[held], &[listed_network()])?, kept(), "{field} held at {limit} by the daemon's default");
    Ok(())
}

// --- [CREATE_BODY]

#[rstest]
fn bare_container_is_named_labelled_and_kept_by_the_defaults_of_this_product(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    // `BARE_LINUX_HASH` with no `ExtraHosts` on a Mac.
    let (hash, extra_hosts) = match system {
        Os::Macos => ("f414c7b3b05883895eda43d525c0c6f206ef9d1866282b8204512a93a0e50374", None),
        Os::Linux => (BARE_LINUX_HASH, Some(vec!["host.docker.internal:host-gateway".to_owned()])),
    };
    let want = Wanted {
        name: SEARCH.to_owned(),
        body: ContainerCreateBody {
            image: Some("<image>".to_owned()),
            stop_timeout: Some(10),
            labels: Some(labels([("zirbana.project", "tools.local"), ("zirbana.name", "container:search"), ("zirbana.config-hash", hash), ("zirbana.image", DIGEST), ("zirbana.lifetime", "stable")])),
            networking_config: Some(aliased("zirbana.tools.local", "search")),
            host_config: Some(HostConfig {
                restart_policy: Some(policy(RestartPolicyNameEnum::UNLESS_STOPPED, 0)),
                log_config: Some(logs()),
                network_mode: Some("zirbana.tools.local".to_owned()),
                extra_hosts,
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        },
        started: true,
        helper: None,
        uploads: Vec::new(),
        routes: nev![Route::Registry("<image>".to_owned())],
    };
    // DESIGN 08.2 rows 02 and 05, [211] to [214], [217], [220], [256], [377] to [381], [392], [405], and [581]: Docker's `json-file` driver, `unless-stopped`
    // with no count, 10 seconds and the image's signal, the alias Colima gives on a Mac and the engine on Linux, started, no health check and no helper,
    // and no field past these.
    assert_eq!(wanted_of(&golden(include_str!("../fixtures/local-bare/document.json"))?, system, DIGEST, None)?, want, "on {system:?}");
    Ok(())
}

#[test]
fn full_container_reaches_docker_as_it_states() -> Result<(), Failure> {
    // printf '%s' '{"Cmd":["search","--serve"],"Env":["CACHE=off","LOG=warn"],"Healthcheck":{"Interval":30000000000,"Retries":3,' \
    //   '"StartInterval":1000000000,"StartPeriod":30000000000,"Test":["CMD","search","--check"],"Timeout":5000000000},' \
    //   '"HostConfig":{"ExtraHosts":["host.docker.internal:host-gateway"],"LogConfig":LOG,"NetworkMode":"zirbana.tools.local"},' \
    //   '"Image":"<image>","NetworkingConfig":{"EndpointsConfig":{"zirbana.tools.local":{"Aliases":["search"]}}},"StopSignal":"SIGINT","StopTimeout":2}' \
    //   | shasum -a 256, `LOG` as `SMALL_HASH` writes it
    let hash = "1837951700c5d9e378adf65daffb5f436da242135a340d761000be054f77cede";
    let want = Wanted {
        name: SEARCH.to_owned(),
        body: ContainerCreateBody {
            image: Some("<image>".to_owned()),
            cmd: Some(vec!["search".to_owned(), "--serve".to_owned()]),
            env: Some(vec!["CACHE=off".to_owned(), "LOG=warn".to_owned()]),
            healthcheck: Some(check(&["search", "--check"], 30_000_000_000)),
            stop_timeout: Some(2),
            stop_signal: Some("SIGINT".to_owned()),
            labels: Some(labels([("zirbana.project", "tools.local"), ("zirbana.name", "container:search"), ("zirbana.config-hash", hash), ("zirbana.image", DIGEST), ("zirbana.lifetime", "stable")])),
            networking_config: Some(aliased("zirbana.tools.local", "search")),
            host_config: Some(HostConfig {
                restart_policy: Some(policy(RestartPolicyNameEnum::ON_FAILURE, 3)),
                log_config: Some(logs()),
                network_mode: Some("zirbana.tools.local".to_owned()),
                extra_hosts: Some(vec!["host.docker.internal:host-gateway".to_owned()]),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        },
        started: false,
        helper: None,
        uploads: Vec::new(),
        routes: nev![Route::Registry("<image>".to_owned())],
    };
    // DESIGN [377]: a command is Docker's `Cmd` and the image's entrypoint stays; Docker's `KEY=VALUE` in key order by rule [11] of `STANDARD.md`
    // section 02; DESIGN [221]: `CMD`, a start period of `within`, 1 s, 30 s, 5 s, and 3 retries, in nanoseconds; DESIGN [220]: 1500 ms rounded up;
    // DESIGN [378]: `SIG` and the stated name; DESIGN 08.2[02] and [03]: `on-failure:3`; DESIGN [405]: `'manual'` is left stopped.
    assert_eq!(wanted_of(&golden(include_str!("../fixtures/container-full/document.json"))?, Os::Linux, DIGEST, None)?, want, "the full golden document");
    Ok(())
}

#[test]
fn backend_names_each_container_its_project_label_its_network_and_its_plan() -> Result<(), Failure> {
    let shop = wanted_of(&document("shop", r#"{"id":"container:search","image":"<image>"}"#)?, Os::Linux, DIGEST, None)?;
    assert_eq!(shop.name, "zirbana.shop.local.search", "DESIGN [213]");
    assert_eq!(label(&shop.body, "zirbana.project"), Some("shop.local"), "DESIGN [212]");
    assert_eq!(shop.body.networking_config, Some(aliased("zirbana.shop.local", "search")), "DESIGN [213]: its alias on its backend's network");
    assert_eq!(host(&shop.body).network_mode.as_deref(), Some("zirbana.shop.local"), "DESIGN [213]: `NetworkMode` names its backend's network");
    let observed = [holding(&shop), stranger(Some("shop.local"), "zirbana.shop.local.old"), stranger(Some("tools.local"), "zirbana.tools.local.old")];
    let networks = [listed(Some("shop.local"), "zirbana.shop.local"), listed_network()];
    let want =
        Steps { prepared: vec![Change::Remove { name: "zirbana.shop.local.old".to_owned() }], wanted: vec![Change::Unchanged { name: "zirbana.shop.local.search".to_owned() }], ..Steps::default() };
    assert_eq!(planned(&project(&Name::try_new("shop")?), slice::from_ref(&shop), &[], &observed, &networks, &[], &[]), Ok(want), "DESIGN [219]: `shop` plans `shop.local` and leaves `tools.local`");
    Ok(())
}

#[test]
fn digest_of_a_pull_moves_the_image_label_alone() -> Result<(), Failure> {
    let document = golden(include_str!("../fixtures/local-bare/document.json"))?;
    let (pulled, moved) = (wanted_of(&document, Os::Linux, DIGEST, None)?, wanted_of(&document, Os::Linux, MOVED, None)?);
    let labels = iter::chain(pulled.body.labels.clone().unwrap_or_default(), [("zirbana.image".to_owned(), MOVED.to_owned())]).collect();
    // DESIGN [214] and [217]: the digest as pulled sits in its label, and the create body holds the image as its row writes it, every field unchanged.
    assert_eq!(moved, Wanted { body: ContainerCreateBody { labels: Some(labels), ..pulled.body.clone() }, ..pulled }, "pulled at {DIGEST}, then at {MOVED}");
    Ok(())
}

#[rstest]
#[case::always_by_default("")]
#[case::always_started_by_hand(r#","keep":{"start":"manual","restart":"always"}"#)]
#[case::expiring_renewed_by_activity(r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#)]
#[case::never(r#","keep":{"start":"manual","restart":"never"}"#, RestartPolicyNameEnum::NO)]
#[case::on_failure_unlimited_by_default(r#","keep":{"start":"manual","restart":"on-failure"}"#, RestartPolicyNameEnum::ON_FAILURE)]
#[case::on_failure_once(r#","keep":{"start":"manual","restart":"on-failure","attempts":1}"#, RestartPolicyNameEnum::ON_FAILURE, 1)]
#[case::on_failure_thrice(r#","keep":{"start":"manual","restart":"on-failure","attempts":3}"#, RestartPolicyNameEnum::ON_FAILURE, 3)]
#[case::on_failure_at_the_largest_count(r#","keep":{"start":"manual","restart":"on-failure","attempts":4294967295}"#, RestartPolicyNameEnum::ON_FAILURE, 4_294_967_295)]
fn restart_and_attempts_reach_docker_as_its_restart_policy_and_leave_the_config_hash(
    #[case] fields: &str,
    #[case(default(RestartPolicyNameEnum::UNLESS_STOPPED))] name: RestartPolicyNameEnum,
    #[case(default)] retries: i64,
) -> Result<(), Failure> {
    let body = search(fields, Os::Linux)?.body;
    // DESIGN 08.2[02] and [03] and [392]: `no`, `on-failure`, `unless-stopped`, and `on-failure:N` alone, N up to the largest count a document holds,
    // and a count of 0 stated outside a count, as Docker reports it; DESIGN [214] and [218]: Docker changes a restart policy in place, and a
    // lifetime and its renewal sit in labels the hash clears.
    assert_eq!((host(&body).restart_policy, label(&body, "zirbana.config-hash")), (Some(policy(name, retries)), Some(BARE_LINUX_HASH)), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::stable_by_default("", "stable")]
#[case::expiring(r#","lifetime":{"expiring":{"time":"2d"}}"#, "expiring")]
#[case::expiring_renewed_by_activity(r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#, "expiring", "activity")]
#[case::ephemeral(r#","lifetime":"ephemeral""#, "ephemeral")]
fn every_container_carries_its_lifetime_and_a_stated_renewal_as_labels(#[case] fields: &str, #[case] lifetime: &str, #[case(opt)] renew: Option<&str>) -> Result<(), Failure> {
    let wanted = search(fields, Os::Linux)?;
    assert_eq!(label(&wanted.body, "zirbana.lifetime"), Some(lifetime), "DESIGN [380]: the lifetime's word, fields: {fields}");
    assert_eq!(label(&wanted.body, "zirbana.renew"), renew, "DESIGN [212] and [380]: fields: {fields}");
    Ok(())
}

#[test]
fn ephemeral_container_is_removed_at_its_stop_and_never_restarted() -> Result<(), Failure> {
    let host = host(&search(r#","lifetime":"ephemeral""#, Os::Linux)?.body);
    assert_eq!(host.auto_remove, Some(true), "DESIGN 11: Docker's `AutoRemove`");
    assert_eq!(host.restart_policy, Some(policy(RestartPolicyNameEnum::NO, 0)), "DESIGN [112], 08.2[02], and [392]: `'never'` is `no`, the one policy `AutoRemove` admits");
    Ok(())
}

#[rstest]
#[case::left_out("", 10)]
#[case::one_nanosecond(r#","keep":{"stop":{"within":"1ns"}}"#, 1)]
#[case::just_under_a_second(r#","keep":{"stop":{"within":"999ms"}}"#, 1)]
#[case::one_second(r#","keep":{"stop":{"within":"1s"}}"#, 1)]
#[case::a_nanosecond_past_a_second(r#","keep":{"stop":{"within":"1s 1ns"}}"#, 2)]
#[case::one_day_of_24_hours(r#","keep":{"stop":{"within":"1d"}}"#, 86_400)]
#[case::a_nanosecond_past_a_day(r#","keep":{"stop":{"within":"1d 1ns"}}"#, 86_401)]
fn stop_time_reaches_docker_rounded_up_to_whole_seconds(#[case] fields: &str, #[case] seconds: i64) -> Result<(), Failure> {
    // DESIGN [220], a day counting 24 hours, with 10 seconds where `within` is left out (DESIGN 08.2[05]).
    assert_eq!(search(fields, Os::Linux)?.body.stop_timeout, Some(seconds), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::hup("HUP", "SIGHUP")]
#[case::int("INT", "SIGINT")]
#[case::quit("QUIT", "SIGQUIT")]
#[case::kill("KILL", "SIGKILL")]
#[case::usr1("USR1", "SIGUSR1")]
#[case::usr2("USR2", "SIGUSR2")]
#[case::term("TERM", "SIGTERM")]
#[case::winch("WINCH", "SIGWINCH")]
fn stated_stop_signal_reaches_docker_as_sig_and_its_name(#[case] stated: &str, #[case] docker: &str) -> Result<(), Failure> {
    let wanted = search(&format!(r#","keep":{{"stop":{{"signal":"{stated}"}}}}"#), Os::Linux)?;
    // DESIGN [378]: written only where `keep` states one, so a stated `TERM` is written where none states nothing.
    assert_eq!(wanted.body.stop_signal.as_deref(), Some(docker), "stated signal {stated}");
    Ok(())
}

#[rstest]
#[case::within_left_out(r#","keep":{"ready":{"exec":["true"]}}"#, 60_000_000_000)]
#[case::part_of_a_second(r#","keep":{"ready":{"exec":["true"],"within":"1500ms"}}"#, 1_500_000_000)]
// 2^53 − 1 ns is 9007199 s and 254740991 ns, and 9007199 s is 104 days, 5 hours, 59 minutes, and 59 seconds.
#[case::two_to_the_fifty_third_less_one_nanosecond(r#","keep":{"ready":{"exec":["true"],"within":"104d 5h 59m 59s 254ms 740us 991ns"}}"#, 9_007_199_254_740_991)]
fn exec_probe_is_a_health_check_whose_start_period_is_its_time(#[case] fields: &str, #[case] start_period: i64) -> Result<(), Failure> {
    // DESIGN [221], 60 seconds where `within` is left out (DESIGN [222]), and a body the hash takes up to 2^53 − 1 (DESIGN [359]).
    assert_eq!(search(fields, Os::Linux)?.body.healthcheck, Some(check(&["true"], start_period)), "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::tcp(r#","keep":{"ready":{"tcp":8080}}"#)]
#[case::http(r#","keep":{"ready":{"http":":8080/health"}}"#)]
fn probe_through_the_helper_states_no_health_check(#[case] fields: &str) -> Result<(), Failure> {
    // DESIGN [381] and [223]: the helper probes `{ tcp }` and `{ http }`, which `probe.rs` tests through `Wanted` whole, and the image's own check runs
    // as its author wrote it.
    assert_eq!(search(fields, Os::Linux)?.body.healthcheck, None, "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::tools("tools")]
#[case::shop("shop")]
fn network_of_local_is_a_bridge_labelled_by_its_project_alone(#[case] backend: Name) {
    // DESIGN [213] and [216]: named for its project, a bridge, the project label and no other, and no field past these.
    assert_eq!(network(&project(&backend)), bridge(backend.as_ref()), "backend {backend}");
}

// --- [PLAN]

#[test]
fn container_docker_lacks_is_created() -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    assert_eq!(steps(slice::from_ref(&search), &[], &[listed_network()])?, created(&search), "DESIGN [217] and [218]: a wanted container with no observed one, and the image it runs");
    Ok(())
}

#[rstest]
#[case::as_sent("", identity)]
#[case::named_with_no_slash("", |held| ContainerInspectResponse { name: Some(SEARCH.to_owned()), ..held })]
#[case::renewed_by_traffic(r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#, identity)]
// DESIGN [434]: the labels are the record, so an image, a command, and a label of another writer an inspection reports decide nothing.
#[case::inspected_past_its_labels("", |held| {
    let held = relabelled(held, "com.example.owner", "ops");
    ContainerInspectResponse { config: held.config.map(|config| ContainerConfig { image: Some("<other>".to_owned()), cmd: Some(vec!["other".to_owned()]), ..config }), ..held }
})]
fn container_docker_holds_as_wanted_is_left_as_it_is(#[case] fields: &str, #[case] observed: fn(ContainerInspectResponse) -> ContainerInspectResponse) -> Result<(), Failure> {
    let search = search(fields, Os::Linux)?;
    let held = observed(holding(&search));
    // DESIGN [218]: hash, image, lifetime, renewal, time, restart policy, and resources all equal; a name may hold Docker's `/` or not.
    assert_eq!(steps(slice::from_ref(&search), slice::from_ref(&held), &[listed_network()])?, kept(), "fields: {fields}, held: {held:?}");
    Ok(())
}

#[rstest]
#[case::always_where_unless_stopped_is_wanted("", Some(restarting(RestartPolicyNameEnum::ALWAYS, 0)))]
#[case::no_where_unless_stopped_is_wanted("", Some(restarting(RestartPolicyNameEnum::NO, 0)))]
#[case::none_where_unless_stopped_is_wanted("", Some(HostConfig::default()))]
#[case::no_host_config_where_unless_stopped_is_wanted("", None)]
#[case::fewer_retries_than_wanted(r#","keep":{"start":"manual","restart":"on-failure","attempts":3}"#, Some(restarting(RestartPolicyNameEnum::ON_FAILURE, 1)), RestartPolicyNameEnum::ON_FAILURE, 3)]
#[case::unlimited_where_a_count_is_wanted(
    r#","keep":{"start":"manual","restart":"on-failure","attempts":3}"#,
    Some(restarting(RestartPolicyNameEnum::ON_FAILURE, 0)),
    RestartPolicyNameEnum::ON_FAILURE,
    3
)]
fn container_whose_restart_policy_differs_is_updated_in_place(
    #[case] fields: &str,
    #[case] observed: Option<HostConfig>,
    #[case(default(RestartPolicyNameEnum::UNLESS_STOPPED))] name: RestartPolicyNameEnum,
    #[case(default)] retries: i64,
) -> Result<(), Failure> {
    let search = search(fields, Os::Linux)?;
    let held = ContainerInspectResponse { host_config: observed.clone(), ..holding(&search) };
    let update = Change::Update { name: SEARCH.to_owned(), body: ContainerUpdateBody { restart_policy: Some(policy(name, retries)), ..ContainerUpdateBody::default() } };
    // DESIGN [218] and [392]: the update sends the wanted policy, its count 0 outside `on-failure`, and no resource where none is wanted.
    assert_eq!(steps(slice::from_ref(&search), &[held], &[listed_network()])?, Steps { wanted: vec![update], ..Steps::default() }, "fields: {fields}, observed: {observed:?}");
    Ok(())
}

#[rstest]
#[case::config_hash("", |held| relabelled(held, "zirbana.config-hash", "0000000000000000000000000000000000000000000000000000000000000000"))]
#[case::image_digest("", |held| relabelled(held, "zirbana.image", MOVED))]
#[case::lifetime("", |held| relabelled(held, "zirbana.lifetime", "expiring"))]
#[case::renewal_where_none_is_wanted("", |held| relabelled(held, "zirbana.renew", "activity"))]
#[case::config_hash_label_absent("", |held| unlabelled(held, "zirbana.config-hash"))]
#[case::image_label_absent("", |held| unlabelled(held, "zirbana.image"))]
#[case::lifetime_label_absent("", |held| unlabelled(held, "zirbana.lifetime"))]
#[case::renewal_label_absent(r#","lifetime":{"expiring":{"time":"2d","renew":"activity"}}"#, |held| unlabelled(held, "zirbana.renew"))]
#[case::config_hash_beside_a_restart_policy("", |held| {
    let held = relabelled(held, "zirbana.config-hash", "0000000000000000000000000000000000000000000000000000000000000000");
    ContainerInspectResponse { host_config: Some(restarting(RestartPolicyNameEnum::NO, 0)), ..held }
})]
fn container_whose_labels_differ_is_created_again(#[case] fields: &str, #[case] observed: fn(ContainerInspectResponse) -> ContainerInspectResponse) -> Result<(), Failure> {
    let search = search(fields, Os::Linux)?;
    let held = observed(holding(&search));
    let want = remade(&search);
    // DESIGN [218] and 07.1: an absent label differs from every wanted one, a recreate takes the restart policy with every other field, and runs after its pull.
    assert_eq!(steps(slice::from_ref(&search), slice::from_ref(&held), &[listed_network()])?, want, "fields: {fields}, held: {held:?}");
    Ok(())
}

#[rstest]
#[case::named_as_a_row("zirbana.tools.local.old")]
#[case::left_by_an_interrupted_recreate("a1b2c3d4e5f6_zirbana.tools.local.old")]
#[case::named_outside_its_project("old")]
fn labelled_container_of_its_own_project_no_row_wants_is_removed(#[case] name: &str) -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let want = Steps { prepared: vec![Change::Remove { name: name.to_owned() }], ..kept() };
    // DESIGN 07.1, [213], and [219]: an orphan is found by its project label, whatever Docker names it, and removed in the step before any create.
    assert_eq!(steps(slice::from_ref(&search), &[holding(&search), stranger(Some("tools.local"), name)], &[listed_network()])?, want, "`container:old` named {name}");
    Ok(())
}

#[rstest]
#[case::another_backend(Some("shop.local"))]
#[case::another_environment_of_its_backend(Some("tools.staging"))]
#[case::a_project_its_own_begins(Some("tools.local.extra"))]
#[case::a_project_ending_in_its_own(Some("my-tools.local"))]
#[case::a_sandbox(Some("sandbox"))]
#[case::an_empty_project(Some(""))]
#[case::no_label(None)]
fn container_outside_its_own_project_is_never_planned(#[case] project: Option<&str>) -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let observed = [holding(&search), stranger(project, "zirbana.tools.local.old")];
    // DESIGN [212] and [219]: a project is its label's whole value, never a name's prefix, and one with no dot never equals a backend's.
    assert_eq!(steps(slice::from_ref(&search), &observed, &[listed_network()])?, kept(), "project {project:?}");
    Ok(())
}

#[test]
fn container_of_another_project_under_a_wanted_name_is_never_kept() -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let held = relabelled(holding(&search), "zirbana.project", "shop.local");
    // DESIGN [219] and [435]: a held container is its project's by its label alone, so one another project labels is neither kept nor changed.
    assert_eq!(steps(slice::from_ref(&search), &[held], &[listed_network()])?, created(&search), "`search` labelled `shop.local`");
    Ok(())
}

#[test]
fn every_container_of_its_project_is_removed_when_no_row_is_left() -> Result<(), Failure> {
    let (search, cache) = (named("search")?, named("cache")?);
    let removed = vec![Change::Remove { name: "zirbana.tools.local.cache".to_owned() }, Change::Remove { name: SEARCH.to_owned() }];
    let want = Steps { prepared: removed, cleared: vec![Change::RemoveNetwork { name: "zirbana.tools.local".to_owned() }], ..Steps::default() };
    // DESIGN [219] and [380]: a merge that deletes every row ends every container of its project, and its network once none is attached to it.
    assert_eq!(steps(&[], &[holding(&search), holding(&cache)], &[listed_network()])?, want, "two held containers and no row");
    Ok(())
}

#[test]
fn backend_with_no_row_and_nothing_held_plans_nothing() -> Result<(), Failure> {
    // DESIGN [380]: a network is wanted while one wanted container joins it, so an empty backend leaves nothing in Docker.
    assert_eq!(steps(&[], &[], &[])?, Steps::default(), "no row and nothing held");
    Ok(())
}

#[test]
fn each_container_is_planned_on_its_own() -> Result<(), Failure> {
    let (search, cache, index) = (named("search")?, named("cache")?, named("index")?);
    let observed =
        [holding(&search), relabelled(holding(&index), "zirbana.image", MOVED), stranger(Some("tools.local"), "zirbana.tools.local.old"), stranger(Some("shop.local"), "zirbana.tools.local.foreign")];
    let want = Steps {
        prepared: vec![pull(), Change::Remove { name: "zirbana.tools.local.old".to_owned() }],
        wanted: vec![Change::Create(cache.clone()), Change::Recreate(index.clone()), Change::Unchanged { name: SEARCH.to_owned() }],
        ..Steps::default()
    };
    // DESIGN [218] and [219]: one held as wanted, one missing, one pulled at another digest, an orphan, and another project's container, with one pull
    // for the image both created ones run.
    assert_eq!(steps(&[search, cache, index], &observed, &[listed_network()])?, want, "four kinds of change and one container left alone");
    Ok(())
}

// --- [STEPS]

#[test]
fn network_and_image_come_before_the_first_container_of_a_project() -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let want = Steps { prepared: vec![pull(), Change::CreateNetwork(bridge("tools"))], wanted: vec![Change::Create(search.clone())], ..Steps::default() };
    // DESIGN [213] and [380]: a create names the network its body joins, and runs the image its label names, so both exist before it.
    assert_eq!(steps(slice::from_ref(&search), &[], &[])?, want, "one wanted container, and Docker holding nothing");
    Ok(())
}

#[rstest]
#[case::its_own_under_another_name(vec![listed_network(), listed(Some("tools.local"), "zirbana.tools.local.old")], _, &["zirbana.tools.local.old"])]
// A network of the project under another name stands in for none, so the one its containers join is created as the other is removed.
#[case::its_own_under_another_name_alone(vec![listed(Some("tools.local"), "zirbana.tools.local.old")], vec![Change::CreateNetwork(bridge("tools"))], &["zirbana.tools.local.old"])]
#[case::another_backend(vec![listed_network(), listed(Some("shop.local"), "zirbana.shop.local")])]
#[case::a_project_its_own_begins(vec![listed_network(), listed(Some("tools.local.extra"), "zirbana.tools.local.extra")])]
#[case::no_label(vec![listed_network(), listed(None, "zirbana.tools.local.old")])]
fn network_of_its_own_project_no_container_joins_is_removed_after_every_container_and_no_other_is_planned(
    #[case] networks: Vec<Network>,
    #[case(default)] first: Vec<Change>,
    #[case(default)] removed: &[&str],
) -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let last = removed.iter().map(|name| Change::RemoveNetwork { name: (*name).to_owned() }).collect();
    // DESIGN [216], [219], and [380]: a network belongs to the project its label names whole, the one network a project wants is named for it, and
    // Docker refuses to remove one a container still joins.
    assert_eq!(steps(slice::from_ref(&search), &[holding(&search)], &networks)?, Steps { prepared: first, cleared: last, ..kept() }, "networks {networks:?}");
    Ok(())
}

#[test]
fn each_image_and_digest_a_create_runs_takes_one_pull_and_an_update_takes_none() -> Result<(), Failure> {
    let at =
        |name: &str, image: &str, digest: &str| -> Result<Wanted, Failure> { wanted_of(&document("tools", &format!(r#"{{"id":"container:{name}","image":"{image}"}}"#))?, Os::Linux, digest, None) };
    let (search, queue, jobs, index) = (at("search", "<image>", DIGEST)?, at("queue", "<image>", MOVED)?, at("jobs", "<other>", DIGEST)?, at("index", "<other>", MOVED)?);
    let held = ContainerInspectResponse { host_config: Some(HostConfig::default()), ..holding(&index) };
    let update = Change::Update {
        name: "zirbana.tools.local.index".to_owned(),
        body: ContainerUpdateBody { restart_policy: Some(policy(RestartPolicyNameEnum::UNLESS_STOPPED, 0)), ..ContainerUpdateBody::default() },
    };
    let pulls = [("<image>", DIGEST), ("<image>", MOVED), ("<other>", DIGEST)].map(|(image, digest)| pulled(image, digest));
    let want = Steps { prepared: sorted(pulls.into()), wanted: sorted(vec![Change::Create(jobs.clone()), Change::Create(queue.clone()), Change::Create(search.clone()), update]), ..Steps::default() };
    // DESIGN [217]: one pull per image and digest a create runs, one image at two digests and two images at one digest among them, and none for
    // `<other>` at `MOVED`, which a container updated in place runs; `each_container_is_planned_on_its_own` holds two creates of one image and digest.
    assert_eq!(steps(&vec![search, queue, jobs, index].into_boxed_slice(), &[held], &[listed_network()])?, want, "three creates over three images and digests, and one update");
    Ok(())
}

#[rstest]
#[case::labels_absent(None)]
#[case::no_label(Some(HashMap::new()))]
#[case::another_project(Some(labels([("zirbana.project", "shop.local"), ("zirbana.name", "container:search")])))]
#[case::a_project_its_own_begins(Some(labels([("zirbana.project", "tools.local.extra")])))]
#[case::its_name_label_alone(Some(labels([("zirbana.name", "container:search")])))]
fn wanted_name_a_container_outside_its_project_holds_fails_the_plan_naming_that_container(#[case] labelled: Option<HashMap<String, String>>) -> Result<(), Failure> {
    let wanted = [named("search")?, named("cache")?];
    let id = "48468e13a0b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7";
    let listed = [summary(&[SEARCH], id, labelled.clone()), summary(&["zirbana.tools.local.other"], "77aa", Some(HashMap::new()))];
    let refused = planned(&project(&Name::try_new("tools")?), &wanted, &[], &[], &[], &listed, &[]);
    // DESIGN [435]: a name held outside the project is refused before any change, naming its holder, and a held name no row wants is left as it is.
    assert_eq!(refused, Err(nev![HeldError { name: SEARCH.to_owned(), holder: Holder::Container(Some("48468e13a0b1".to_owned())) }]), "`search` held by a container labelled {labelled:?}");
    Ok(())
}

#[test]
fn every_wanted_name_held_outside_its_project_is_named_whichever_name_of_its_holder_it_is() -> Result<(), Failure> {
    let wanted = [named("search")?, named("cache")?, named("index")?];
    let listed = [
        // A container lists each name it answers to, and the wanted one need not be its first.
        summary(&["zirbana.tools.local.link", SEARCH], "ab23456789abcdef", None),
        summary(&["zirbana.tools.local.cache"], "bc3456789abcdef0", Some(labels([("zirbana.project", "shop.local")]))),
        // A name that begins with a wanted one is another name.
        summary(&["zirbana.tools.local.indexer"], "cd3456789abcdef0", None),
    ];
    let want = nev![
        HeldError { name: SEARCH.to_owned(), holder: Holder::Container(Some("ab23456789ab".to_owned())) },
        HeldError { name: "zirbana.tools.local.cache".to_owned(), holder: Holder::Container(Some("bc3456789abc".to_owned())) }
    ];
    let refused = planned(&project(&Name::try_new("tools")?), &wanted, &[], &[], &[], &listed, &[]);
    // DESIGN [435]: every held wanted name is refused in one plan, in the order of its rows, each naming its holder and what a person does.
    assert_eq!(refused, Err(want), "`search` and `cache` held, `indexer` listed");
    let words = "the name `zirbana.tools.local.search` is held by the container `ab23456789ab`, which the engine did not make: remove or rename it, and run again";
    assert_eq!(refused.err().map(|held| held.first().to_string()).as_deref(), Some(words), "DESIGN [435]: the name, its holder, and what a person does");
    Ok(())
}

#[test]
fn wanted_name_held_by_an_object_docker_gives_no_id_still_fails_the_plan() -> Result<(), Failure> {
    let listed = [ContainerSummary { names: Some(vec![format!("/{SEARCH}")]), ..ContainerSummary::default() }];
    let network = Network { labels: None, ..listed_network() };
    let refused = planned(&project(&Name::try_new("tools")?), &[named("search")?], &[], &[], &[network], &listed, &[]);
    let want = nev![HeldError { name: SEARCH.to_owned(), holder: Holder::Container(None) }, HeldError { name: "zirbana.tools.local".to_owned(), holder: Holder::Network(None) }];
    // DESIGN [435] and [478]: a held name fails the plan whatever its holder's answer lacks, so no apply meets Docker's 409.
    assert_eq!(refused, Err(want), "`search` and the network held by objects with no id");
    let words = "the name `zirbana.tools.local.search` is held by a container Docker gives no id, which the engine did not make: remove or rename it, and run again";
    assert_eq!(refused.err().map(|held| held.first().to_string()).as_deref(), Some(words), "DESIGN [435]: the name and what a person does");
    Ok(())
}

#[rstest]
#[case::no_label(Some(HashMap::new()))]
#[case::labels_absent(None)]
#[case::another_project(Some(labels([("zirbana.project", "shop.local")])))]
fn network_name_a_network_outside_its_project_holds_fails_the_plan_where_a_container_joins_it(#[case] labelled: Option<HashMap<String, String>>) -> Result<(), Failure> {
    let held = Network { id: Some("abcdef0123456789abcdef".to_owned()), labels: labelled.clone(), ..listed(None, "zirbana.tools.local") };
    let backend = Name::try_new("tools")?;
    // DESIGN [435]: Docker refuses a create of a held network name with 409 from API 1.44 (moby `daemon/libnetwork/controller.go:510-518`), so a
    // plan refuses it before an apply removes any orphan, and a backend with no row wants no network.
    let want = nev![HeldError { name: "zirbana.tools.local".to_owned(), holder: Holder::Network(Some("abcdef012345".to_owned())) }];
    assert_eq!(planned(&project(&backend), &[named("search")?], &[], &[], slice::from_ref(&held), &[], &[]), Err(want), "network labelled {labelled:?}");
    assert_eq!(planned(&project(&backend), &[], &[], &[], &[held], &[], &[]), Ok(Steps::default()), "network labelled {labelled:?}, and no row");
    Ok(())
}

#[test]
fn wanted_name_its_own_project_holds_is_planned_from_what_is_observed() -> Result<(), Failure> {
    let search = search("", Os::Linux)?;
    let held = holding(&search);
    let listed = [summary(&[SEARCH], "id-zirbana.tools.local.search", held.config.clone().and_then(|config| config.labels))];
    // DESIGN [435]: the container the engine made under its project's label holds its own name.
    assert_eq!(planned(&project(&Name::try_new("tools")?), slice::from_ref(&search), &[], &[held], &[listed_network()], &listed, &[]), Ok(kept()), "`search` held as wanted");
    Ok(())
}

#[rstest]
#[case::http_started(r#","keep":{"ready":{"http":":8080/health"}}"#, |_| vec![], created, true)]
#[case::tcp_started(r#","keep":{"ready":{"tcp":8080}}"#, |_| vec![], created, true)]
// A recreate creates the container again, and one left as it is starts no helper (DESIGN [400]).
#[case::tcp_recreated(r#","keep":{"ready":{"tcp":8080}}"#, |held| vec![relabelled(held, "zirbana.image", MOVED)], remade, true)]
#[case::tcp_unchanged(r#","keep":{"ready":{"tcp":8080}}"#, |held| vec![held], |_: &_| kept(), false)]
// No helper runs for a container `apply` leaves stopped (DESIGN [405]).
#[case::tcp_manual(r#","keep":{"start":"manual","ready":{"tcp":8080}}"#, |_| vec![], created, false)]
#[case::exec_started(r#","keep":{"ready":{"exec":["true"]}}"#, |_| vec![], created, false)]
fn create_of_a_container_its_helper_probes_pulls_the_helper_at_its_pin(
    #[case] fields: &str,
    #[case] observed: fn(ContainerInspectResponse) -> Vec<ContainerInspectResponse>,
    #[case] planned: fn(&Wanted) -> Steps,
    #[case] helped: bool,
) -> Result<(), Failure> {
    let search = search(fields, Os::Linux)?;
    let pin = pulled(PIN, PIN.rsplit_once('@').map_or(PIN, |(_, digest)| digest));
    let Steps { prepared, wanted, pooled, cleared } = planned(&search);
    let want = Steps { prepared: sorted(iter::chain(prepared, helped.then_some(pin)).collect()), wanted, pooled, cleared };
    // DESIGN [400] and [223]: each change `apply` makes is one `plan` names, the image of the helper by its pin's digest among them.
    assert_eq!(steps(slice::from_ref(&search), &observed(holding(&search)), &[listed_network()])?, want, "fields: {fields}");
    Ok(())
}

#[rstest]
#[case::boot_by_default("", true)]
#[case::expiring(r#","lifetime":{"expiring":{"time":"2d"}}"#, true)]
#[case::manual(r#","keep":{"start":"manual","restart":"always"}"#, false)]
#[case::ephemeral(r#","lifetime":"ephemeral""#, false)]
fn container_starts_once_created_where_its_start_is_boot(#[case] fields: &str, #[case] started: bool) -> Result<(), Failure> {
    // DESIGN [405] and [406]: `'manual'` is created and left stopped, an ephemeral container among them by its default, and an expiring one boots.
    assert_eq!(search(fields, Os::Linux)?.started, started, "fields: {fields}");
    Ok(())
}

// --- [DEADLINE]

#[rstest]
#[case::two_days_ahead(EXPIRING, NOV_26, "2026-11-26T10:00:00Z")]
#[case::at_a_year_start(EXPIRING, NEW_YEAR, "2027-01-01T00:00:00Z")]
#[case::renewed_by_activity(r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"2d","renew":"activity"}}}"#, NOV_26, "2026-11-26T10:00:00Z")]
fn expiring_container_carries_its_deadline_as_an_rfc3339_label_in_utc(#[case] stated: &str, #[case] deadline: Timestamp, #[case] want: &str) -> Result<(), Failure> {
    assert_eq!(label(&dated(stated, Some(deadline))?.body, "zirbana.deadline"), Some(want), "DESIGN [212], [226]: container {stated}, deadline {}", deadline.as_second());
    Ok(())
}

#[rstest]
#[case::renewed_by_activity(r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"1h 30m","renew":"activity"}}}"#, Some("1h 30m"))]
// Nothing reads the time of a container no traffic renews, so no label holds it (DESIGN [212]).
#[case::not_renewed(r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"1h 30m"}}}"#, None)]
fn renewed_container_carries_its_time_as_a_label(#[case] stated: &str, #[case] want: Option<&str>) -> Result<(), Failure> {
    let wanted = dated(stated, Some(NOV_26))?;
    assert_eq!(label(&wanted.body, "zirbana.time"), want, "DESIGN [212]: container {stated}");
    Ok(())
}

#[test]
fn deadline_sits_in_a_label_outside_the_create_body_and_its_config_hash() -> Result<(), Failure> {
    let (first, second) = (dated(EXPIRING, Some(NOV_26))?, dated(EXPIRING, Some(NEW_YEAR))?);
    // DESIGN [214]: labels sit outside the hash, so the deadline changes neither the body Docker fixes nor its hash, the bare body's.
    assert_eq!([&first, &second].map(|wanted| label(&wanted.body, "zirbana.config-hash")), [Some(BARE_LINUX_HASH); 2], "DESIGN [214]");
    assert_eq!(ContainerCreateBody { labels: None, ..first.body }, ContainerCreateBody { labels: None, ..second.body }, "DESIGN [214]: every field but labels");
    Ok(())
}

#[test]
fn held_container_whose_deadline_label_alone_differs_is_left_as_it_is() -> Result<(), Failure> {
    let (held, wanted) = (holding(&dated(EXPIRING, Some(NOV_26))?), dated(EXPIRING, Some(NEW_YEAR))?);
    // DESIGN [218], 07.1: a recreate follows the config-hash, image, lifetime, renew, and time labels alone.
    assert_eq!(steps(&[wanted], &[held], &[listed_network()])?, kept(), "DESIGN [218]");
    Ok(())
}

#[rstest]
// DESIGN [212], 07.1: a changed time changes the label the plan compares where `renew` is stated, so its deadline stays in force by a recreate.
#[case::renewed_by_activity(r#","renew":"activity""#, remade)]
// The first deadline is all a time decides where no traffic renews (DESIGN [226]).
#[case::not_renewed("", |_: &_| kept())]
fn held_container_whose_time_changed_is_recreated_where_renew_is_stated(#[case] renew: &str, #[case] planned: fn(&Wanted) -> Steps) -> Result<(), Failure> {
    let stated = |time: &str| format!(r#"{{"id":"container:search","image":"<image>","lifetime":{{"expiring":{{"time":"{time}"{renew}}}}}}}"#);
    let held = holding(&dated(&stated("1d"), Some(NOV_26))?);
    let deadline = carried_of(&stated("2d"), slice::from_ref(&held), "2026-11-25T12:00:00Z".parse()?)?;
    assert_eq!(deadline, Some(NOV_26), "DESIGN [226]: the held deadline carried, renew `{renew}`");
    let wanted = dated(&stated("2d"), deadline)?;
    assert_eq!(steps(slice::from_ref(&wanted), &[held], &[listed_network()])?, planned(&wanted), "time 1d held, 2d wanted, renew `{renew}`");
    Ok(())
}

#[rstest]
// The first deadline is the instant of the create plus the stated time, in UTC (DESIGN [226]).
#[case::created_two_days_ahead(EXPIRING, vec![], "2026-11-24T10:00:00Z", "2026-11-26T10:00:00Z")]
#[case::created_an_hour_and_a_half_ahead(
    r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"1h 30m"}}}"#,
    vec![],
    "2026-11-24T10:00:00Z",
    "2026-11-24T11:30:00Z"
)]
// A recreate carries the deadline then in force, earlier or later than a fresh one would be (DESIGN [226]).
#[case::held_deadline_earlier_than_a_fresh_one(
    EXPIRING,
    vec![held(SEARCH, [("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-25T08:00:00Z")])],
    "2026-11-24T20:00:00Z",
    "2026-11-25T08:00:00Z"
)]
#[case::held_deadline_later_than_a_fresh_one(
    r#"{"id":"container:search","image":"<image>","lifetime":{"expiring":{"time":"1h"}}}"#,
    vec![held(SEARCH, [("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-30T00:00:00Z")])],
    "2026-11-24T20:00:00Z",
    "2026-11-30T00:00:00Z"
)]
// A held container is the one of its name, and another's deadline is not carried.
#[case::held_container_of_another_name(
    EXPIRING,
    vec![held("zirbana.tools.local.other", [("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-25T08:00:00Z")])],
    "2026-11-24T10:00:00Z",
    "2026-11-26T10:00:00Z"
)]
#[case::held_container_of_another_backend(
    EXPIRING,
    vec![held("zirbana.shop.local.search", [("zirbana.lifetime", "expiring"), ("zirbana.deadline", "2026-11-25T08:00:00Z")])],
    "2026-11-24T10:00:00Z",
    "2026-11-26T10:00:00Z"
)]
// A held container made expiring from stable carries no deadline, so its recreate starts an expiring life (DESIGN [432]).
#[case::held_container_that_was_stable(EXPIRING, vec![held(SEARCH, [("zirbana.lifetime", "stable")])], "2026-11-24T10:00:00Z", "2026-11-26T10:00:00Z")]
#[case::held_deadline_unreadable(EXPIRING, vec![held(SEARCH, [("zirbana.lifetime", "expiring"), ("zirbana.deadline", "soon")])], "2026-11-24T10:00:00Z", "2026-11-26T10:00:00Z")]
// DESIGN [212]: a deadline applies to an expiring container alone, whatever a held one carries.
#[case::stable(r#"{"id":"container:search","image":"<image>"}"#, vec![held(SEARCH, [("zirbana.deadline", "2026-11-25T08:00:00Z")])], "2026-11-24T10:00:00Z")]
#[case::ephemeral(r#"{"id":"container:search","image":"<image>","lifetime":"ephemeral"}"#, vec![], "2026-11-24T10:00:00Z")]
fn deadline_a_container_carries_is_its_held_label_or_its_creation_plus_its_time(
    #[case] stated: &str,
    #[case] observed: Vec<ContainerInspectResponse>,
    #[case] now: Timestamp,
    #[case(opt)] want: Option<Timestamp>,
) -> Result<(), Failure> {
    assert_eq!(carried_of(stated, &observed, now)?, want, "container {stated}, now {now}, observed {observed:?}");
    Ok(())
}

#[test]
fn deadline_past_the_last_instant_fails() -> Result<(), Failure> {
    let now = Timestamp::MAX.checked_sub(1.hour())?;
    let refused = carried(&Name::try_new("tools")?, &resolved_of(&document("tools", EXPIRING)?, Os::Linux)?, &[], now);
    assert!(refused.as_ref().is_err_and(jiff::Error::is_range), "DESIGN [226]: jiff refuses two days after {now} as out of its range: {refused:?}");
    Ok(())
}

#[test]
fn recreate_of_an_expiring_container_carries_the_deadline_of_the_one_it_replaces() -> Result<(), Failure> {
    let held = holding(&dated(EXPIRING, Some(NOV_26))?);
    let changed = r#"{"id":"container:search","image":"<image>","command":["search","--serve"],"lifetime":{"expiring":{"time":"2d"}}}"#;
    let recreated = dated(changed, carried_of(changed, slice::from_ref(&held), "2026-11-25T12:00:00Z".parse()?)?)?;
    // DESIGN [226]: a recreate for a changed config must not extend a lifetime.
    assert_eq!(label(&recreated.body, "zirbana.deadline"), Some("2026-11-26T10:00:00Z"), "DESIGN [226]: a command changed on 2026-11-25 at noon");
    assert_eq!(steps(slice::from_ref(&recreated), &[held], &[listed_network()])?, remade(&recreated), "DESIGN [218]: the command changed");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// A body's hash is the hash of that body with its labels, restart policy, and resource fields cleared, whatever values those hold (decision 214).
    #[test]
    fn hash_ignores_every_value_of_a_cleared_field(
        image in "[a-z]{1,8}(:[0-9]{1,2})?",
        labels in option::of(hash_map("zirbana\\.[a-z-]{1,12}", "[ -~]{0,16}", 0..4)),
        restart_policy in option::of((
            option::of(select(&[
                RestartPolicyNameEnum::EMPTY,
                RestartPolicyNameEnum::NO,
                RestartPolicyNameEnum::ALWAYS,
                RestartPolicyNameEnum::UNLESS_STOPPED,
                RestartPolicyNameEnum::ON_FAILURE,
            ])),
            option::of(0_i64..=10),
        ).prop_map(|(name, maximum_retry_count)| RestartPolicy { name, maximum_retry_count })),
        memory in option::of(prop_oneof![Just(0_i64), 1_i64..=(1_i64 << 40), Just(9_007_199_254_740_993_i64)]),
        nano_cpus in option::of(0_i64..=64_000_000_000),
        pids_limit in option::of(-1_i64..=100_000),
        memory_swap in option::of(-1_i64..=(1_i64 << 40)),
        cpu_shares in option::of(0_i64..=262_144),
    ) {
        let bare = ContainerCreateBody { image: Some(image), ..small() };
        let host = host(&bare);
        let held = ContainerCreateBody {
            labels,
            host_config: Some(HostConfig { restart_policy, memory, nano_cpus, pids_limit, memory_swap, cpu_shares, ..host.clone() }),
            ..bare.clone()
        };
        let cleared = ContainerCreateBody {
            labels: None,
            host_config: Some(HostConfig { restart_policy: None, memory: None, nano_cpus: None, pids_limit: None, memory_swap: None, cpu_shares: None, ..host }),
            ..bare
        };
        prop_assert_eq!(config_hash(&held)?, config_hash(&cleared)?);
    }

    /// Every hash is 64 lowercase hex digits (decision 215), and another image or another variable gives another hash (decision 214).
    #[test]
    fn every_hash_is_lowercase_hex_and_follows_its_image_and_variables(
        image in "[a-z]{1,8}(:[0-9]{1,2})?",
        suffix in "[a-z0-9]",
        env in vec("[A-Z]{1,6}=[ -~]{0,12}", 0..4),
    ) {
        let body = ContainerCreateBody { image: Some(image.clone()), env: Some(env.clone()), ..small() };
        let hash = config_hash(&body)?;
        prop_assert!(hash.len() == 64 && hash.bytes().all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f')), "hash {} of {:?}", hash, body);
        let moved = config_hash(&ContainerCreateBody { image: Some(format!("{image}{suffix}")), ..body.clone() })?;
        prop_assert_ne!(&hash, &moved);
        let added = config_hash(&ContainerCreateBody { env: Some(iter::chain(env, ["EXTRA=1".to_owned()]).collect()), ..body })?;
        prop_assert_ne!(hash, added);
    }

    /// Every variable reaches Docker once as `KEY=VALUE`, in key order whatever order the document writes (rule 11 of `STANDARD.md` section 02).
    #[test]
    fn every_variable_reaches_docker_once_in_key_order(env in btree_map("[A-Z][A-Z0-9_]{0,7}", "[ -~é]{0,16}", 1..6)) {
        // Written in reverse, so a driver that keeps the document's order fails.
        let stated = env.iter().rev().map(|(key, value)| serde_json::to_string(value).map(|value| format!(r#""{key}":{value}"#))).collect::<Result<Vec<_>, _>>()?.join(",");
        let wanted = search(&format!(r#","env":{{{stated}}}"#), Os::Linux)?;
        prop_assert_eq!(wanted.body.env, Some(env.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>()));
    }

    /// Every stop time reaches Docker as the least whole count of seconds that holds it (decision 220).
    #[test]
    fn every_stop_time_reaches_docker_rounded_up(nanoseconds in nanoseconds()) {
        let wanted = search(&format!(r#","keep":{{"stop":{{"within":"{nanoseconds}ns"}}}}"#), Os::Linux)?;
        let nanoseconds = i128::from(nanoseconds);
        // A whole count `s` holds the time when `s` seconds reach it, and is least when `s - 1` seconds fall short of it.
        let least = wanted.body.stop_timeout.map(i128::from).is_some_and(|seconds| seconds * 1_000_000_000 >= nanoseconds && (seconds - 1) * 1_000_000_000 < nanoseconds);
        prop_assert!(least, "{} ns as {:?} s", nanoseconds, wanted.body.stop_timeout);
    }

    /// Every container Docker honors, held as its wanted body states, is left as it is, and held under any other restart policy is updated in place
    /// to the policy its `keep` states (DESIGN 08.2, rows 02 and 03, and decisions 218 and 392).
    #[test]
    fn every_container_held_as_wanted_is_left_and_held_under_another_policy_is_updated(
        (keep, name, retries) in prop_oneof![
            Just((String::new(), RestartPolicyNameEnum::UNLESS_STOPPED, 0_i64)),
            Just((r#","keep":{"start":"manual","restart":"always"}"#.to_owned(), RestartPolicyNameEnum::UNLESS_STOPPED, 0_i64)),
            Just((r#","keep":{"start":"manual","restart":"never"}"#.to_owned(), RestartPolicyNameEnum::NO, 0_i64)),
            Just((r#","keep":{"start":"manual","restart":"on-failure"}"#.to_owned(), RestartPolicyNameEnum::ON_FAILURE, 0_i64)),
            (1_u32..=20).prop_map(|count| (format!(r#","keep":{{"start":"manual","restart":"on-failure","attempts":{count}}}"#), RestartPolicyNameEnum::ON_FAILURE, i64::from(count))),
        ],
        system in select(&[Os::Macos, Os::Linux]),
        (held_name, held_retries) in (select(&[RestartPolicyNameEnum::NO, RestartPolicyNameEnum::ALWAYS, RestartPolicyNameEnum::UNLESS_STOPPED, RestartPolicyNameEnum::ON_FAILURE]), 0_i64..=30),
    ) {
        prop_assume!((held_name, held_retries) != (name, retries));
        let search = search(&keep, system)?;
        prop_assert_eq!(steps(slice::from_ref(&search), &[holding(&search)], &[listed_network()])?, kept(), "keep: {}", keep);
        let held = ContainerInspectResponse { host_config: Some(restarting(held_name, held_retries)), ..holding(&search) };
        let update = Change::Update { name: SEARCH.to_owned(), body: ContainerUpdateBody { restart_policy: Some(policy(name, retries)), ..ContainerUpdateBody::default() } };
        prop_assert_eq!(steps(&[search], &[held], &[listed_network()])?, Steps { wanted: vec![update], ..Steps::default() }, "keep: {}, held: {:?}:{}", keep, held_name, held_retries);
    }
}
