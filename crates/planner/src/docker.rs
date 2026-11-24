//! Each container of `local` on Docker, over Docker's own models.
//!
//! Its name and create body, the helper that probes its `{ http }` or `{ tcp }`, the config hash and the deadline its labels carry, the bridge
//! network of its project, and the changes that bring what a driver observed to what is wanted, in the steps that carry them out.

use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard_stubs::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerSummary, ContainerUpdateBody, EndpointSettings, HealthConfig, HostConfig, HostConfigLogConfig, Network, NetworkCreateRequest,
    NetworkingConfig, RestartPolicy, RestartPolicyNameEnum,
};
use jiff::Timestamp;
use nonempty_collections::{IntoIteratorExt as _, NEVec, NonEmptyIterator};
use sha2::{Digest as _, Sha256};
use zirbana_document::Container;
use zirbana_resolver::{Keep, Os};
use zirbana_types::{Attempts, ExecProbe, HttpProbe, Lifetime, Name, Ready, Restart, Start, Stop, TcpProbe};

/// Each label key the engine writes on a Docker object, under `zirbana.` (decision 212), stated here alone.
pub(crate) const PROJECT: &str = "zirbana.project";
const CONFIG_HASH: &str = "zirbana.config-hash";
const IMAGE: &str = "zirbana.image";
pub(crate) const LIFETIME: &str = "zirbana.lifetime";
pub(crate) const RENEW: &str = "zirbana.renew";
pub(crate) const TIME: &str = "zirbana.time";
pub(crate) const DEADLINE: &str = "zirbana.deadline";
/// The session label of an object a test process holds, and the version of the engine whose session process holds it (decision 248).
pub const SESSION: &str = "zirbana.session";
pub const ENGINE: &str = "zirbana.engine";

/// The `zirbana.project` of a probe helper (decision 223).
pub(crate) const PROBE: &str = "probe";

/// One container as the driver creates it.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    /// Docker's name for it, with no `/`.
    pub name: String,
    pub body: ContainerCreateBody,
    /// Whether `apply` starts it once created, which its `start` of `'boot'` states and `'manual'` leaves to a stated act (decision 405).
    pub started: bool,
    /// The create body of the helper that probes its `{ http }` or `{ tcp }` once it starts, where its `ready` is one (decision 223).
    pub helper: Option<ContainerCreateBody>,
}

/// A wanted name of a container or of the project's network that Docker holds under an object outside the project.
///
/// The engine neither removes nor renames that object, since it changes nothing it did not make (`DESIGN.md` section 13 and decision 435).
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("the name `{name}` is held by `{id}`, which the engine did not make: remove or rename it, and run again")]
pub struct HeldError {
    /// Docker's name for the wanted object, with no `/`.
    pub name: String,
    /// The first 12 digits of the holder's id, as Docker prints one.
    pub id: String,
}

/// What a plan does to one image, network, or container, each `name` Docker's with no `/`.
#[derive(Debug, PartialEq)]
pub enum Change {
    /// The image a create runs, or the helper that probes it, held at the digest its label or its pin names, which the driver pulls where Docker
    /// holds it at no such digest.
    Pull {
        image: String,
        digest: String,
    },
    CreateNetwork(NetworkCreateRequest),
    RemoveNetwork {
        name: String,
    },
    Create(Wanted),
    Recreate(Wanted),
    /// Its restart policy and each resource that differs, which Docker changes in place.
    Update {
        name: String,
        body: ContainerUpdateBody,
    },
    Unchanged {
        name: String,
    },
    Remove {
        name: String,
    },
}

/// The changes of a plan of `local` in the three steps of decision 399, each run after the one before it ends.
#[derive(Debug, Default, PartialEq)]
pub struct Steps {
    /// Each pull a create runs, the project's network where one wanted container joins it and Docker holds none, and the removal of each container
    /// of the project that no row wants, which frees its name.
    pub prepared: Vec<Change>,
    /// The create, recreate, or update of each wanted container, or that it stays as it is.
    pub wanted: Vec<Change>,
    /// The removal of each network of the project that no wanted container joins, once nothing of the project is attached to it.
    pub cleared: Vec<Change>,
}

