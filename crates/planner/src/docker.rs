//! Each container of `local` on Docker, over Docker's own models.
//!
//! Its name and create body, the config hash its labels carry, the bridge network of its project, and the changes that bring what a driver observed
//! to what is wanted.

use core::iter;
use std::collections::HashMap;

use bollard_stubs::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerUpdateBody, EndpointSettings, HealthConfig, HostConfig, HostConfigLogConfig, NetworkCreateRequest, NetworkingConfig, RestartPolicy,
    RestartPolicyNameEnum,
};
use sha2::{Digest as _, Sha256};
use zirbana_document::Container;
use zirbana_resolver::{Keep, System};
use zirbana_types::{Attempts, ExecProbe, Lifetime, Name, Ready, Renew, Restart, Signal, Stop};

const PROJECT: &str = "zirbana.project";
const CONFIG_HASH: &str = "zirbana.config-hash";
const IMAGE: &str = "zirbana.image";
const LIFETIME: &str = "zirbana.lifetime";
const RENEW: &str = "zirbana.renew";

/// One container as the driver creates it.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    /// Docker's name for it, with no `/`.
    pub name: String,
    pub body: ContainerCreateBody,
}

/// What a plan does to one container, each `name` Docker's with no `/`.
#[derive(Debug, PartialEq)]
pub enum Change {
    Create(Wanted),
    Recreate(Wanted),
    /// Its restart policy and each resource Docker changes in place.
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
pub fn wanted(backend: &Name, container: &Container<Keep>, system: System, digest: &str) -> Result<Wanted, serde_json::Error> {
    let Container { id, image, command, env, lifetime, keep: Keep { start: _, restart, attempts, ready, stop: Stop { signal, within: stop } } } = container;
    let (project, network) = (project(backend), network(backend).name);
    let (word, renew, auto_remove) = match lifetime {
        Lifetime::Ephemeral => ("ephemeral", None, Some(true)),
        Lifetime::Expiring { time: _, renew } => ("expiring", renew.map(|Renew::Activity| "activity"), None),
        Lifetime::Stable => ("stable", None, None),
    };
    // Docker counts a health check's times in nanoseconds, and an `i64` past them saturates, which the canonicalizer refuses as past 2^53.
    let healthcheck = match ready {
        Some(Ready::Exec(ExecProbe { exec, within })) => Some(HealthConfig {
            test: Some(iter::once("CMD".to_owned()).chain(exec.iter().cloned()).collect()),
            interval: Some(30_000_000_000),
            timeout: Some(5_000_000_000),
            retries: Some(3),
            start_period: Some(within.map_or(60_000_000_000, |within| within.as_ref().as_secs().saturating_mul(1_000_000_000).saturating_add(i64::from(within.as_ref().subsec_nanos())))),
            start_interval: Some(1_000_000_000),
        }),
        Some(Ready::Notify | Ready::Http(_) | Ready::Tcp(_)) | None => None,
    };
    let restart_policy = RestartPolicy {
        name: Some(match restart {
            Restart::Never => RestartPolicyNameEnum::NO,
            Restart::OnFailure => RestartPolicyNameEnum::ON_FAILURE,
            Restart::Always => RestartPolicyNameEnum::UNLESS_STOPPED,
        }),
        // Docker counts retries under `on-failure` alone, and reads 0 as no limit (DESIGN 08.2[03] and [392]).
        maximum_retry_count: Some(match (restart, attempts) {
            (Restart::OnFailure, Attempts::Count(count)) => i64::from(count.get()),
            (Restart::Never | Restart::Always, Attempts::Count(_)) | (Restart::Never | Restart::OnFailure | Restart::Always, Attempts::Unlimited) => 0,
        }),
    };
    let body = ContainerCreateBody {
        image: Some(image.clone()),
        env: (!env.is_empty()).then(|| env.iter().map(|(key, value)| format!("{key}={value}")).collect()),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()),
        healthcheck,
        stop_signal: signal.map(|signal| {
            match signal {
                Signal::Hup => "SIGHUP",
                Signal::Int => "SIGINT",
                Signal::Quit => "SIGQUIT",
                Signal::Kill => "SIGKILL",
                Signal::Usr1 => "SIGUSR1",
                Signal::Usr2 => "SIGUSR2",
                Signal::Term => "SIGTERM",
                Signal::Winch => "SIGWINCH",
            }
            .to_owned()
        }),
        // Whole seconds, rounded up (DESIGN [220]).
        stop_timeout: Some(stop.as_ref().as_secs().saturating_add(i64::from(stop.as_ref().subsec_nanos() > 0))),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(HashMap::from([(network.clone(), EndpointSettings { aliases: Some(vec![id.name.to_string()]), ..EndpointSettings::default() })])),
        }),
        host_config: Some(HostConfig {
            restart_policy: Some(restart_policy),
            auto_remove,
            log_config: Some(HostConfigLogConfig { typ: Some("local".to_owned()), config: None }),
            network_mode: Some(network),
            extra_hosts: match system {
                System::Linux => Some(vec!["host.docker.internal:host-gateway".to_owned()]),
                System::Mac => None,
            },
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    let name = format!("zirbana.{project}.{}", id.name);
    let labels = [(PROJECT, project), ("zirbana.name", id.to_string()), (CONFIG_HASH, config_hash(&body)?), (IMAGE, digest.to_owned()), (LIFETIME, word.to_owned())];
    let labels = iter::chain(labels, renew.map(|renew| (RENEW, renew.to_owned()))).map(|(key, value)| (key.to_owned(), value)).collect();
    Ok(Wanted { name, body: ContainerCreateBody { labels: Some(labels), ..body } })
}

/// SHA-256 in lowercase hex over the RFC 8785 bytes of a create body, its labels, its restart policy, and each resource Docker changes in place
/// cleared (DESIGN 214 and 215).
pub fn config_hash(body: &ContainerCreateBody) -> Result<String, serde_json::Error> {
    let cleared = ContainerCreateBody { labels: None, host_config: body.host_config.as_ref().map(fixed), ..body.clone() };
    serde_jcs::to_vec(&cleared).map(|bytes| hex::encode(Sha256::digest(bytes)))
}

/// The bridge network of a backend's `local`, labelled by its project alone (DESIGN 213 and 216).
#[must_use]
pub fn network(backend: &Name) -> NetworkCreateRequest {
    let project = project(backend);
    NetworkCreateRequest { name: format!("zirbana.{project}"), driver: Some("bridge".to_owned()), labels: Some(HashMap::from([(PROJECT.to_owned(), project)])), ..NetworkCreateRequest::default() }
}

/// One change per wanted container and per container of the backend's project that none wants, from what a driver observed (DESIGN 218 and 219).
///
/// A held container differs by its labels or by a limit no update clears, which recreates it, or by its restart policy and resources, which an update
/// changes in place. Docker reports a zero, empty text, or `false` for each field a body leaves out, which is no limit.
#[must_use]
pub fn planned(backend: &Name, wanted: &[Wanted], observed: &[ContainerInspectResponse]) -> Vec<Change> {
    // Docker's name for a held container, which its inspection writes after a `/`.
    fn named(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }
    fn label<'held>(held: &'held ContainerInspectResponse, key: &str) -> Option<&'held String> { held.config.as_ref()?.labels.as_ref()?.get(key) }
    let project = project(backend);
    let kept = wanted.iter().map(|wanted| {
        let Some(held) = observed.iter().find(|held| named(held) == Some(wanted.name.as_str())) else { return Change::Create(wanted.clone()) };
        let relabelled = [CONFIG_HASH, IMAGE, LIFETIME, RENEW].into_iter().any(|key| wanted.body.labels.as_ref().and_then(|labels| labels.get(key)) != label(held, key));
        let (changed, unwanted) = compared(&resources(wanted.body.host_config.as_ref()), &resources(held.host_config.as_ref()));
        match (relabelled || unwanted, changed == ContainerUpdateBody::default()) {
            (true, _) => Change::Recreate(wanted.clone()),
            (false, true) => Change::Unchanged { name: wanted.name.clone() },
            (false, false) => {
                let restart_policy = wanted.body.host_config.as_ref().and_then(|host| host.restart_policy.clone());
                // Docker refuses a memory past the swap it holds, and a create body states the swap equal to the memory (DESIGN [392]).
                Change::Update { name: wanted.name.clone(), body: ContainerUpdateBody { restart_policy, memory_swap: changed.memory.or(changed.memory_swap), ..changed } }
            }
        }
    });
    let orphans = observed.iter().filter(|held| label(held, PROJECT) == Some(&project)).filter_map(named);
    let orphans = orphans.filter(|name| wanted.iter().all(|wanted| wanted.name != *name)).map(|name| Change::Remove { name: name.to_owned() });
    kept.chain(orphans).collect()
}

