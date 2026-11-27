use core::net::Ipv4Addr;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use bollard_stubs::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerSummary, ContainerUpdateBody, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, MountType, Network, NetworkCreateRequest,
    NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum, Volume, VolumeCreateRequest,
};
use hmac_sha256::Hash;
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _, nebts, nev};
use secrecy::ExposeSecret as _;
use zirbana_catalog::{Built, Digests, Machine, Member, Pin, Unit, Upload, pin};
use zirbana_document::{Container, ContainerLogs};
use zirbana_resolver::Keep;
use zirbana_types::{Attempts, Id, Kind, Lifetime, Name, Os, Refusal, Restart, Scope, Size, Start, Stop, Subject};

use self::deadline::Record;
use crate::PlanError;
use crate::error::{Held, Holder};
use crate::folder::{Own, kept};
use crate::supervisor::OWN;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{}{_variant}", OWN)]
#[display(rename_all = "kebab-case")]
pub enum Label {
    Project,
    Name,
    ConfigHash,
    Image,
    Lifetime,
    Renew,
    Time,
    Deadline,
    Session,
    Engine,
    Uploads,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    Containerd,
    Graph,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const PROBE: &str = "probe";

// --- [MODELS] --------------------------------------------------------------------------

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gateway {
    Bridge(Ipv4Addr),
    Lima,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    pub platform: String,
    pub store: Store,
    pub loopback: bool,
    pub gateway: Gateway,
}

#[derive(Debug, Clone, Copy)]
pub struct Project<'project> {
    pub name: &'project str,
    pub session: &'project str,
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
    pub waves: Vec<Vec<Change>>,
    pub cleared: Vec<Change>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn endpoint(os: Os, home: &Path) -> PathBuf {
    match os {
        Os::Macos => kept(Scope::User, home, Own::Guest).join("sock/docker.sock"),
        Os::Linux => PathBuf::from("/var/run/docker.sock"),
    }
}

#[must_use]
pub fn outdated(status: u16, message: &str) -> bool { status == 400 && message.strip_prefix("client version ").is_some_and(|rest| rest.contains(" is too new")) }

#[must_use]
pub fn project(backend: &Name) -> String { format!("{backend}.local") }

#[must_use]
pub fn name(project: &str, name: &Name) -> String { format!("{OWN}{project}.{name}") }

#[must_use]
pub fn network(project: &str) -> NetworkCreateRequest {
    let labels = Some(HashMap::from([(Label::Project.to_string(), project.to_owned())]));
    NetworkCreateRequest { name: format!("{OWN}{project}"), driver: Some("bridge".to_owned()), labels, ..NetworkCreateRequest::default() }
}

pub(crate) fn log_config(ContainerLogs { max_size: Size(size), max_files }: ContainerLogs) -> HostConfigLogConfig {
    let options = [("max-size", size.to_string()), ("max-file", max_files.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", format!("{},{}", Label::Project, Label::Name))];
    let config = options.into_iter().map(|(option, value)| (option.to_owned(), value)).collect();
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(config) }
}

pub fn wanted(
    project: &str,
    container: &Container<Keep>,
    gateway: Gateway,
    digest: &str,
    now: Timestamp,
    observed: &[ContainerInspectResponse],
    records: &BTreeMap<String, Record>,
) -> Result<Wanted, PlanError> {
    let named_as = name(project, &container.id.name);
    let replaced = observed.iter().find(|held| named(held) == Some(named_as.as_str()));
    let filed = replaced.and_then(|held| records.get(held.id.as_ref()?)).map(|record| record.deadline);
    let stamped = replaced.and_then(|held| labelled(inspected(held), Label::Deadline)).map(str::parse::<Timestamp>);
    let held = match (filed, stamped) {
        (Some(deadline), _) | (None, Some(Ok(deadline))) => Some(deadline),
        (None, Some(Err(jiff::Error { .. })) | None) => None,
    };
    let deadline = match &container.lifetime {
        Lifetime::Expiring { time, renew: _ } => Some(held.map_or_else(|| now.checked_add(*time.as_ref()), Ok)?),
        Lifetime::Ephemeral | Lifetime::Stable => None,
    };
    created(project, container, ContainerCreateBody::default(), gateway, digest, deadline)
}

pub fn part(
    &Project { name: project, session }: &Project<'_>,
    instance: &Name,
    member: Member,
    machine: Machine,
    ports: &BTreeMap<NonZero<u16>, NonZero<u16>>,
    containers: &[Container<Keep>],
    daemon: &Daemon,
) -> Result<Machine<Wanted>, PlanError> {
    let image = image(member, daemon)?;
    let aliased = machine.units.into_nonempty_iter().map(|unit| unit.name.map_or_else(|| Ok(instance.clone()), |name| Name::try_new(format!("{instance}-{name}"))).map(move |alias| (alias, unit)));
    let aliased = aliased.collect::<Result<NEVec<_>, Refusal>>().map_err(|refusal| PlanError::Refused(nev![refusal]))?;
    let instanced = Subject::Thing { kind: Kind::Instance, name: instance.clone() };
    let clashed = containers.iter().filter(|container| aliased.iter().any(move |(alias, _)| container.id.name == *alias));
    let clashed = clashed.map(|container| Refusal::Duplicate { subject: Subject::from(&container.id), by: nebts![Subject::from(&container.id), instanced.clone()] });
    NEVec::try_from_vec(clashed.collect()).map_or(Ok(()), |refused| Err(PlanError::Refused(refused)))?;
    let made = |(alias, Unit { name: _, command, env, user, port, volume, ready, stop, uploads }): (Name, Unit)| -> Result<Wanted, PlanError> {
        let Some(host_port) = ports.get(&port) else { return Err(PlanError::Unported { container: alias, port }) };
        let (exposed, container) = (format!("{port}/tcp"), name(project, &alias));
        let mounts = volume.map(move |target| vec![Mount { target: Some(target.to_owned()), source: Some(container), typ: Some(MountType::VOLUME), ..Mount::default() }]);
        let binding = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: Some(host_port.to_string()) };
        let files = uploads.iter().map(|Upload { path, uid, gid, bytes }| (path, uid, gid, hex::encode(bytes.expose_secret()))).collect::<Vec<_>>();
        let uploaded = (!files.is_empty()).then(move || serde_jcs::to_vec(&files).map(|bytes| (Label::Uploads, hex::encode(Hash::hash(&bytes))))).transpose()?;
        let labels = iter::chain([(Label::Session, session.to_owned()), (Label::Engine, env!("CARGO_PKG_VERSION").to_owned())], uploaded).map(|(key, value)| (key.to_string(), value));
        let base = ContainerCreateBody {
            env: Some(env.iter().map(|(variable, value)| format!("{variable}={}", value.expose_secret())).collect()),
            user: user.map(str::to_owned),
            exposed_ports: Some(vec![exposed.clone()]),
            labels: Some(labels.collect()),
            host_config: Some(HostConfig { mounts, port_bindings: Some(HashMap::from([(exposed, Some(vec![binding]))])), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let keep = Keep { start: Start::Manual, restart: Restart::Never, ready: Some(ready), stop, .. };
        let row = Container { id: Id { name: alias }, image: image.name.clone(), command: Some(command), lifetime: Lifetime::Ephemeral, keep, port: Some(port), on: (), .. };
        Ok(Wanted { started: true, routes: image.routes.clone(), uploads, ..created(project, &row, base, daemon.gateway, &image.digest, None)? })
    };
    Ok(Machine { units: aliased.into_nonempty_iter().map(made).collect::<Result<_, _>>()? })
}

pub fn image(member: Member, daemon: &Daemon) -> Result<Image, PlanError> {
    match pin(member) {
        Pin::Published { reference, digest: _ } => Ok(pulled(reference)),
        Pin::Built(Built { repositories, base, epoch, platforms, dockerfile }) => {
            let (_, digests) = platforms.iter().find(|(platform, _)| *platform == daemon.platform).ok_or_else(|| PlanError::Unbuilt { platform: daemon.platform.clone() })?;
            let held = stored(digests, daemon.store);
            let built = Route::Build { dockerfile, base, platform: daemon.platform.clone(), epoch, tag: repositories.first() };
            let routes = repositories.nonempty_iter().map(|repository| Route::Registry(format!("{repository}@{}", digests.manifest))).chain([built]).collect();
            Ok(Image { name: (*held).to_owned(), digest: (*held).to_owned(), routes })
        }
    }
}

pub fn tunnelled(backend: &Name, app: &Name, port: u16, digests: &Digests<String>, daemon: &Daemon) -> Result<Image, PlanError> {
    let held = stored(digests, daemon.store);
    let reference = format!("{}:{port}/{backend}/{app}@{}", Ipv4Addr::LOCALHOST, digests.manifest);
    daemon.loopback.ok_or(PlanError::Untunnelled).map(|()| Image { name: held.clone(), digest: held.clone(), routes: nev![Route::Registry(reference)] })
}

pub fn config_hash(body: &ContainerCreateBody) -> Result<String, PlanError> {
    let body = body.clone();
    let bytes = serde_jcs::to_vec(&ContainerCreateBody { labels: None, host_config: body.host_config.map(cleared), ..body })?;
    Ok(hex::encode(Hash::hash(&bytes)))
}

pub fn planned(
    project: &str,
    wanted: &[Wanted],
    parts: &[Machine<Wanted>],
    observed: &[ContainerInspectResponse],
    networks: &[Network],
    listed: &[ContainerSummary],
    volumes: &[Volume],
) -> Result<Steps, PlanError> {
    let network = network(project);
    let staged = iter::chain(wanted.iter().map(|row| (0, row)), parts.iter().flat_map(|part| part.units.iter().enumerate())).collect::<Vec<_>>();
    let names = staged.iter().map(|(_, row)| row.name.as_str()).collect::<BTreeSet<_>>();
    let foreign = |labels: Option<&HashMap<String, String>>| labelled(labels, Label::Project) != Some(project);
    let short = |id: Option<&String>| id.map(|held| held.get(..12).unwrap_or(held).to_owned());
    let mounted = staged.iter().flat_map(|(_, row)| row.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).map(move |mount| (mount, *row)));
    let mounted = mounted.filter(|(mount, _)| mount.typ == Some(MountType::VOLUME)).filter_map(|(mount, row)| Some((mount.source.as_deref()?, labelled(row.body.labels.as_ref(), Label::Name)?)));
    let mounted = mounted.collect::<BTreeMap<_, _>>();
    let holders = listed.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect::<HashMap<_, _>>();
    let existing = volumes.iter().map(|held| (held.name.as_str(), &held.labels)).collect::<HashMap<_, _>>();
    let occupied = names.iter().filter_map(|name| holders.get(name).filter(|held| foreign(held.labels.as_ref())).map(move |held| ((*name).to_owned(), Holder::Container(short(held.id.as_ref())))));
    let taken = networks.iter().filter(|held| !names.is_empty() && held.name.as_ref() == Some(&network.name) && foreign(held.labels.as_ref()));
    let taken = taken.map(|held| (network.name.clone(), Holder::Network(short(held.id.as_ref()))));
    let claimed = mounted.keys().filter(|volume| existing.get(*volume).is_some_and(|labels| foreign(Some(labels)))).map(|volume| ((*volume).to_owned(), Holder::Volume));
    let refused = occupied.chain(taken).chain(claimed).map(|(name, holder)| Held { name, holder }).collect();
    NEVec::try_from_vec(refused).map_or(Ok(()), |refused| Err(PlanError::Held(refused)))?;
    let ours = observed.iter().filter(|held| !foreign(inspected(held))).filter_map(|held| Some((named(held)?, held))).collect::<BTreeMap<_, _>>();
    let changed = |row: &Wanted| {
        let Some(held) = ours.get(row.name.as_str()) else { return Change::Create(row.clone()) };
        let keys = [Label::ConfigHash, Label::Image, Label::Lifetime, Label::Renew, Label::Time, Label::Uploads];
        let relabelled = keys.into_iter().any(move |key| labelled(row.body.labels.as_ref(), key) != labelled(inspected(held), key));
        let unset = HostConfig::default();
        match updated(row.body.host_config.as_ref().unwrap_or(&unset), held.host_config.as_ref().unwrap_or(&unset)).filter(move |_| !relabelled) {
            None => Change::Recreate(row.clone()),
            Some(None) => Change::Unchanged { name: row.name.clone() },
            Some(Some(body)) => Change::Update { name: row.name.clone(), body },
        }
    };
    let ordered = staged.iter().map(|(wave, row)| ((*wave, row.name.as_str()), changed(row))).collect::<BTreeMap<_, _>>();
    let creates = ordered.values().filter_map(|change| match change {
        Change::Create(made) | Change::Recreate(made) => Some(made),
        Change::Pull(_)
        | Change::CreateNetwork(_)
        | Change::RemoveNetwork { name: _ }
        | Change::CreateVolume { name: _, body: _ }
        | Change::Update { name: _, body: _ }
        | Change::Unchanged { name: _ }
        | Change::Remove { name: _ } => None,
    });
    let own = |row: &Wanted| Some(Image { name: row.body.image.clone()?, digest: labelled(row.body.labels.as_ref(), Label::Image)?.to_owned(), routes: row.routes.clone() });
    let helped = |row: &Wanted| row.helper.as_ref().filter(move |_| row.started).and_then(|helper| helper.image.as_deref()).map(pulled);
    let pulls = creates.flat_map(|row| iter::chain(own(row), helped(row))).map(|image| ((image.name.clone(), image.digest.clone()), image)).collect::<BTreeMap<_, _>>();
    let waves = ordered.into_iter().chunk_by(|((wave, _), _)| *wave).into_iter().map(|(_, wave)| wave.map(|(_, change)| change).collect()).collect();
    let identified = |identity: &str| Some(HashMap::from([(Label::Project.to_string(), project.to_owned()), (Label::Name.to_string(), identity.to_owned())]));
    let mounts = mounted.iter().filter(|(volume, _)| !existing.contains_key(*volume));
    let mounts = mounts.map(|(volume, identity)| Change::CreateVolume { name: (*volume).to_owned(), body: VolumeCreateRequest { labels: identified(identity), ..VolumeCreateRequest::default() } });
    let sessioned = ours.values().any(|held| labelled(inspected(held), Label::Session).is_some());
    let owned = networks.iter().filter(|held| !foreign(held.labels.as_ref())).filter_map(|held| held.name.clone());
    let (joined, unjoined) = owned.partition::<Vec<_>, _>(|name| (!names.is_empty() || sessioned) && *name == network.name);
    let bridged = (!names.is_empty() && joined.is_empty()).then_some(Change::CreateNetwork(network));
    let orphans = ours.iter().filter(|(name, held)| !names.contains(*name) && labelled(inspected(held), Label::Session).is_none()).map(|(name, _)| Change::Remove { name: (*name).to_owned() });
    let prepared = pulls.into_values().map(Change::Pull).chain(bridged).chain(mounts).chain(orphans).collect();
    Ok(Steps { prepared, waves, cleared: unjoined.into_iter().map(|name| Change::RemoveNetwork { name }).collect() })
}

#[must_use]
pub fn published(observed: &[ContainerInspectResponse]) -> BTreeSet<NonZero<u16>> {
    let bindings = observed.iter().flat_map(|held| held.host_config.iter().flat_map(|host| host.port_bindings.iter().flat_map(HashMap::values)));
    let ports = bindings.flatten().flatten().filter_map(|binding| binding.host_port.as_deref());
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A `HostPort` that reads as no port is Docker's draw of a create the engine never sends"))]
    ports.filter_map(|port| port.parse().ok()).collect()
}

fn created(project: &str, container: &Container<Keep>, base: ContainerCreateBody, gateway: Gateway, digest: &str, deadline: Option<Timestamp>) -> Result<Wanted, PlanError> {
    let Container { id, image, command, env, lifetime, keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within: stop } }, port, logs, on: () } = container;
    let (network, name) = (network(project).name, name(project, &id.name));
    let (renewal, auto_remove) = match lifetime {
        Lifetime::Ephemeral => (None, Some(true)),
        Lifetime::Expiring { time, renew } => (renew.map(|renew| (renew, time)), None),
        Lifetime::Stable => (None, None),
    };
    let (healthcheck, helper) = probe::gated(&name, ready.as_ref(), *port);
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
            restart_policy: Some(RestartPolicy { name: Some(policy), maximum_retry_count: Some(retries) }),
            auto_remove,
            log_config: Some(log_config(*logs)),
            network_mode: Some(network),
            extra_hosts,
            ..base.host_config.unwrap_or_default()
        }),
        ..base
    };
    let marked =
        [(Label::Project, project.to_owned()), (Label::Name, id.to_string()), (Label::ConfigHash, config_hash(&body)?), (Label::Image, digest.to_owned()), (Label::Lifetime, lifetime.to_string())];
    let renewed = renewal.into_iter().flat_map(|(renew, time)| [(Label::Renew, renew.to_string()), (Label::Time, time.to_string())]);
    let labels = iter::chain(marked, renewed).chain(deadline.map(|instant| (Label::Deadline, instant.to_string()))).map(|(key, value)| (key.to_string(), value));
    let started = match start {
        Start::Boot => true,
        Start::Login | Start::Manual => false,
    };
    Ok(Wanted {
        name,
        body: ContainerCreateBody { labels: Some(body.labels.into_iter().flatten().chain(labels).collect()), ..body },
        started,
        helper,
        routes: nev![Route::Registry(image.clone())],
        uploads: Vec::new(),
    })
}

fn pulled(reference: &str) -> Image {
    let digest = zirbana_catalog::digest(reference).unwrap_or(reference);
    Image { name: reference.to_owned(), digest: digest.to_owned(), routes: nev![Route::Registry(reference.to_owned())] }
}

const fn stored<D>(Digests { manifest, config }: &Digests<D>, store: Store) -> &D {
    match store {
        Store::Containerd => manifest,
        Store::Graph => config,
    }
}

fn named(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }

fn inspected(held: &ContainerInspectResponse) -> Option<&HashMap<String, String>> { held.config.as_ref()?.labels.as_ref() }

fn labelled(labels: Option<&HashMap<String, String>>, key: Label) -> Option<&str> { labels?.get(key.to_string().as_str()).map(String::as_str) }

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

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod access;
pub mod deadline;
pub mod guest;
mod probe;
