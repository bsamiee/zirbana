use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard_stubs::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerSummary, ContainerUpdateBody, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, MountType, Network, NetworkCreateRequest,
    NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum, Volume, VolumeCreateRequest,
};
use hmac_sha256::Hash;
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::{IntoIteratorExt as _, NEVec, NonEmptyIterator, nebts, nev};
use secrecy::ExposeSecret as _;
use zirbana_catalog::{Built, Digests, Machine, Member, Pin, Server, Upload, pin};
use zirbana_document::{Container, Logs};
use zirbana_resolver::Keep;
use zirbana_types::{Attempts, Id, Kind, Lifetime, Name, Os, Refusal, Restart, Size, Start, Stop, Subject};

use crate::probe::gated;

pub const PROJECT: &str = "zirbana.project";
const NAME: &str = "zirbana.name";
const CONFIG_HASH: &str = "zirbana.config-hash";
const IMAGE: &str = "zirbana.image";
pub const LIFETIME: &str = "zirbana.lifetime";
pub const RENEW: &str = "zirbana.renew";
pub const TIME: &str = "zirbana.time";
pub const DEADLINE: &str = "zirbana.deadline";
pub const SESSION: &str = "zirbana.session";
pub const ENGINE: &str = "zirbana.engine";
const UPLOADS: &str = "zirbana.uploads";

pub const PROBE: &str = "probe";

#[derive(Clone, PartialEq)]
pub struct Wanted {
    pub name: String,
    pub body: ContainerCreateBody,
    pub started: bool,
    pub helper: Option<ContainerCreateBody>,
    pub routes: NEVec<Route>,
    pub uploads: Vec<Upload>,
}