/// `<backend>.local`, the project of a backend's `local` (DESIGN 212).
fn project(backend: &Name) -> String { format!("{backend}.local") }

/// Reads over each field of `ContainerUpdateBody`, the fields of a host config Docker changes in place, which the literal of `resources` lists whole.
macro_rules! in_place {
    ($($field:ident),+) => {
        /// What Docker changes in place of a host config: its restart policy and each resource.
        fn resources(host: Option<&HostConfig>) -> ContainerUpdateBody { host.map_or_else(ContainerUpdateBody::default, |host| ContainerUpdateBody { $($field: host.$field.clone()),+ }) }

        /// A host config with each field Docker changes in place cleared.
        fn fixed(host: &HostConfig) -> HostConfig { HostConfig { $($field: None,)+ ..host.clone() } }

        /// Each field `wanted` states that `held` differs from, and whether `held` holds a value past its type's zero that `wanted` leaves out.
        fn compared(wanted: &ContainerUpdateBody, held: &ContainerUpdateBody) -> (ContainerUpdateBody, bool) {
            fn zero<T>(value: &T) -> bool
            where T: Default + PartialEq {
                *value == T::default()
            }
            let changed = ContainerUpdateBody { $($field: wanted.$field.clone().filter(|value| held.$field.as_ref() != Some(value))),+ };
            (changed, false $(|| (wanted.$field.is_none() && !held.$field.as_ref().is_none_or(zero)))+)
        }
    };
}

in_place! {
    cpu_shares, memory, cgroup_parent, blkio_weight, blkio_weight_device, blkio_device_read_bps, blkio_device_write_bps, blkio_device_read_iops, blkio_device_write_iops, cpu_period,
    cpu_quota, cpu_realtime_period, cpu_realtime_runtime, cpuset_cpus, cpuset_mems, devices, device_cgroup_rules, device_requests, memory_reservation, memory_swap, memory_swappiness,
    nano_cpus, oom_kill_disable, init, pids_limit, ulimits, cpu_count, cpu_percent, io_maximum_iops, io_maximum_bandwidth, restart_policy
}
