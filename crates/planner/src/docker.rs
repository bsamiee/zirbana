//! Each container of `local` on Docker, over Docker's own models.
//!
//! Its name and create body, the config hash and the deadline its labels carry, the bridge network of its project, and the changes that bring what a
//! driver observed to what is wanted, in the steps that carry them out.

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
use zirbana_types::{Attempts, ExecProbe, Lifetime, Name, Ready, Restart, Start, Stop};

use crate::probe::helper;

pub(crate) const PROJECT: &str = "zirbana.project";
const CONFIG_HASH: &str = "zirbana.config-hash";
const IMAGE: &str = "zirbana.image";
pub(crate) const LIFETIME: &str = "zirbana.lifetime";
pub(crate) const RENEW: &str = "zirbana.renew";
pub(crate) const TIME: &str = "zirbana.time";
pub(crate) const DEADLINE: &str = "zirbana.deadline";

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

/// A wanted container's name that Docker holds under a container outside its project.
///
/// The engine neither removes nor renames that container, since it changes nothing it did not make (`DESIGN.md` section 13 and decision 219).
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("the container name `/{name}` is held by container `{id}`, which the engine did not make: remove or rename it, and run again")]
pub struct HeldError {
    /// Docker's name for the wanted container, with no `/`.
    pub name: String,
    /// The first 12 digits of the holder's id, as Docker prints one.
    pub id: String,
}

/// What a plan does to one image, network, or container, each `name` Docker's with no `/`.
#[derive(Debug, PartialEq)]
pub enum Change {
    /// The image a create runs, held at the digest its label names, which the driver pulls where Docker holds it at no such digest.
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
    /// Its restart policy, which Docker changes in place.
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

/// The name and create body of one resolved container of `local`, pulled at `digest`, under the defaults of `DESIGN.md` sections 07.1 and 08.2.
///
/// A `deadline`, which `carried` gives an expiring container, is its label `zirbana.deadline` in RFC 3339 in UTC (decision 226), and a stated
/// `renew` takes its time beside it as `zirbana.time` in jiff's friendly form, which a sweep renews by (decision 212).
pub fn wanted(backend: &Name, container: &Container<Keep>, system: Os, digest: &str, deadline: Option<Timestamp>) -> Result<Wanted, serde_json::Error> {
    let Container { id, image, command, env, lifetime, keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within: stop } }, port: _, on: _ } = container;
    let (project, network) = (project(backend), network(backend).name);
    let (renew, auto_remove) = match lifetime {
        Lifetime::Ephemeral => (None, Some(true)),
        Lifetime::Expiring { time, renew } => (renew.map(|renew| (renew, time)), None),
        Lifetime::Stable => (None, None),
    };
    let body = ContainerCreateBody {
        image: Some(image.clone()),
        env: (!env.is_empty()).then(|| env.iter().map(|(key, value)| format!("{key}={value}")).collect()),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()),
        // Docker counts a health check's times in nanoseconds, and an `i64` past them saturates, which the canonicalizer refuses as past 2^53.
        healthcheck: match ready {
            Some(Ready::Exec(ExecProbe { exec, within })) => Some(HealthConfig {
                test: Some(iter::once("CMD".to_owned()).chain(exec.iter().cloned()).collect()),
                interval: Some(30_000_000_000),
                timeout: Some(5_000_000_000),
                retries: Some(3),
                start_period: Some(within.as_ref().as_secs().saturating_mul(1_000_000_000).saturating_add(i64::from(within.as_ref().subsec_nanos()))),
                start_interval: Some(1_000_000_000),
            }),
            Some(Ready::Notify | Ready::Http(_) | Ready::Tcp(_)) | None => None,
        },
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
            log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: None }),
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
    Ok(Wanted { name: name(backend, container), body: ContainerCreateBody { labels: Some(labels), ..body }, started: *start == Start::Boot, helper: helper(backend, container) })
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

/// SHA-256 in lowercase hex over the RFC 8785 bytes of a create body, its labels, its restart policy, and each resource Docker changes in place
/// cleared (decisions 214 and 215).
pub fn config_hash(body: &ContainerCreateBody) -> Result<String, serde_json::Error> {
    let body = body.clone();
    serde_jcs::to_vec(&ContainerCreateBody { labels: None, host_config: body.host_config.map(fixed), ..body }).map(|bytes| hex::encode(Sha256::digest(bytes)))
}