impl fmt::Debug for Wanted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, body, started, helper, routes, uploads } = self;
        let env = body.env.as_ref().map(|env| env.iter().map(|pair| format!("{}=[REDACTED]", pair.split_once('=').map_or(pair.as_str(), |(variable, _)| variable))).collect());
        let body = ContainerCreateBody { env, ..body.clone() };
        f.debug_struct("Wanted").field("name", name).field("body", &body).field("started", started).field("helper", helper).field("routes", routes).field("uploads", uploads).finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub name: String,
    pub digest: String,
    pub routes: NEVec<Route>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Route {
    #[display("{_0}")]
    Registry(String),
    #[display("a build of {tag} for {platform}")]
    Build { dockerfile: &'static str, base: &'static str, platform: String, epoch: u64, tag: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    pub platform: String,
    pub store: Store,
    pub loopback: bool,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("its Docker lists `insecure-registries` without `127.0.0.0/8`, so it pulls no image from the tunnelled registry on its loopback: add `127.0.0.0/8` to that list and reload Docker")]
pub struct Untunnelled;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    Containerd,
    Graph,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("the name `{name}` is held by {}, which the engine did not make: {}, and run again", fmt::from_fn(|formatter| match holder {
    Holder::Container(Some(id)) => write!(formatter, "the container `{id}`"),
    Holder::Network(Some(id)) => write!(formatter, "the network `{id}`"),
    Holder::Container(None) => formatter.write_str("a container Docker gives no id"),
    Holder::Network(None) => formatter.write_str("a network Docker gives no id"),
    Holder::Volume => formatter.write_str("a volume"),
}), match holder {
    Holder::Container(_) | Holder::Network(_) => "remove or rename it",
    Holder::Volume => "remove it",
})]
pub struct HeldError {
    pub name: String,
    pub holder: Holder,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Holder {
    Container(Option<String>),
    Network(Option<String>),
    Volume,
}

#[derive(Debug, thiserror::Error)]
pub enum PartError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("the store keeps no loopback port for port {port} of `{container}`")]
    Unported { container: Name, port: NonZero<u16> },
    #[error("the catalog builds no image of `{platform}`")]
    Unbuilt { platform: String },
    #[error("the catalog's pin is unreadable")]
    Pin(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Hash(#[from] serde_json::Error),
}

#[derive(Debug, PartialEq)]
pub enum Change {
    Pull(Image),
    CreateNetwork(NetworkCreateRequest),
    RemoveNetwork { name: String },
    CreateVolume { name: String, body: VolumeCreateRequest },
    Create(Wanted),
    Recreate(Wanted),
    Update { name: String, body: ContainerUpdateBody },
    Unchanged { name: String },
    Remove { name: String },
}

#[derive(Debug, Default, PartialEq)]
pub struct Steps {
    pub prepared: Vec<Change>,
    pub wanted: Vec<Change>,
    pub pooled: Vec<Change>,
    pub cleared: Vec<Change>,
}

pub fn wanted(project: &str, container: &Container<Keep>, base: ContainerCreateBody, system: Os, digest: &str, deadline: Option<Timestamp>) -> Result<Wanted, serde_json::Error> {
    let Container { id, image, command, env, lifetime, keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within: stop } }, port, on: () } = container;
    let (network, name) = (network(project).name, name(project, &container.id.name));
    let (renew, auto_remove) = match lifetime {
        Lifetime::Ephemeral => (None, Some(true)),
        Lifetime::Expiring { time, renew } => (renew.map(|renew| (renew, time)), None),
        Lifetime::Stable => (None, None),
    };
    let (healthcheck, helper) = gated(&name, ready.as_ref(), *port);
    let env = base.env.into_iter().flatten().chain(env.iter().map(|(key, value)| format!("{key}={value}"))).collect::<Vec<_>>();
    let body = ContainerCreateBody {
        image: Some(image.clone()),
        env: (!env.is_empty()).then_some(env),
        cmd: command.as_ref().map(|command| command.iter().cloned().collect()),
        healthcheck,
        stop_signal: signal.map(|signal| format!("SIG{signal}")),
        stop_timeout: Some(stop.seconds()),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(HashMap::from([(network.clone(), EndpointSettings { aliases: Some(vec![id.name.to_string()]), ..EndpointSettings::default() })])),
        }),
        host_config: Some(HostConfig {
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
            log_config: Some(logs()),
            network_mode: Some(network),
            extra_hosts: match system {
                Os::Linux => Some(vec!["host.docker.internal:host-gateway".to_owned()]),
                Os::Macos => None,
            },
            ..base.host_config.unwrap_or_default()
        }),
        ..base
    };
    let labels = [(PROJECT, project.to_owned()), (NAME, id.to_string()), (CONFIG_HASH, config_hash(&body)?), (IMAGE, digest.to_owned()), (LIFETIME, lifetime.to_string())];
    let renewed = renew.into_iter().flat_map(|(renew, time)| [(RENEW, renew.to_string()), (TIME, format!("{:#}", time.as_ref()))]);
    let labels = iter::chain(labels, renewed).chain(deadline.map(|deadline| (DEADLINE, deadline.to_string()))).map(|(key, value)| (key.to_owned(), value));
    Ok(Wanted {
        name,
        body: ContainerCreateBody { labels: Some(body.labels.into_iter().flatten().chain(labels).collect()), ..body },
        started: *start == Start::Boot,
        helper,
        routes: nev![Route::Registry(image.clone())],
        uploads: Vec::new(),
    })
}

#[derive(Debug, Clone, Copy)]
pub struct Project<'project> {
    pub name: &'project str,
    pub session: &'project str,
}

