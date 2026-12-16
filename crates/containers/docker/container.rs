use core::net::Ipv4Addr;
use core::num::{NonZero, ParseIntError};
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard_stubs::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerUpdateBody, EndpointSettings, HealthConfig, HostConfig, HostConfigLogConfig, Mount, MountType, NetworkingConfig, PortBinding,
    RestartPolicy, RestartPolicyNameEnum,
};
use hmac_sha256::Hash;
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator as _, NEBTreeSet, NEVec, NonEmptyIterator as _, nebts, nev};
use oci_spec::image::Digest;
use secrecy::ExposeSecret as _;
use zirbana_document::{
    Attempts, Category, Container, Duration, Id, Keep, Kind, Lifetime, LifetimeDiscriminants, Logs, Member, Name, Probe, Ready, Refusal, Restart, Routing, Service, Size, Start, Stop, Subject, Upload,
    interface,
};
use zirbana_plan::{Front, InstancePort};

use crate::DockerError;
use crate::convergence::named;
use crate::endpoint::{Daemon, Gateway};
use crate::project::{Label, Project, config_hash, labels, name, network};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSelector {
    pub name: String,
    pub digest: Digest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    pub within: Duration,
    pub probe: Probe<NonZero<u16>>,
}

#[derive(Clone, PartialEq)]
pub struct Wanted {
    pub name: String,
    pub body: ContainerCreateBody,
    pub started: bool,
    pub gate: Option<Gate>,
    pub image: ImageSelector,
    pub uploads: Vec<Upload>,
}

impl fmt::Debug for Wanted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, body, started, gate, image, uploads } = self;
        let env = body.env.as_ref().map(|env| env.iter().map(|pair| format!("{}=[REDACTED]", pair.split_once('=').map_or(pair.as_str(), |(variable, _)| variable))).collect());
        let body = ContainerCreateBody { env, ..body.clone() };
        f.debug_struct("Wanted").field("name", name).field("body", &body).field("started", started).field("gate", gate).field("image", image).field("uploads", uploads).finish()
    }
}