/// The name and create body of one resolved container of `local`, pulled at `digest`, under the defaults of `DESIGN.md` sections 07.1 and 08.2.
///
/// A `deadline`, which `carried` gives an expiring container, is its label `zirbana.deadline` in RFC 3339 in UTC (decision 226), and a stated
/// `renew` takes its time beside it as `zirbana.time` in jiff's friendly form, which a sweep renews by (decision 212).
///
/// Its helper runs `curlimages/curl` 8.23.0 by the digest of `probe.pin` in the container's namespace, labelled `probe` for the driver that removes
/// it (decisions 212, 213, and 223), trying loopback each second until `within` ends in whole seconds rounded up: curl's own retries for
/// `{ http }` over HTTP alone, with the path as written (decisions 408 and 412), and a loop of `BusyBox`'s `nc` for `{ tcp }` (decision 409). A
/// `{ http }` that names no port asks the port of its container (decision 224).
pub fn wanted(backend: &Name, container: &Container<Keep>, system: Os, digest: &str, deadline: Option<Timestamp>) -> Result<Wanted, serde_json::Error> {
    const PIN: &str = include_str!("probe.pin").trim_ascii_end();
    // The port is `$0` and the seconds `$1`, and the loop bounds itself, since `BusyBox`'s `timeout` runs it as PID 1, which ignores `TERM`.
    const LOOP: &str = "end=$(($(date +%s)+$1)); until nc -z -w 1 127.0.0.1 $0; do [ $(date +%s) -lt $end ] || exit 1; sleep 1; done";
    let Container { id, image, command, env, lifetime, keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within: stop } }, port, on: _ } = container;
    let (project, network, name) = (project(backend), network(backend).name, name(backend, container));
    let (renew, auto_remove) = match lifetime {
        Lifetime::Ephemeral => (None, Some(true)),
        Lifetime::Expiring { time, renew } => (renew.map(|renew| (renew, time)), None),
        Lifetime::Stable => (None, None),
    };
    let logs = || Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: None });
    let probe = |cmd: Vec<String>| ContainerCreateBody {
        image: Some(PIN.to_owned()),
        cmd: Some(cmd),
        labels: Some(HashMap::from([(PROJECT.to_owned(), PROBE.to_owned())])),
        host_config: Some(HostConfig { network_mode: Some(format!("container:{name}")), log_config: logs(), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let (healthcheck, helper) = match ready {
        // Docker counts a health check's times in nanoseconds, and an `i64` past them saturates, which the canonicalizer refuses as past 2^53.
        Some(Ready::Exec(ExecProbe { exec, within })) => (
            Some(HealthConfig {
                test: Some(iter::once("CMD").chain(exec.iter().map(String::as_str)).map(str::to_owned).collect()),
                interval: Some(30_000_000_000),
                timeout: Some(5_000_000_000),
                retries: Some(3),
                start_period: Some(within.as_ref().as_secs().saturating_mul(1_000_000_000).saturating_add(i64::from(within.as_ref().subsec_nanos()))),
                start_interval: Some(1_000_000_000),
            }),
            None,
        ),
        Some(Ready::Http(HttpProbe { http, within })) => {
            let (seconds, url) = (within.seconds().to_string(), http.port.or(*port).map(|port| format!("http://127.0.0.1:{port}{}", http.path.as_ref())));
            let seconds = seconds.as_str();
            let curl =
                ["curl", "--globoff", "--fail", "--silent", "--output", "/dev/null", "--max-time", "1", "--retry", seconds, "--retry-delay", "1", "--retry-all-errors", "--retry-max-time", seconds];
            (None, url.map(|url| probe(iter::chain(curl, [url.as_str()]).map(str::to_owned).collect())))
        }
        Some(Ready::Tcp(TcpProbe { tcp, within })) => (None, Some(probe(["sh", "-c", LOOP, &tcp.to_string(), &within.seconds().to_string()].map(str::to_owned).into()))),
        Some(Ready::Notify) | None => (None, None),
    };
    let body = ContainerCreateBody {
        image: Some(image.clone()),
        env: (!env.is_empty()).then(|| env.iter().map(|(key, value)| format!("{key}={value}")).collect()),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()),
        healthcheck,
        // `SIG` and the stated name (decision 378).
        stop_signal: signal.map(|signal| format!("SIG{signal}")),
        stop_timeout: Some(stop.seconds()),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(HashMap::from([(network.clone(), EndpointSettings { aliases: Some(vec![id.name.to_string()]), ..EndpointSettings::default() })])),
        }),
        host_config: Some(HostConfig {
            // The resolver refuses a count outside `on-failure`, and Docker reads 0 as no limit (DESIGN 08.2, rows 02 and 03, and decision 392).
            restart_policy: Some(RestartPolicy {
                name: Some(match restart {
                    Restart::Never => RestartPolicyNameEnum::NO,
                    Restart::OnFailure => RestartPolicyNameEnum::ON_FAILURE,
                    Restart::Always => RestartPolicyNameEnum::UNLESS_STOPPED,
                }),
                maximum_retry_count: Some(match attempts {
                    Attempts::Count(count) => i64::from(count.get()),
                    Attempts::Unlimited => 0,
                }),
            }),
            auto_remove,
            log_config: logs(),
            network_mode: Some(network),
            extra_hosts: match system {
                Os::Linux => Some(vec!["host.docker.internal:host-gateway".to_owned()]),
                Os::Macos => None,
            },
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    let labels = [(PROJECT, project), ("zirbana.name", id.to_string()), (CONFIG_HASH, config_hash(&body)?), (IMAGE, digest.to_owned()), (LIFETIME, lifetime.to_string())];
    let renewed = renew.into_iter().flat_map(|(renew, time)| [(RENEW, renew.to_string()), (TIME, format!("{:#}", time.as_ref()))]);
    let labels = iter::chain(labels, renewed).chain(deadline.map(|deadline| (DEADLINE, deadline.to_string()))).map(|(key, value)| (key.to_owned(), value)).collect();
    Ok(Wanted { name, body: ContainerCreateBody { labels: Some(labels), ..body }, started: *start == Start::Boot, helper })
}

/// The deadline `wanted` takes for a container at `now`, none where it is not expiring.
///
/// It is the `zirbana.deadline` label of the container Docker holds under its name where that label reads as an RFC 3339 instant, since a recreate
/// must not extend a lifetime (decision 226), and `now` plus its time otherwise, for a create and for a held container made expiring from stable or
/// labelled by another writer (decision 432).
pub fn carried(backend: &Name, container: &Container<Keep>, observed: &[ContainerInspectResponse], now: Timestamp) -> Result<Option<Timestamp>, jiff::Error> {
    let Lifetime::Expiring { time, renew: _ } = &container.lifetime else { return Ok(None) };
    let name = name(backend, container);
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 432: a held deadline that reads as no instant is another writer's, and the recreate takes a create's"))]
    let held = observed.iter().find(|held| named(held) == Some(name.as_str())).and_then(|held| label(held, DEADLINE)?.parse().ok());
    held.map_or_else(|| now.checked_add(*time.as_ref()), Ok).map(Some)
}

/// SHA-256 in lowercase hex over the RFC 8785 bytes of a create body, with its labels, its restart policy, and each resource Docker updates in place
/// cleared (decisions 214 and 215).
///
/// Each resource Docker fixes at create at the engine's API version stays in it.
pub fn config_hash(body: &ContainerCreateBody) -> Result<String, serde_json::Error> {
    let body = body.clone();
    serde_jcs::to_vec(&ContainerCreateBody { labels: None, host_config: body.host_config.map(cleared), ..body }).map(|bytes| hex::encode(Sha256::digest(bytes)))
}

/// The bridge network of a backend's `local`, labelled by its project alone (decisions 213 and 216).
#[must_use]
pub fn network(backend: &Name) -> NetworkCreateRequest {
    let project = project(backend);
    NetworkCreateRequest { name: format!("zirbana.{project}"), driver: Some("bridge".to_owned()), labels: Some(HashMap::from([(PROJECT.to_owned(), project)])), ..NetworkCreateRequest::default() }
}

/// The changes that bring what a driver observed of a backend's project to what is wanted (decisions 213, 218, 219, 380, and 435).
///
/// `listed` holds every container Docker holds under a name of the project, labelled or not, and `networks` every network, and a wanted name one
/// of them holds outside the project fails the plan, the network's name where a container joins it, while a container of `observed` outside the
/// project is neither kept nor removed.
///
/// A held container differs by its labels or by a resource no update clears, which recreates it, or by its restart policy or a resource an update
/// sets, which an update changes in place. Each create pulls its image at its digest, and the helper that probes a container `apply` starts at
/// the digest of its pin.
pub fn planned(backend: &Name, wanted: &[Wanted], observed: &[ContainerInspectResponse], networks: &[Network], listed: &[ContainerSummary]) -> Result<Steps, NEVec<HeldError>> {
    let (project, network) = (project(backend), network(backend));
    let foreign = |labels: Option<&HashMap<String, String>>| labels.and_then(|labels| labels.get(PROJECT)) != Some(&project);
    let holders = wanted.iter().filter_map(|wanted| {
        let holder = listed.iter().find(|held| held.names.iter().flatten().any(|name| name.trim_start_matches('/') == wanted.name))?;
        foreign(holder.labels.as_ref()).then_some((wanted.name.as_str(), holder.id.as_deref()))
    });
    let taken = networks.iter().filter(|held| !wanted.is_empty() && held.name.as_ref() == Some(&network.name) && foreign(held.labels.as_ref()));
    // Docker lists every container and network with its id.
    let refused = holders.chain(taken.map(|held| (network.name.as_str(), held.id.as_deref()))).filter_map(|(name, id)| {
        let id = id?;
        Some(HeldError { name: name.to_owned(), id: id.get(..12).unwrap_or(id).to_owned() })
    });
    refused.try_into_nonempty_iter().map(NonEmptyIterator::collect::<NEVec<_>>).map_or(Ok(()), Err)?;
    // Each container of the project by its name, in byte order of names (rule 11 of `STANDARD.md` section 02).
    let ours = observed.iter().filter(|held| label(held, PROJECT) == Some(&project)).filter_map(|held| Some((named(held)?, held))).collect::<BTreeMap<_, _>>();
    let containers = wanted.iter().map(|wanted| {
        let Some(held) = ours.get(wanted.name.as_str()) else { return Change::Create(wanted.clone()) };
        let relabelled = [CONFIG_HASH, IMAGE, LIFETIME, RENEW, TIME].into_iter().any(|key| wanted.body.labels.as_ref().and_then(|labels| labels.get(key)) != label(held, key));
        let unset = HostConfig::default();
        match updated(wanted.body.host_config.as_ref().unwrap_or(&unset), held.host_config.as_ref().unwrap_or(&unset)).filter(|_| !relabelled) {
            None => Change::Recreate(wanted.clone()),
            Some(None) => Change::Unchanged { name: wanted.name.clone() },
            Some(Some(body)) => Change::Update { name: wanted.name.clone(), body },
        }
    });
    let containers = containers.collect::<Vec<_>>();
    // One pull per image and digest, in their order (rule 11 of `STANDARD.md` section 02).
    let pulls = containers.iter().flat_map(|change| {
        let made = match change {
            Change::Create(made) | Change::Recreate(made) => Some(made),
            Change::Pull { .. } | Change::CreateNetwork(_) | Change::RemoveNetwork { .. } | Change::Update { .. } | Change::Unchanged { .. } | Change::Remove { .. } => None,
        };
        let own = made.and_then(|made| made.body.image.as_deref().zip(made.body.labels.as_ref()?.get(IMAGE).map(String::as_str)));
        let helper = made.filter(|made| made.started).and_then(|made| made.helper.as_ref()?.image.as_deref()).and_then(|pin| Some((pin, pin.rsplit_once('@')?.1)));
        iter::chain(own, helper)
    });
    let pulls = pulls.collect::<BTreeSet<_>>().into_iter().map(|(image, digest)| Change::Pull { image: image.to_owned(), digest: digest.to_owned() });
    let networks = networks.iter().filter(|held| !foreign(held.labels.as_ref()));
    let (joined, unjoined) = networks.filter_map(|held| held.name.clone()).partition::<Vec<_>, _>(|name| !wanted.is_empty() && *name == network.name);
    let created = (!wanted.is_empty() && joined.is_empty()).then_some(Change::CreateNetwork(network));
    let orphans = ours.into_keys().filter(|name| wanted.iter().all(|row| row.name != *name)).map(|name| Change::Remove { name: name.to_owned() });
    Ok(Steps { prepared: pulls.chain(created).chain(orphans).collect(), wanted: containers, cleared: unjoined.into_iter().map(|name| Change::RemoveNetwork { name }).collect() })
}

/// `<backend>.local`, the project of a backend's `local` (decision 212).
fn project(backend: &Name) -> String { format!("{backend}.local") }

/// Docker's name for a container of `local`, `zirbana.<backend>.local.<name>` (decision 213).
fn name(backend: &Name, container: &Container<Keep>) -> String { format!("zirbana.{}.{}", project(backend), container.id.name) }

/// Docker's name for a held container, which its inspection writes after a `/`.
fn named(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }

/// The value of one label of a held container.
fn label<'held>(held: &'held ContainerInspectResponse, key: &str) -> Option<&'held String> { held.config.as_ref()?.labels.as_ref()?.get(key) }

/// Over each resource field of `ContainerUpdateBody`: those Docker's update applies in place at the API version the engine names
/// (`moby daemon/container/container_unix.go:244-335`), and those it fixes at create, which the config hash covers, `init` and `ulimits` among
/// them, so a daemon's defaults that an inspection reports for them change no plan (`moby daemon/inspect.go:89-90`).
///
/// Below API 1.55 an update sets the five per-device blkio lists to nothing (`moby daemon/server/router/container/container_routes.go:523-529`),
/// so at the engine's 1.53 they sit among the fixed, and the commit that names 1.55 or later moves them among the updated.
macro_rules! resources {
    (updated: $($updated:ident),+; fixed: $($fixed:ident),+) => {
        /// A host config with its restart policy and each resource Docker updates in place cleared.
        fn cleared(host: HostConfig) -> HostConfig { HostConfig { restart_policy: None, $($updated: None,)+ ..host } }

        /// The update that brings a held host config to a wanted one in place: none where none is needed, and a body holding the wanted restart
        /// policy and each resource that differs, with `MemorySwap` beside any `Memory` (decision 392), where one is. Where Docker holds a resource
        /// the row leaves unset, past the zero, empty text or list, or `false` it reports for an unset one, no update clears it, so it is a
        /// recreate, answered as no update at all (decision 218).
        fn updated(wanted: &HostConfig, held: &HostConfig) -> Option<Option<ContainerUpdateBody>> {
            fn differing<T>(wanted: Option<&T>, held: Option<&T>) -> Option<Option<T>>
            where T: Clone + Default + PartialEq {
                match [wanted, held].map(|value| value.filter(|value| **value != T::default())) {
                    [None, Some(_)] => None,
                    [wanted, held] => Some(wanted.filter(|wanted| held != Some(*wanted)).cloned()),
                }
            }
            // A pattern of every field, so a resource `bollard-stubs` adds fails the build until it joins one list.
            let ContainerUpdateBody { restart_policy: _, $($updated: _,)+ $($fixed: _),+ } = ContainerUpdateBody::default();
            let resources = ContainerUpdateBody { $($updated: differing(wanted.$updated.as_ref(), held.$updated.as_ref())?,)+ ..ContainerUpdateBody::default() };
            let changed = resources != ContainerUpdateBody::default() || wanted.restart_policy != held.restart_policy;
            let memory_swap = resources.memory.and(wanted.memory_swap).or(resources.memory_swap);
            Some(changed.then(|| ContainerUpdateBody { restart_policy: wanted.restart_policy.clone(), memory_swap, ..resources }))
        }
    };
}

resources! {
    updated: cpu_shares, memory, blkio_weight, cpu_period, cpu_quota, cpu_realtime_period, cpu_realtime_runtime, cpuset_cpus, cpuset_mems, memory_reservation, memory_swap, nano_cpus,
        pids_limit;
    fixed: cgroup_parent, blkio_weight_device, blkio_device_read_bps, blkio_device_write_bps, blkio_device_read_iops, blkio_device_write_iops, devices, device_cgroup_rules,
        device_requests, memory_swappiness, oom_kill_disable, init, ulimits, cpu_count, cpu_percent, io_maximum_iops, io_maximum_bandwidth
}