pub fn part(
    Project { name: project, session }: &Project<'_>,
    instance: &Name,
    image: &Image,
    machine: Machine,
    ports: &BTreeMap<u16, u16>,
    containers: &[Container<Keep>],
    system: Os,
) -> Result<Machine<Wanted>, PartError> {
    let Machine { server, pooler } = machine;
    let pooler = pooler.map(|pooler| Name::try_new(format!("{instance}-pgbouncer")).map(|alias| (alias, pooler))).transpose().map_err(|refusal| PartError::Refused(nev![refusal]))?;
    let clashed = containers.iter().filter(|container| iter::once(instance).chain(pooler.iter().map(|(alias, _)| alias)).any(|alias| container.id.name == *alias));
    let instanced = Subject::Thing { kind: Kind::Instance, name: instance.clone() };
    let clashed = clashed.map(|container| Refusal::Duplicate { subject: Subject::from(&container.id), by: nebts![Subject::from(&container.id), instanced.clone()] });
    NEVec::try_from_vec(clashed.collect()).map_or(Ok(()), |refused| Err(PartError::Refused(refused)))?;
    let kept = |alias: Name, Server { command, env, user, port, volume, ready, uploads }: Server| -> Result<Wanted, PartError> {
        let host_port = ports.get(&port.get()).ok_or_else(|| PartError::Unported { container: alias.clone(), port })?.to_string();
        let keep = Keep { start: Start::Manual, restart: Restart::Never, ready: Some(ready), .. };
        let row = Container { id: Id { name: alias }, image: image.name.clone(), command: Some(command), lifetime: Lifetime::Ephemeral, keep, port: Some(port), on: (), .. };
        let exposed = format!("{port}/tcp");
        let mounts = volume.map(|target| vec![Mount { target: Some(target.to_owned()), source: Some(name(project, &row.id.name)), typ: Some(MountType::VOLUME), ..Mount::default() }]);
        let port_bindings = Some(HashMap::from([(exposed.clone(), Some(vec![PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: Some(host_port) }]))]));
        let files = uploads.iter().map(|Upload { path, uid, gid, bytes }| (path, uid, gid, hex::encode(bytes.expose_secret()))).collect::<Vec<_>>();
        let uploaded = (!files.is_empty()).then(|| serde_jcs::to_vec(&files).map(|bytes| (UPLOADS, hex::encode(Hash::hash(&bytes))))).transpose()?;
        let labels = iter::chain([(SESSION, (*session).to_owned()), (ENGINE, env!("CARGO_PKG_VERSION").to_owned())], uploaded).map(|(key, value)| (key.to_owned(), value));
        let base = ContainerCreateBody {
            env: Some(env.iter().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
            user: user.map(str::to_owned),
            exposed_ports: Some(vec![exposed]),
            labels: Some(labels.collect()),
            host_config: Some(HostConfig { mounts, port_bindings, ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        Ok(Wanted { started: true, routes: image.routes.clone(), uploads, ..wanted(project, &row, base, system, &image.digest, None)? })
    };
    Ok(Machine { server: kept(instance.clone(), server)?, pooler: pooler.map(|(alias, pooler)| kept(alias, pooler)).transpose()? })
}

pub fn image(member: Member, daemon: &Daemon) -> Result<Image, PartError> {
    match pin(member).map_err(PartError::Pin)? {
        Pin::Published(reference) => Ok(pulled(reference)),
        Pin::Built(Built { repositories, base, epoch, platforms, dockerfile }) => {
            let Digests { manifest, config } = platforms.get(daemon.platform.as_str()).ok_or_else(|| PartError::Unbuilt { platform: daemon.platform.clone() })?;
            let id = match daemon.store {
                Store::Containerd => manifest,
                Store::Graph => config,
            };
            let built = Route::Build { dockerfile, base, platform: daemon.platform.clone(), epoch, tag: repositories.first() };
            let routes = repositories.nonempty_iter().map(|repository| Route::Registry(format!("{repository}@{manifest}"))).chain([built]).collect();
            Ok(Image { name: (*id).to_owned(), digest: (*id).to_owned(), routes })
        }
    }
}

pub fn tunnelled(backend: &Name, app: &Name, port: u16, digests: &Digests<String>, daemon: &Daemon) -> Result<Image, Untunnelled> {
    let Digests { manifest, config } = digests;
    let id = match daemon.store {
        Store::Containerd => manifest,
        Store::Graph => config,
    };
    let reference = format!("127.0.0.1:{port}/{backend}/{app}@{manifest}");
    daemon.loopback.ok_or(Untunnelled).map(|()| Image { name: id.clone(), digest: id.clone(), routes: nev![Route::Registry(reference)] })
}

fn pulled(reference: &str) -> Image {
    let digest = reference.rsplit_once('@').map_or(reference, |(_, digest)| digest);
    Image { name: reference.to_owned(), digest: digest.to_owned(), routes: nev![Route::Registry(reference.to_owned())] }
}

pub fn carried(backend: &Name, container: &Container<Keep>, observed: &[ContainerInspectResponse], now: Timestamp) -> Result<Option<Timestamp>, jiff::Error> {
    let Lifetime::Expiring { time, renew: _ } = &container.lifetime else { return Ok(None) };
    let name = name(&project(backend), &container.id.name);
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 432: a held deadline that reads as no instant is another writer's, and the recreate takes a create's"))]
    let held = observed.iter().find(|held| named(held) == Some(name.as_str())).and_then(|held| label(held, DEADLINE)?.parse().ok());
    held.map_or_else(|| now.checked_add(*time.as_ref()), Ok).map(Some)
}

pub fn config_hash(body: &ContainerCreateBody) -> Result<String, serde_json::Error> {
    let body = body.clone();
    serde_jcs::to_vec(&ContainerCreateBody { labels: None, host_config: body.host_config.map(cleared), ..body }).map(|bytes| hex::encode(Hash::hash(&bytes)))
}

#[must_use]
pub fn network(project: &str) -> NetworkCreateRequest {
    let labels = Some(HashMap::from([(PROJECT.to_owned(), project.to_owned())]));
    NetworkCreateRequest { name: format!("zirbana.{project}"), driver: Some("bridge".to_owned()), labels, ..NetworkCreateRequest::default() }
}

pub fn planned(
    project: &str,
    wanted: &[Wanted],
    parts: &[Machine<Wanted>],
    observed: &[ContainerInspectResponse],
    networks: &[Network],
    listed: &[ContainerSummary],
    volumes: &[Volume],
) -> Result<Steps, NEVec<HeldError>> {
    let network = network(project);
    let (servers, poolers) = (iter::chain(wanted, parts.iter().map(|part| &part.server)), parts.iter().filter_map(|part| part.pooler.as_ref()));
    let every = servers.clone().chain(poolers.clone()).collect::<Vec<_>>();
    let foreign = |labels: Option<&HashMap<String, String>>| labels.and_then(|labels| labels.get(PROJECT).map(String::as_str)) != Some(project);
    let short = |id: Option<&String>| id.map(|id| id.get(..12).unwrap_or(id).to_owned());
    let mounted = every.iter().flat_map(|row| row.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).map(move |mount| (mount, row)));
    let mounted = mounted.filter(|(mount, _)| mount.typ == Some(MountType::VOLUME)).filter_map(|(mount, row)| Some((mount.source.as_deref()?, row.body.labels.as_ref()?.get(NAME)?)));
    let mounted = mounted.collect::<BTreeMap<_, _>>();
    let holders = listed.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect::<HashMap<_, _>>();
    let stored = volumes.iter().map(|held| (held.name.as_str(), &held.labels)).collect::<HashMap<_, _>>();
    let occupied =
        every.iter().filter_map(|row| holders.get(row.name.as_str()).filter(|held| foreign(held.labels.as_ref())).map(|held| (row.name.as_str(), Holder::Container(short(held.id.as_ref())))));
    let taken = networks.iter().filter(|held| !every.is_empty() && held.name.as_ref() == Some(&network.name) && foreign(held.labels.as_ref()));
    let taken = taken.map(|held| (network.name.as_str(), Holder::Network(short(held.id.as_ref()))));
    let kept = mounted.keys().filter(|volume| stored.get(*volume).is_some_and(|labels| foreign(Some(labels)))).map(|volume| (*volume, Holder::Volume));
    let refused = occupied.chain(taken).chain(kept).map(|(name, holder)| HeldError { name: name.to_owned(), holder });
    refused.try_into_nonempty_iter().map(NonEmptyIterator::collect::<NEVec<_>>).map_or(Ok(()), Err)?;
    let ours = observed.iter().filter(|held| label(held, PROJECT).map(String::as_str) == Some(project)).filter_map(|held| Some((named(held)?, held))).collect::<BTreeMap<_, _>>();
    let changed = |row: &Wanted| {
        let Some(held) = ours.get(row.name.as_str()) else { return Change::Create(row.clone()) };
        let relabelled = [CONFIG_HASH, IMAGE, LIFETIME, RENEW, TIME, UPLOADS].into_iter().any(|key| row.body.labels.as_ref().and_then(|labels| labels.get(key)) != label(held, key));
        let unset = HostConfig::default();
        match updated(row.body.host_config.as_ref().unwrap_or(&unset), held.host_config.as_ref().unwrap_or(&unset)).filter(|_| !relabelled) {
            None => Change::Recreate(row.clone()),
            Some(None) => Change::Unchanged { name: row.name.clone() },
            Some(Some(body)) => Change::Update { name: row.name.clone(), body },
        }
    };
    let (containers, pooled) = (servers.map(changed).collect::<Vec<_>>(), poolers.map(changed).collect::<Vec<_>>());
    let pulls = iter::chain(&containers, &pooled).flat_map(|change| {
        let made = match change {
            Change::Create(made) | Change::Recreate(made) => Some(made),
            Change::Pull(_)
            | Change::CreateNetwork(_)
            | Change::RemoveNetwork { name: _ }
            | Change::CreateVolume { name: _, body: _ }
            | Change::Update { name: _, body: _ }
            | Change::Unchanged { name: _ }
            | Change::Remove { name: _ } => None,
        };
        let helper = made.filter(|made| made.started).and_then(|made| made.helper.as_ref()?.image.as_deref()).map(pulled);
        let own = made.and_then(|made| {
            let (name, digest) = (made.body.image.clone()?, made.body.labels.as_ref()?.get(IMAGE)?.clone());
            Some(Image { name, digest, routes: made.routes.clone() })
        });
        iter::chain(own, helper)
    });
    let pulls = pulls.map(|image| ((image.name.clone(), image.digest.clone()), image)).collect::<BTreeMap<_, _>>().into_values().map(Change::Pull);
    let labelled = |identity: &String| Some(HashMap::from([(PROJECT.to_owned(), project.to_owned()), (NAME.to_owned(), identity.clone())]));
    let mounts = mounted.into_iter().filter(|(volume, _)| !stored.contains_key(volume));
    let mounts = mounts.map(|(volume, identity)| Change::CreateVolume { name: volume.to_owned(), body: VolumeCreateRequest { labels: labelled(identity), ..VolumeCreateRequest::default() } });
    let sessioned = ours.values().any(|held| label(held, SESSION).is_some());
    let networks = networks.iter().filter(|held| !foreign(held.labels.as_ref()));
    let (joined, unjoined) = networks.filter_map(|held| held.name.clone()).partition::<Vec<_>, _>(|name| (!every.is_empty() || sessioned) && *name == network.name);
    let created = (!every.is_empty() && joined.is_empty()).then_some(Change::CreateNetwork(network));
    let orphans = ours.iter().filter(|(name, held)| every.iter().all(|row| row.name != **name) && label(held, SESSION).is_none()).map(|(name, _)| Change::Remove { name: (*name).to_owned() });
    let prepared = pulls.chain(created).chain(mounts).chain(orphans).collect();
    Ok(Steps { prepared, wanted: containers, pooled, cleared: unjoined.into_iter().map(|name| Change::RemoveNetwork { name }).collect() })
}

#[must_use]
pub fn published(observed: &[ContainerInspectResponse]) -> BTreeSet<u16> {
    let bindings = observed.iter().flat_map(|held| held.host_config.iter().flat_map(|host| host.port_bindings.iter().flat_map(HashMap::values)));
    let ports = bindings.flatten().flatten().filter_map(|binding| binding.host_port.as_deref());
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A `HostPort` that reads as no port is Docker's draw of a create the engine never sends"))]
    ports.filter_map(|port| port.parse().ok()).collect()
}

pub(crate) fn logs() -> HostConfigLogConfig {
    let Logs { max_size: Size(size) } = Logs::default();
    let options = [("max-size", size.to_string()), ("max-file", 5.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", [PROJECT, NAME].join(","))];
    let config = options.into_iter().map(|(option, value)| (option.to_owned(), value)).collect();
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(config) }
}

#[must_use]
pub fn project(backend: &Name) -> String { format!("{backend}.local") }

#[must_use]
pub fn name(project: &str, name: &Name) -> String { format!("zirbana.{project}.{name}") }

fn named(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }

fn label<'held>(held: &'held ContainerInspectResponse, key: &str) -> Option<&'held String> { held.config.as_ref()?.labels.as_ref()?.get(key) }

macro_rules! resources {
    (updated: $($updated:ident),+; fixed: $($fixed:ident),+) => {
        fn cleared(host: HostConfig) -> HostConfig { HostConfig { restart_policy: None, $($updated: None,)+ ..host } }

        fn updated(wanted: &HostConfig, held: &HostConfig) -> Option<Option<ContainerUpdateBody>> {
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