/// The bridge network of a backend's `local`, labelled by its project alone (decisions 213 and 216).
#[must_use]
pub fn network(backend: &Name) -> NetworkCreateRequest {
    let project = project(backend);
    NetworkCreateRequest { name: format!("zirbana.{project}"), driver: Some("bridge".to_owned()), labels: Some(HashMap::from([(PROJECT.to_owned(), project)])), ..NetworkCreateRequest::default() }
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

/// The changes that bring what a driver observed of a backend's project to what is wanted (decisions 213, 218, 219, and 380).
///
/// `listed` holds every container Docker holds under a name of the project, labelled or not, and a wanted name one of them holds outside the
/// project fails the plan, while a container of `observed` outside the project is neither kept nor removed.
///
/// A held container differs by its labels or by a limit no update clears, which recreates it, or by its restart policy, which an update changes in
/// place. No container of `local` states a resource, so each resource Docker holds past the zero it reports for an unset one is such a limit.
pub fn planned(backend: &Name, wanted: &[Wanted], observed: &[ContainerInspectResponse], networks: &[Network], listed: &[ContainerSummary]) -> Result<Steps, NEVec<HeldError>> {
    let (project, network) = (project(backend), network(backend));
    let refused = wanted.iter().filter_map(|wanted| {
        let holder = listed.iter().find(|held| held.names.iter().flatten().any(|name| name.trim_start_matches('/') == wanted.name))?;
        // Docker lists every container with its id.
        let id = holder.id.as_deref()?;
        (holder.labels.as_ref().and_then(|labels| labels.get(PROJECT)) != Some(&project)).then(|| HeldError { name: wanted.name.clone(), id: id.get(..12).unwrap_or(id).to_owned() })
    });
    refused.try_into_nonempty_iter().map(NonEmptyIterator::collect::<NEVec<_>>).map_or(Ok(()), Err)?;
    // Each container of the project by its name, in byte order of names (rule 11 of `STANDARD.md` section 02).
    let ours = observed.iter().filter(|held| label(held, PROJECT) == Some(&project));
    let ours = ours.filter_map(|held| Some((named(held)?, held))).collect::<BTreeMap<_, _>>();
    let containers = wanted.iter().map(|wanted| {
        let Some(held) = ours.get(wanted.name.as_str()) else { return Change::Create(wanted.clone()) };
        let relabelled = [CONFIG_HASH, IMAGE, LIFETIME, RENEW, TIME].into_iter().any(|key| wanted.body.labels.as_ref().and_then(|labels| labels.get(key)) != label(held, key));
        let (host, restart_policy) = (held.host_config.as_ref(), wanted.body.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()));
        match (relabelled || host.is_some_and(limited), host.and_then(|host| host.restart_policy.as_ref()) == restart_policy) {
            (true, _) => Change::Recreate(wanted.clone()),
            (false, true) => Change::Unchanged { name: wanted.name.clone() },
            (false, false) => Change::Update { name: wanted.name.clone(), body: ContainerUpdateBody { restart_policy: restart_policy.cloned(), ..ContainerUpdateBody::default() } },
        }
    });
    let containers = containers.collect::<Vec<_>>();
    // One pull per image and digest, in their order (rule 11 of `STANDARD.md` section 02).
    let pulls = containers.iter().filter_map(|change| match change {
        Change::Create(made) | Change::Recreate(made) => made.body.image.as_deref().zip(made.body.labels.as_ref()?.get(IMAGE).map(String::as_str)),
        Change::Pull { .. } | Change::CreateNetwork(_) | Change::RemoveNetwork { .. } | Change::Update { .. } | Change::Unchanged { .. } | Change::Remove { .. } => None,
    });
    let pulls = pulls.collect::<BTreeSet<_>>().into_iter().map(|(image, digest)| Change::Pull { image: image.to_owned(), digest: digest.to_owned() });
    let networks = networks.iter().filter(|held| held.labels.as_ref().and_then(|labels| labels.get(PROJECT)) == Some(&project));
    let (joined, unjoined) = networks.filter_map(|held| held.name.clone()).partition::<Vec<_>, _>(|name| !wanted.is_empty() && *name == network.name);
    let created = (!wanted.is_empty() && joined.is_empty()).then_some(Change::CreateNetwork(network));
    let orphans = ours.into_keys().filter(|name| wanted.iter().all(|row| row.name != *name)).map(|name| Change::Remove { name: name.to_owned() });
    Ok(Steps { prepared: pulls.chain(created).chain(orphans).collect(), wanted: containers, cleared: unjoined.into_iter().map(|name| Change::RemoveNetwork { name }).collect() })
}

/// `<backend>.local`, the project of a backend's `local` (decision 212).
fn project(backend: &Name) -> String { format!("{backend}.local") }

/// Docker's name for a container of `local`, `zirbana.<backend>.local.<name>` (decision 213).
pub(crate) fn name(backend: &Name, container: &Container<Keep>) -> String { format!("zirbana.{}.{}", project(backend), container.id.name) }

/// Docker's name for a held container, which its inspection writes after a `/`.
fn named(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }

/// The value of one label of a held container.
fn label<'held>(held: &'held ContainerInspectResponse, key: &str) -> Option<&'held String> { held.config.as_ref()?.labels.as_ref()?.get(key) }

/// Reads over each resource field of `ContainerUpdateBody`, which Docker changes in place of a host config beside its restart policy.
macro_rules! resources {
    ($($field:ident),+) => {
        /// A host config with its restart policy and each resource cleared.
        fn fixed(host: HostConfig) -> HostConfig { HostConfig { restart_policy: None, $($field: None,)+ ..host } }

        /// Whether a host config holds a resource past the zero, empty text, or `false` Docker reports for one a body leaves out.
        fn limited(host: &HostConfig) -> bool {
            // A pattern of every field, so a resource `bollard-stubs` adds fails the build until it joins the list.
            let ContainerUpdateBody { restart_policy: _, $($field: _),+ } = ContainerUpdateBody::default();
            $(host.$field.as_ref().is_some_and(|value| <_ as PartialEq>::ne(value, &Default::default())))||+
        }
    };
}

resources! {
    cpu_shares, memory, cgroup_parent, blkio_weight, blkio_weight_device, blkio_device_read_bps, blkio_device_write_bps, blkio_device_read_iops, blkio_device_write_iops, cpu_period,
    cpu_quota, cpu_realtime_period, cpu_realtime_runtime, cpuset_cpus, cpuset_mems, devices, device_cgroup_rules, device_requests, memory_reservation, memory_swap, memory_swappiness,
    nano_cpus, oom_kill_disable, init, pids_limit, ulimits, cpu_count, cpu_percent, io_maximum_iops, io_maximum_bandwidth
}