#[derive(Debug)]
pub struct Formed<'record> {
    pub instance: Name,
    pub image: ImageSelector,
    pub category: Category,
    pub member: Member,
    pub services: NEVec<Service>,
    pub ports: &'record BTreeMap<NonZero<u16>, NonZero<u16>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn helper(probed: &str, left: core::time::Duration) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(crate::probe::PIN.to_owned()),
        cmd: Some(vec!["sleep".to_owned(), crate::probe::seconds(left)]),
        healthcheck: Some(unchecked()),
        labels: Some(labels(&Project::Helper)),
        host_config: Some(HostConfig { network_mode: Some(format!("container:{probed}")), log_config: Some(log_config(Logs::default())), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}

pub(crate) fn unchecked() -> HealthConfig { HealthConfig { test: Some(vec!["NONE".to_owned()]), ..HealthConfig::default() } }

pub(crate) fn log_config(Logs { max_size: Size(size), max_files }: Logs) -> HostConfigLogConfig {
    let options = [("max-size", size.to_string()), ("max-file", max_files.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", format!("{},{}", Label::Project, Label::Name))];
    let config = options.into_iter().map(|(option, value)| (option.to_owned(), value)).collect();
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(config) }
}

pub fn wanted(
    project: &Project,
    container: &Container<Keep<Start, Restart, NonZero<u16>>>,
    gateway: Gateway,
    image: &ImageSelector,
    now: Timestamp,
    observed: &[ContainerInspectResponse],
    records: &BTreeMap<String, crate::deadline::Record>,
) -> Result<Wanted, DockerError> {
    let named_as = name(project, container.id.name());
    let replaced = observed.iter().find(|held| named(held) == Some(named_as.as_str()));
    let held = replaced.and_then(|held| crate::deadline::due(held.id.as_ref().and_then(|id| records.get(id)), crate::convergence::container_labels(held)));
    let deadline = match &container.lifetime {
        Lifetime::Expiring { time, renew: _ } => Some(held.map_or_else(|| now.checked_add(*time.as_ref()), Ok)?),
        Lifetime::Ephemeral | Lifetime::Stable => None,
    };
    created(project, container, ContainerCreateBody::default(), gateway, image, deadline, &nev![network(project).name])
}

pub fn fronts(formed: &[Formed<'_>]) -> Result<Vec<(Name, NonZero<u16>)>, DockerError> {
    let proxied = formed.iter().filter(|held| !matches!(held.category, Category::ReverseProxy) && matches!(interface(held.category).routing, Routing::Proxied));
    let named = proxied.flat_map(|held| held.services.iter().map(|unit| suffixed(&held.instance, unit.name).map(|alias| (alias, unit.port))));
    let (named, refused): (Vec<_>, Vec<_>) = named.partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(named), |refused| Err(DockerError::Refused(refused)))
}

pub fn parts(
    project: &Project,
    formed: Vec<Formed<'_>>,
    containers: &[Container<Keep<Start, Restart, NonZero<u16>>>],
    daemon: &Daemon,
    flags: &[String],
    fronted: &Upload,
) -> Result<Vec<NEVec<Wanted>>, NEVec<DockerError>> {
    let shared = network(project).name;
    let session = match project {
        Project::Fixture { label, own: _ } => label.to_string(),
        Project::Backend { backend: _, environment: _ } | Project::Helper | Project::Registry => project.to_string(),
    };
    let declared = containers.iter().map(|container| (container.id.name(), Subject::from(&container.id))).collect::<BTreeMap<_, _>>();
    let ported = formed.into_iter().map(|Formed { instance, image, category, member: _, services, ports }| {
        let role = (matches!(category, Category::ReverseProxy), interface(category).routing);
        let units = services.into_nonempty_iter().map(|unit| {
            let loopback = (!role.0).then(|| ports.get(&unit.port).copied().ok_or(unit.port)).transpose();
            suffixed(&instance, unit.name).map(|alias| (alias, unit, loopback))
        });
        let units = units.collect::<NEVec<_>>();
        (instance, role, image, units)
    });
    let ported = ported.collect::<Vec<_>>();
    let aliased = ported.iter().flat_map(|(instance, role, _, units)| units.iter().map(move |unit| (instance, *role, unit)));
    let (aliased, unaliased): (Vec<_>, Vec<_>) = aliased.map(|(instance, role, unit)| unit.as_ref().map(|(alias, held, loopback)| (instance, role, alias, held, loopback))).partition_result();
    let clashed = aliased.iter().filter_map(|&(instance, _, alias, _, _)| Some((instance, declared.get(alias)?)));
    let clashed = clashed.map(|(instance, held)| Refusal::Duplicate { subject: held.clone(), by: nebts![held.clone(), Subject::Thing { kind: Kind::Instance, name: instance.clone() }] });
    let unported = aliased.iter().filter_map(|&(_, _, alias, _, loopback)| loopback.as_ref().err().map(|&port| InstancePort { instance: alias.clone(), port }));
    let fronts = aliased.iter().filter_map(|(_, role, alias, unit, loopback)| match (role, loopback) {
        ((false, Routing::Proxied), Ok(Some(held))) => Some((Front { name: alias, port: unit.port }, *held)),
        ((false, Routing::Proxied), Ok(None) | Err(_)) | ((false, Routing::Direct) | (true, Routing::Direct | Routing::Proxied), _) => None,
    });
    let fronts = fronts.collect::<Vec<_>>();
    let doubled = fronts.iter().into_group_map_by(|(front, _)| front.port).into_iter().filter_map(|(port, sharing)| {
        let by = sharing.into_iter().map(|(front, _)| Subject::Thing { kind: Kind::Instance, name: front.name.clone() }).collect::<BTreeSet<_>>();
        Some(Refusal::Duplicate { subject: Subject::Port(port), by: NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1)? })
    });
    let refused = unaliased.into_iter().cloned().chain(clashed).chain(doubled).collect::<Vec<_>>();
    let failed = iter::chain(NEVec::try_from_vec(refused).map(DockerError::Refused), NEVec::try_from_vec(unported.collect()).map(|ports| DockerError::Unported { ports }));
    NEVec::try_from_vec(failed.collect()).map_or(Ok(()), Err)?;
    let joined = NEVec::from((shared.clone(), fronts.iter().map(|(front, _)| name(project, front.name)).unique().collect()));
    let published = fronts.iter().map(|&(front, held)| (front.port, held)).collect::<Vec<_>>();
    let made = |instance: &Name, role: (bool, Routing), image: &ImageSelector, (alias, unit, loopback): (Name, Service, Result<Option<NonZero<u16>>, NonZero<u16>>)| -> Result<Wanted, DockerError> {
        let Service { name: _, mut command, env, variables, user, port, volume, ready, stop, mut uploads } = unit;
        let held = loopback.map_err(|unheld| DockerError::Unported { ports: nev![InstancePort { instance: alias.clone(), port: unheld }] })?;
        let (networks, bindings) = match role {
            (true, Routing::Direct | Routing::Proxied) => {
                uploads.push(fronted.clone());
                command.extend(flags.iter().cloned());
                (joined.clone(), published.clone())
            }
            (false, Routing::Proxied) => (nev![name(project, instance)], Vec::new()),
            (false, Routing::Direct) => (nev![shared.clone()], held.map(|bound| (port, bound)).into_iter().collect()),
        };
        let container = name(project, &alias);
        let mounts = volume.map(|target| vec![Mount { target: Some(target.to_owned()), source: Some(container), typ: Some(MountType::VOLUME), ..Mount::default() }]);
        let exposed = bindings.iter().map(|(inside, _)| format!("{inside}/tcp")).collect::<Vec<_>>();
        let binding = |host_port: NonZero<u16>| Some(vec![PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: Some(host_port.to_string()) }]);
        let port_bindings = bindings.iter().map(|(inside, outside)| (format!("{inside}/tcp"), binding(*outside))).collect::<HashMap<_, _>>();
        let files = uploads.iter().map(|Upload { path, uid, gid, bytes }| (path, uid, gid, hex::encode(bytes.expose_secret()))).collect::<Vec<_>>();
        let uploaded = (!files.is_empty()).then(|| serde_jcs::to_vec(&files).map(|bytes| (Label::Uploads, hex::encode(Hash::hash(&bytes))))).transpose()?;
        let labels = iter::chain([(Label::Session, session.clone()), (Label::Engine, env!("CARGO_PKG_VERSION").to_owned())], uploaded).map(|(key, value)| (key.to_string(), value));
        let stated = env.values().map(|(variable, value)| format!("{variable}={}", value.expose_secret()));
        let base = ContainerCreateBody {
            env: Some(stated.chain(variables.iter().map(|(variable, value)| format!("{variable}={value}"))).collect()),
            user: user.map(str::to_owned),
            exposed_ports: (!exposed.is_empty()).then_some(exposed),
            labels: Some(labels.collect()),
            host_config: Some(HostConfig { mounts, port_bindings: (!port_bindings.is_empty()).then_some(port_bindings), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let keep = Keep { start: Start::Manual, restart: Restart::Never, ready: Some(ready), stop, .. };
        let id = Id::try_from(alias).map_err(|refusal| DockerError::Refused(nev![refusal]))?;
        let row = Container { id, image: (), command: Some(command), lifetime: Lifetime::Ephemeral, keep, port: Some(port), on: (), .. };
        Ok(Wanted { started: true, uploads, ..created(project, &row, base, daemon.gateway, image, None, &networks)? })
    };
    let machines = ported.into_iter().map(|(instance, role, image, units)| {
        let units = units.into_nonempty_iter().map(|unit| unit.map_err(|refusal| DockerError::Refused(nev![refusal])).and_then(|unit| made(&instance, role, &image, unit)));
        units.collect::<Result<NEVec<_>, _>>().map_err(NEVec::new)
    });
    machines.collect()
}

#[must_use]
pub fn published(observed: &[ContainerInspectResponse]) -> BTreeSet<NonZero<u16>> {
    let bindings = observed.iter().flat_map(|held| held.host_config.iter().flat_map(|host| host.port_bindings.iter().flat_map(HashMap::values)));
    bindings
        .flatten()
        .flatten()
        .filter_map(|binding| match binding.host_port.as_deref().map(str::parse) {
            Some(Ok(port)) => Some(port),
            None | Some(Err(ParseIntError { .. })) => None,
        })
        .collect()
}

pub fn created<I>(
    project: &Project,
    container: &Container<Keep<Start, Restart, NonZero<u16>>, (), I>,
    base: ContainerCreateBody,
    gateway: Gateway,
    image: &ImageSelector,
    deadline: Option<Timestamp>,
    networks: &NEVec<String>,
) -> Result<Wanted, DockerError> {
    let Container { id, image: _, command, env, lifetime, keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within: stop } }, port: _, logs, on: () } = container;
    let name = name(project, id.name());
    let (renewal, auto_remove) = match lifetime {
        Lifetime::Ephemeral => (None, Some(true)),
        Lifetime::Expiring { time, renew } => (renew.map(|renew| (renew, time)), None),
        Lifetime::Stable => (None, None),
    };
    let gate = match ready {
        Some(Ready::Probe { probe, within }) => Some(Gate { within: *within, probe: probe.clone() }),
        Some(Ready::Notify) | None => None,
    };
    let env = base.env.into_iter().flatten().chain(env.iter().map(|(key, value)| format!("{key}={value}"))).collect::<Vec<_>>();
    let extra_hosts = match gateway {
        Gateway::Bridge(address) => Some(vec![format!("host.docker.internal:{address}")]),
        Gateway::Lima => None,
    };
    let policy = match restart {
        Restart::Never => RestartPolicyNameEnum::NO,
        Restart::OnFailure => RestartPolicyNameEnum::ON_FAILURE,
        Restart::Always => RestartPolicyNameEnum::UNLESS_STOPPED,
    };
    let retries = match attempts {
        Attempts::Count(count) => i64::from(count.get()),
        Attempts::Unlimited => 0,
    };
    let body = ContainerCreateBody {
        image: Some(image.name.clone()),
        env: (!env.is_empty()).then_some(env),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()),
        healthcheck: Some(unchecked()),
        stop_signal: signal.map(|signal| format!("SIG{signal}")),
        stop_timeout: Some(stop.seconds()),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(networks.iter().map(|joined| (joined.clone(), EndpointSettings { aliases: Some(vec![id.name().to_string()]), ..EndpointSettings::default() })).collect()),
        }),
        host_config: Some(HostConfig {
            restart_policy: Some(RestartPolicy { name: Some(policy), maximum_retry_count: Some(retries) }),
            auto_remove,
            log_config: Some(log_config(*logs)),
            network_mode: Some(networks.first().clone()),
            extra_hosts,
            ..base.host_config.unwrap_or_default()
        }),
        ..base
    };
    let marked = [
        (Label::Project, project.to_string()),
        (Label::Name, id.to_string()),
        (Label::ConfigHash, config_hash(&body)?),
        (Label::Image, image.digest.to_string()),
        (Label::Lifetime, LifetimeDiscriminants::from(lifetime).to_string()),
    ];
    let renewed = renewal.into_iter().flat_map(|(renew, time)| [(Label::Renew, renew.to_string()), (Label::Time, time.to_string())]);
    let labels = iter::chain(marked, renewed).chain(deadline.map(|instant| (Label::Deadline, instant.to_string()))).map(|(key, value)| (key.to_string(), value));
    let started = match start {
        Start::Boot => true,
        Start::Login | Start::Manual => false,
    };
    let body = ContainerCreateBody { labels: Some(body.labels.into_iter().flatten().chain(labels).collect()), ..body };
    Ok(Wanted { name, body, started, gate, image: image.clone(), uploads: Vec::new() })
}

pub(crate) fn suffixed(instance: &Name, unit: Option<&str>) -> Result<Name, Refusal> {
    match unit {
        None => Ok(instance.clone()),
        Some(suffix) => Name::try_new(format!("{instance}-{suffix}")),
    }
}

macro_rules! resources {
    (updated: $($updated:ident),+; fixed: $($fixed:ident),+) => {
        pub(crate) fn cleared(host: HostConfig) -> HostConfig { HostConfig { restart_policy: None, $($updated: None,)+ ..host } }

        pub(crate) fn updated(wanted: &HostConfig, held: &HostConfig) -> Option<Option<ContainerUpdateBody>> {
            fn differing<T>(wanted: Option<&T>, held: Option<&T>) -> Option<Option<T>>
            where T: Clone + Default + PartialEq {
                match [wanted, held].map(|value| value.filter(|value| **value != T::default())) {
                    [None, Some(_)] => None,
                    [wanted, held] => Some(wanted.filter(|wanted| held != Some(*wanted)).cloned()),
                }
            }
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
