use core::hash::BuildHasher;
use core::net::{AddrParseError, IpAddr, Ipv4Addr};
use core::num::{NonZero, ParseIntError};
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use bollard_stubs::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerSummary, ContainerUpdateBody, EndpointSettings, HostConfig, HostConfigLogConfig, ImageInspect, Mount, MountType, Network,
    NetworkCreateRequest, NetworkInspect, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum, SystemInfo, SystemVersion, Volume, VolumeCreateRequest,
};
use hmac_sha256::Hash;
use itertools::{Either, Itertools as _};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator as _, NEBTreeSet, NEVec, NonEmptyIterator as _, nebts, nev};
use oci_spec::OciSpecError;
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::{Arch, Digest, Platform, PlatformBuilder};
use secrecy::ExposeSecret as _;
use zirbana_document::{
    Attempts, Category, Container, DOCKER_AUTH_CONFIG, Digests, Duration, Http, HttpPath, Id, ImageBuild, Kind, Lifetime, LifetimeDiscriminants, Logs, Member, Name, Os, Pin, Probe, Ready, Refusal,
    Registry, Restart, Routing, Secret, Service, Size, Start, Stop, Subject, Upload, interface, literal, pin,
};
use zirbana_plan::{EngineHome, Front, InstancePort, Keep, OWN, Own, kept};
use zirbana_types::{AuthConfig, AuthConfigError, Credential};

use crate::PlannerError;
use crate::error::{Held, Holder};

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
    Tree,
    Build,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    Containerd,
    Graph,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const HELPER: &str = "helper";

pub const HELPER_WITHIN: Duration = Duration::from_secs(NonZero::new(600).unwrap());

const SOCKET: &str = "/var/run/docker.sock";

const FORWARDED: &str = "sock/docker.sock";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    pub within: Duration,
    pub probe: Option<NEVec<String>>,
}

#[derive(Clone, PartialEq)]
pub struct Wanted {
    pub name: String,
    pub body: ContainerCreateBody,
    pub started: bool,
    pub gate: Option<Gate>,
    pub image: Image,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub name: String,
    pub digest: Digest,
    pub routes: NEVec<Route>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Signer {
    pub host: Registry,
    pub credential: Credential,
}

impl fmt::Debug for Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { host, credential: _ } = self;
        f.debug_struct("Signer").field("host", host).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pull {
    Anonymous { digest: Digest },
    Signed { digest: Digest, signer: Signer },
    Unauthorized { host: Registry },
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Route {
    #[display("{reference}{}", signer.iter().format_with("", |Signer { host, credential: _ }, write| write(&format_args!(" signed by {host}"))))]
    Registry { reference: String, signer: Option<Signer> },
    #[display("a build of {} for {}/{}", built.repositories.first(), platform.os(), platform.architecture())]
    Build { built: ImageBuild, platform: Platform },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gateway {
    Bridge(Ipv4Addr),
    Lima,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    pub platform: Platform,
    pub store: Store,
    pub loopback: bool,
    pub gateway: Gateway,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Project {
    #[display("{backend}.{environment}")]
    Backend { backend: Name, environment: Name },
    #[display("{}.{label}{}", zirbana_document::FIXTURE, own.iter().format_with("", |(pid, handle), write| write(&format_args!(".{pid}.{handle}"))))]
    Fixture { label: zirbana_document::Label, own: Option<(u32, u64)> },
    #[display("{}", HELPER)]
    Helper,
    #[display("registry")]
    Registry,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observed {
    pub containers: Vec<ContainerInspectResponse>,
    pub networks: Vec<Network>,
    pub listed: Vec<ContainerSummary>,
    pub volumes: Vec<Volume>,
}

#[derive(Debug)]
pub struct Formed<'record> {
    pub instance: Name,
    pub category: Category,
    pub member: Member,
    pub services: NEVec<Service>,
    pub ports: &'record BTreeMap<NonZero<u16>, NonZero<u16>>,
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

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Undigest {
    #[error(transparent)]
    Reference(#[from] ParseError),
    #[error("it names no digest")]
    Absent,
    #[error(transparent)]
    Digest(#[from] OciSpecError),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn endpoint(os: Os, home: EngineHome<'_>) -> PathBuf {
    match os {
        Os::Macos => kept(home, Own::Guest).join(FORWARDED),
        Os::Linux => PathBuf::from(SOCKET),
    }
}

#[must_use]
pub fn allocated(status: u16, message: &str) -> Option<NonZero<u16>> {
    let bound = message.strip_suffix(" failed: port is already allocated")?;
    let (_, address) = bound.rsplit_once("Bind for ")?;
    let (_, digits) = address.rsplit_once(':')?;
    match (status, digits.parse::<NonZero<u16>>()) {
        (500, Ok(port)) => Some(port),
        (_, Ok(_) | Err(ParseIntError { .. })) => None,
    }
}

#[must_use]
pub fn outdated(status: u16, message: &str) -> bool { status == 400 && message.strip_prefix("client version ").is_some_and(|rest| rest.contains(" is too new")) }

#[must_use]
pub fn project(backend: &Name, environment: &Name) -> Project { Project::Backend { backend: backend.clone(), environment: environment.clone() } }

#[must_use]
pub fn name(project: &Project, name: &Name) -> String { format!("{OWN}{project}.{name}") }

#[must_use]
pub fn network(project: &Project) -> NetworkCreateRequest {
    let sessioned = match project {
        Project::Fixture { label, own: _ } => vec![(Label::Session, label.to_string()), (Label::Engine, env!("CARGO_PKG_VERSION").to_owned())],
        Project::Backend { backend: _, environment: _ } | Project::Helper | Project::Registry => Vec::new(),
    };
    let labels = Some(iter::chain([(Label::Project, project.to_string())], sessioned).map(|(key, value)| (key.to_string(), value)).collect());
    NetworkCreateRequest { name: format!("{OWN}{project}"), driver: Some("bridge".to_owned()), labels, ..NetworkCreateRequest::default() }
}

#[must_use]
pub fn helper_labels(within: Duration) -> HashMap<String, String> { HashMap::from([(Label::Project.to_string(), Project::Helper.to_string()), (Label::Time.to_string(), within.to_string())]) }

#[must_use]
pub fn helper(probed: &str, within: Duration, probe: &NEVec<String>, left: core::time::Duration) -> ContainerCreateBody {
    const LOOP: &str = "end=$(($(date +%s)+$0)); until \"$@\"; do code=$?; [ $(date +%s) -lt $end ] || exit $code; sleep 1; done";
    let seconds = left.as_nanos().div_ceil(core::time::Duration::from_secs(1).as_nanos()).to_string();
    ContainerCreateBody {
        image: Some(probe::PIN.to_owned()),
        cmd: Some(iter::chain(["sh", "-c", LOOP, &seconds].map(str::to_owned), probe.iter().cloned()).collect()),
        labels: Some(helper_labels(within)),
        host_config: Some(HostConfig { network_mode: Some(format!("container:{probed}")), log_config: Some(log_config(Logs::default())), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}

pub(crate) fn log_config(Logs { max_size: Size(size), max_files }: Logs) -> HostConfigLogConfig {
    let options = [("max-size", size.to_string()), ("max-file", max_files.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", format!("{},{}", Label::Project, Label::Name))];
    let config = options.into_iter().map(|(option, value)| (option.to_owned(), value)).collect();
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(config) }
}

pub fn gateway(bridge: Option<NetworkInspect>) -> Result<Gateway, PlannerError> {
    let configs = bridge.and_then(|network| network.ipam?.config).into_iter().flatten();
    let address = configs.filter_map(|config| config.gateway).find_map(|stated| match stated.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => Some(Ok(address)),
        Ok(IpAddr::V6(_)) => None,
        Err(source) => Some(Err(PlannerError::Gateway(source))),
    });
    Ok(Gateway::Bridge(address.transpose()?.ok_or(PlannerError::Bridgeless)?))
}

pub fn daemon(version: SystemVersion, info: SystemInfo, gateway: Gateway) -> Result<Daemon, PlannerError> {
    const SNAPSHOTTER: [&str; 2] = ["driver-type", "io.containerd.snapshotter.v1"];
    let (system, architecture) = version.os.zip(version.arch).ok_or(PlannerError::Platformless)?;
    #[expect(clippy::expect_used, reason = "A platform builder given its operating system and architecture holds every field its build requires")]
    let platform = PlatformBuilder::default().os(system.as_str()).architecture(architecture.as_str()).build().expect("a platform of both fields");
    let store = if info.driver_status.iter().flatten().any(|pair| *pair == SNAPSHOTTER) { Store::Containerd } else { Store::Graph };
    let insecure = info.registry_config.and_then(|config| config.insecure_registry_cidrs).unwrap_or_default();
    let covers = |(block, length): (&str, &str)| match (block.parse::<Ipv4Addr>(), length.parse::<u32>()) {
        (Ok(start), Ok(prefix @ 0..=32)) => (u32::from(start) ^ u32::from(Ipv4Addr::LOCALHOST)).checked_shr(32 - prefix).is_none_or(|rest| rest == 0),
        (Ok(_), Ok(33..)) | (Err(AddrParseError { .. }), _) | (_, Err(ParseIntError { .. })) => false,
    };
    let loopback = insecure.iter().filter_map(|cidr| cidr.split_once('/')).any(covers);
    Ok(Daemon { platform, store, loopback, gateway })
}

pub fn wanted(
    project: &Project,
    container: &Container<Keep>,
    gateway: Gateway,
    image: &Image,
    now: Timestamp,
    observed: &[ContainerInspectResponse],
    records: &BTreeMap<String, deadline::Record>,
) -> Result<Wanted, PlannerError> {
    let named_as = name(project, container.id.name());
    let replaced = observed.iter().find(|held| named(held) == Some(named_as.as_str()));
    let held = replaced.and_then(|held| deadline::due(held.id.as_ref().and_then(|id| records.get(id)), inspected(held)));
    let deadline = match &container.lifetime {
        Lifetime::Expiring { time, renew: _ } => Some(held.map_or_else(|| now.checked_add(*time.as_ref()), Ok)?),
        Lifetime::Ephemeral | Lifetime::Stable => None,
    };
    created(project, container, ContainerCreateBody::default(), gateway, image, deadline, &nev![network(project).name])
}

pub fn parts(project: &Project, formed: Vec<Formed<'_>>, containers: &[Container<Keep>], daemon: &Daemon) -> Result<Vec<NEVec<Wanted>>, NEVec<PlannerError>> {
    let shared = network(project).name;
    let session = match project {
        Project::Fixture { label, own: _ } => label.to_string(),
        Project::Backend { backend: _, environment: _ } | Project::Helper | Project::Registry => project.to_string(),
    };
    let declared = containers.iter().map(|container| (container.id.name(), Subject::from(&container.id))).collect::<BTreeMap<_, _>>();
    let ported = formed.into_iter().map(|Formed { instance, category, member, services, ports }| {
        let role = (matches!(category, Category::ReverseProxy), interface(category).routing);
        let units = services.into_nonempty_iter().map(|unit| {
            let loopback = (!role.0).then(|| ports.get(&unit.port).copied().ok_or(unit.port)).transpose();
            suffixed(&instance, unit.name).map(|alias| (alias, unit, loopback))
        });
        let units = units.collect::<NEVec<_>>();
        (instance, role, member, units)
    });
    let ported = ported.collect::<Vec<_>>();
    let aliased = ported.iter().flat_map(|(instance, role, _, units)| units.iter().map(move |unit| (instance, *role, unit)));
    let (aliased, unaliased): (Vec<_>, Vec<_>) = aliased.map(|(instance, role, unit)| unit.as_ref().map(|(alias, held, loopback)| (instance, role, alias, held, loopback))).partition_result();
    let clashed = aliased.iter().filter_map(|(instance, _, alias, _, _)| Some((instance, declared.get(alias)?)));
    let clashed = clashed.map(|(instance, held)| Refusal::Duplicate { subject: held.clone(), by: nebts![held.clone(), Subject::Thing { kind: Kind::Instance, name: (*instance).clone() }] });
    let unported = aliased.iter().filter_map(|(_, _, alias, _, loopback)| loopback.as_ref().err().map(|port| InstancePort { instance: (*alias).clone(), port: *port }));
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
    let (images, unimaged): (Vec<_>, Vec<_>) = ported.iter().map(|(_, _, member, _)| image(*member, daemon)).partition_result();
    let failed = iter::chain(
        NEVec::try_from_vec(refused).map(|refusals| PlannerError::Plan(zirbana_plan::PlanError::Refused(refusals))),
        NEVec::try_from_vec(unported.collect()).map(|ports| PlannerError::Plan(zirbana_plan::PlanError::Unported { ports })),
    );
    NEVec::try_from_vec(failed.chain(unimaged).collect()).map_or(Ok(()), Err)?;
    let (flags, fronted) = zirbana_shares::traefik::fronted(fronts.iter().map(|(front, _)| front)).map_err(|source| NEVec::new(PlannerError::from(source)))?;
    let joined = NEVec::from((shared.clone(), fronts.iter().map(|(front, _)| name(project, front.name)).unique().collect()));
    let published = fronts.iter().map(|(front, held)| (front.port, *held)).collect::<Vec<_>>();
    let made = |instance: &Name, role: (bool, Routing), image: &Image, (alias, unit, loopback): (Name, Service, Result<Option<NonZero<u16>>, NonZero<u16>>)| -> Result<Wanted, PlannerError> {
        let Service { name: _, command, env, variables, user, port, volume, ready, stop, uploads } = unit;
        let held = loopback.map_err(|unheld| PlannerError::Plan(zirbana_plan::PlanError::Unported { ports: nev![InstancePort { instance: alias.clone(), port: unheld }] }))?;
        let (networks, bindings, added, uploads) = match role {
            (true, Routing::Direct | Routing::Proxied) => (joined.clone(), published.clone(), flags.as_slice(), iter::chain(uploads, [fronted.clone()]).collect()),
            (false, Routing::Proxied) => (nev![name(project, instance)], Vec::new(), [].as_slice(), uploads),
            (false, Routing::Direct) => (nev![shared.clone()], held.map(|bound| (port, bound)).into_iter().collect(), [].as_slice(), uploads),
        };
        let mut command = command;
        command.extend(added.iter().cloned());
        let container = name(project, &alias);
        let mounts = volume.map(|target| vec![Mount { target: Some(target.to_owned()), source: Some(container.clone()), typ: Some(MountType::VOLUME), ..Mount::default() }]);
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
        let id = Id::try_from(alias).map_err(|refusal| PlannerError::Plan(zirbana_plan::PlanError::Refused(nev![refusal])))?;
        let row = Container { id, image: (), command: Some(command), lifetime: Lifetime::Ephemeral, keep, port: Some(port), on: (), .. };
        Ok(Wanted { started: true, uploads, ..created(project, &row, base, daemon.gateway, image, None, &networks)? })
    };
    let machines = iter::zip(ported, &images).map(|((instance, role, _, units), image)| {
        let units =
            units.into_nonempty_iter().map(|unit| unit.map_err(|refusal| PlannerError::Plan(zirbana_plan::PlanError::Refused(nev![refusal]))).and_then(|unit| made(&instance, role, image, unit)));
        units.collect::<Result<NEVec<_>, _>>().map_err(NEVec::new)
    });
    machines.collect()
}

pub fn unit(project: &Project, instance: &Name, unit: Option<&str>) -> Result<String, Refusal> { suffixed(instance, unit).map(|called| name(project, &called)) }

pub fn containers(project: &Project, instance: &Name, services: &NEVec<Service>) -> Result<NEVec<String>, PlannerError> {
    let names = services.nonempty_iter().map(|held| unit(project, instance, held.name)).collect::<NEVec<_>>();
    let refused = names.iter().filter_map(|name| name.as_ref().err().cloned()).collect();
    NEVec::try_from_vec(refused).map_or(Ok(()), |refused| Err(PlannerError::Plan(zirbana_plan::PlanError::Refused(refused))))?;
    names.into_nonempty_iter().map(|name| name.map_err(|refusal| PlannerError::Plan(zirbana_plan::PlanError::Refused(nev![refusal])))).collect()
}

pub fn image(member: Member, daemon: &Daemon) -> Result<Image, PlannerError> {
    match pin(member) {
        Pin::Published { reference, digest } => Ok(referenced(reference, digest)),
        Pin::Built(built) => {
            let platform = &daemon.platform;
            let serves = |key: &str| key.split_once('/').is_some_and(|(os, arch)| *platform.os() == oci_spec::image::Os::from(os) && *platform.architecture() == Arch::from(arch));
            let (_, digests) = built.platforms.iter().find(|(key, _)| serves(key)).ok_or_else(|| PlannerError::Unbuilt { platform: Box::new(platform.clone()) })?;
            let held = *stored(digests, daemon.store);
            let registries = built.repositories.nonempty_iter().map(|repository| Route::Registry { reference: format!("{repository}@{}", digests.manifest), signer: None });
            let routes = registries.chain([Route::Build { built: built.clone(), platform: platform.clone() }]).collect();
            Ok(Image { name: held.to_owned(), digest: digested(held), routes })
        }
    }
}

pub fn tunnelled(backend: &Name, app: &Name, port: u16, digests: &Digests<Digest>, daemon: &Daemon) -> Result<Image, PlannerError> {
    let held = stored(digests, daemon.store);
    let reference = format!("{}:{port}/{backend}/{app}@{}", Ipv4Addr::LOCALHOST, digests.manifest);
    daemon.loopback.ok_or(PlannerError::Untunnelled).map(|()| Image { name: held.to_string(), digest: held.clone(), routes: nev![Route::Registry { reference, signer: None }] })
}

pub fn images<'reference, 'pull, R>(reads: R, decoded: Result<&AuthConfig, &AuthConfigError>) -> Result<HashMap<&'reference Reference, Image>, PlannerError>
where R: IntoIterator<Item = (&'reference Reference, &'pull Pull)> {
    let read = |reference: &Reference, digest: &Digest, signer: Option<&Signer>| Image {
        name: reference.to_string(),
        digest: digest.clone(),
        routes: nev![Route::Registry { reference: reference.to_string(), signer: signer.cloned() }],
    };
    let (images, unsigned) = reads.into_iter().partition_map::<HashMap<_, _>, Vec<_>, _, _, _>(|(reference, pull)| match pull {
        Pull::Anonymous { digest } => Either::Left((reference, read(reference, digest, None))),
        Pull::Signed { digest, signer } => Either::Left((reference, read(reference, digest, Some(signer)))),
        Pull::Unauthorized { host } => Either::Right((reference.clone(), host.clone())),
    });
    let Some(unsigned) = NEVec::try_from_vec(unsigned.into_iter().sorted_by_cached_key(|(reference, _)| reference.whole()).collect()) else { return Ok(images) };
    let unheld = |(reference, host): (Reference, Registry)| {
        let within = Box::new(Subject::Secret(Secret::Named(literal!(VariableName, DOCKER_AUTH_CONFIG))));
        Refusal::Unresolved { subject: Subject::Image(reference.to_string()), names: Subject::Registry(host), within }
    };
    Err(match decoded {
        Ok(AuthConfig { auths: _ }) => PlannerError::Plan(zirbana_plan::PlanError::Refused(unsigned.into_nonempty_iter().map(unheld).collect())),
        Err(error) => PlannerError::Unsigned { pulls: unsigned, source: error.clone() },
    })
}

pub fn registry(gateway: Gateway) -> Result<Wanted, PlannerError> {
    const PIN: &str = "ghcr.io/distribution/distribution:3.1.2@sha256:d106962e6fe3fa69c178cec77eeeee5edb626b8df6535b7bd6b95e658a0a5ca9";
    const DIGEST: &str = zirbana_document::digest(PIN).unwrap();
    const PORT: NonZero<u16> = NonZero::new(5000).unwrap();
    let (http, distribution) = (Http { port: PORT, path: const { HttpPath::from_static("/v2/") } }, literal!(Name, "distribution"));
    let exposed = format!("{PORT}/tcp");
    let binding = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: None };
    let store = Mount { target: Some("/var/lib/registry".to_owned()), source: Some(name(&Project::Registry, &distribution)), typ: Some(MountType::VOLUME), ..Mount::default() };
    let ports = HashMap::from([(exposed.clone(), Some(vec![binding]))]);
    let host_config = HostConfig { mounts: Some(vec![store]), port_bindings: Some(ports), ..HostConfig::default() };
    let base = ContainerCreateBody { exposed_ports: Some(vec![exposed]), host_config: Some(host_config), ..ContainerCreateBody::default() };
    let keep = Keep { start: Start::Boot, restart: Restart::Always, ready: Some(Ready::Probe { probe: Probe::Http(http), .. }), .. };
    let row = Container { id: Id::try_from(distribution).map_err(|refusal| PlannerError::Plan(zirbana_plan::PlanError::Refused(nev![refusal])))?, image: (), keep, port: Some(PORT), on: (), .. };
    created(&Project::Registry, &row, base, gateway, &referenced(PIN, DIGEST), None, &nev![network(&Project::Registry).name])
}

pub fn carries(held: &ImageInspect, image: &Image) -> Result<bool, PlannerError> {
    let refused = |found: &str, source: Undigest| PlannerError::Undigested { image: image.name.clone(), found: found.to_owned(), source };
    let id = held.id.as_deref().map(|id| id.parse::<Digest>().map_err(|source| refused(id, source.into())));
    let entries = held.repo_digests.iter().flatten().map(|entry| {
        let reference = entry.parse::<Reference>().map_err(|source| refused(entry, source.into()))?;
        let stated = reference.digest().ok_or_else(|| refused(entry, Undigest::Absent))?;
        stated.parse::<Digest>().map_err(|source| refused(entry, source.into()))
    });
    let digests = iter::chain(id, entries).collect::<Result<Vec<_>, _>>()?;
    Ok(digests.contains(&image.digest))
}

pub fn config_hash(body: &ContainerCreateBody) -> Result<String, PlannerError> {
    let body = body.clone();
    let bytes = serde_jcs::to_vec(&ContainerCreateBody { labels: None, host_config: body.host_config.map(cleared), ..body })?;
    Ok(hex::encode(Hash::hash(&bytes)))
}

pub fn planned(project: &Project, wanted: &[Wanted], parts: &[NEVec<Wanted>], observed: &Observed) -> Result<Steps, PlannerError> {
    let Observed { containers: observed, networks, listed, volumes } = observed;
    let staged = iter::chain(wanted.iter().map(|row| (0, row)), parts.iter().flat_map(|part| part.iter().enumerate())).collect::<Vec<_>>();
    let spelled = project.to_string();
    let names = staged.iter().map(|(_, row)| row.name.as_str()).collect::<BTreeSet<_>>();
    let joining =
        staged.iter().flat_map(|(_, row)| row.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flat_map(HashMap::keys)).map(move |joined| (joined.as_str(), *row)));
    let joining = joining.into_group_map();
    let projected = network(project);
    let known = BTreeMap::from([(projected.name.clone(), projected)]);
    let network_of = |joined: &str, rows: &[&Wanted]| {
        let shared = |key: Label| rows.iter().map(|row| labelled(row.body.labels.as_ref(), key)).all_equal_value().ok().flatten().map(|value| (key.to_string(), value.to_owned()));
        let labels = iter::chain([(Label::Project.to_string(), spelled.clone())], [Label::Session, Label::Engine].into_iter().filter_map(shared)).collect();
        known.get(joined).cloned().unwrap_or_else(|| NetworkCreateRequest { name: joined.to_owned(), driver: Some("bridge".to_owned()), labels: Some(labels), ..NetworkCreateRequest::default() })
    };
    let requests = joining.iter().map(|(joined, rows)| ((*joined).to_owned(), network_of(joined, rows))).collect::<BTreeMap<_, _>>();
    let foreign = |labels: Option<&HashMap<String, String>>| labelled(labels, Label::Project) != Some(spelled.as_str());
    let short = |id: Option<&String>| id.map(|held| held.get(..12).unwrap_or(held).to_owned());
    let mounted = staged.iter().flat_map(|(_, row)| row.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).map(move |mount| (mount, *row)));
    let mounted = mounted.filter(|(mount, _)| mount.typ == Some(MountType::VOLUME)).filter_map(|(mount, row)| Some((mount.source.as_deref()?, labelled(row.body.labels.as_ref(), Label::Name)?)));
    let mounted = mounted.collect::<BTreeMap<_, _>>();
    let holders = listed.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect::<HashMap<_, _>>();
    let existing = volumes.iter().map(|held| (held.name.as_str(), &held.labels)).collect::<HashMap<_, _>>();
    let occupied = names.iter().filter_map(|name| holders.get(name).filter(|held| foreign(held.labels.as_ref())).map(move |held| ((*name).to_owned(), Holder::Container(short(held.id.as_ref())))));
    let taken = networks.iter().filter(|held| foreign(held.labels.as_ref())).filter_map(|held| Some((held.name.clone().filter(|name| requests.contains_key(name))?, held)));
    let taken = taken.map(|(name, held)| (name, Holder::Network(short(held.id.as_ref()))));
    let claimed = mounted.keys().filter(|volume| existing.get(*volume).is_some_and(|labels| foreign(Some(labels)))).map(|volume| ((*volume).to_owned(), Holder::Volume));
    let refused = occupied.chain(taken).chain(claimed).map(|(name, holder)| Held { name, holder }).collect();
    NEVec::try_from_vec(refused).map_or(Ok(()), |refused| Err(PlannerError::Held(refused)))?;
    let ours = observed.iter().filter(|held| !foreign(inspected(held))).filter_map(|held| Some((named(held)?, held))).collect::<BTreeMap<_, _>>();
    let changed = |row: &Wanted| {
        let Some(held) = ours.get(row.name.as_str()) else { return Change::Create(row.clone()) };
        let keys = [Label::ConfigHash, Label::Image, Label::Lifetime, Label::Renew, Label::Time, Label::Session, Label::Engine, Label::Uploads];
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
    let helped = |row: &Wanted| row.gate.as_ref().filter(move |_| row.started).and_then(|gate| gate.probe.as_ref()).map(|_| referenced(probe::PIN, probe::DIGEST));
    let pulls = creates.flat_map(|row| iter::chain([row.image.clone()], helped(row)));
    let pulls =
        pulls.sorted_by(|left, right| (&left.name, left.digest.as_ref()).cmp(&(&right.name, right.digest.as_ref()))).dedup_by(|left, right| left.name == right.name && left.digest == right.digest);
    let waves = ordered.into_iter().chunk_by(|((wave, _), _)| *wave).into_iter().map(|(_, wave)| wave.map(|(_, change)| change).collect()).collect();
    let identified = |identity: &str| Some(HashMap::from([(Label::Project.to_string(), spelled.clone()), (Label::Name.to_string(), identity.to_owned())]));
    let mounts = mounted.iter().filter(|(volume, _)| !existing.contains_key(*volume));
    let mounts = mounts.map(|(volume, identity)| Change::CreateVolume { name: (*volume).to_owned(), body: VolumeCreateRequest { labels: identified(identity), ..VolumeCreateRequest::default() } });
    let sessioned = ours.values().filter(|held| labelled(inspected(held), Label::Session).is_some());
    let attached = sessioned.flat_map(|held| held.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys))).collect::<BTreeSet<_>>();
    let owned = networks.iter().filter(|held| !foreign(held.labels.as_ref())).filter_map(|held| held.name.clone()).collect::<BTreeSet<_>>();
    let unjoined = owned.iter().filter(|name| !requests.contains_key(*name) && !attached.contains(name)).map(|name| Change::RemoveNetwork { name: name.clone() }).collect();
    let bridged = requests.into_iter().filter(|(name, _)| !owned.contains(name)).map(|(_, asked)| Change::CreateNetwork(asked));
    let orphans = ours.iter().filter(|(name, held)| !names.contains(*name) && labelled(inspected(held), Label::Session).is_none()).map(|(name, _)| Change::Remove { name: (*name).to_owned() });
    let prepared = pulls.map(Change::Pull).chain(bridged).chain(mounts).chain(orphans).collect();
    Ok(Steps { prepared, waves, cleared: unjoined })
}

#[must_use]
pub fn published(observed: &[ContainerInspectResponse]) -> BTreeSet<NonZero<u16>> {
    let bindings = observed.iter().flat_map(|held| held.host_config.iter().flat_map(|host| host.port_bindings.iter().flat_map(HashMap::values)));
    let ports = bindings.flatten().flatten().filter_map(|binding| binding.host_port.as_deref());
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A `HostPort` that reads as no port is Docker's draw of a create the engine never sends"))]
    ports.filter_map(|port| port.parse().ok()).collect()
}

fn created<I>(
    project: &Project,
    container: &Container<Keep, (), I>,
    base: ContainerCreateBody,
    gateway: Gateway,
    image: &Image,
    deadline: Option<Timestamp>,
    networks: &NEVec<String>,
) -> Result<Wanted, PlannerError> {
    let Container { id, image: _, command, env, lifetime, keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within: stop } }, port: _, logs, on: () } = container;
    let name = name(project, id.name());
    let (renewal, auto_remove) = match lifetime {
        Lifetime::Ephemeral => (None, Some(true)),
        Lifetime::Expiring { time, renew } => (renew.map(|renew| (renew, time)), None),
        Lifetime::Stable => (None, None),
    };
    let (healthcheck, gate) = probe::gated(ready.as_ref());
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
        healthcheck,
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

fn suffixed(instance: &Name, unit: Option<&str>) -> Result<Name, Refusal> {
    match unit {
        None => Ok(instance.clone()),
        Some(suffix) => Name::try_new(format!("{instance}-{suffix}")),
    }
}

fn referenced(reference: &str, digest: &str) -> Image {
    Image { name: reference.to_owned(), digest: digested(digest), routes: nev![Route::Registry { reference: reference.to_owned(), signer: None }] }
}

#[expect(clippy::expect_used, reason = "Every digest a pin of this release names is `sha256:` and 64 lowercase hex digits, which `Digest` admits")]
fn digested(pinned: &str) -> Digest { pinned.parse().expect("a pinned digest") }

const fn stored<D>(Digests { manifest, config }: &Digests<D>, store: Store) -> &D {
    match store {
        Store::Containerd => manifest,
        Store::Graph => config,
    }
}

fn named(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }

fn inspected(held: &ContainerInspectResponse) -> Option<&HashMap<String, String>> { held.config.as_ref()?.labels.as_ref() }

pub(crate) fn labelled<S>(labels: Option<&HashMap<String, String, S>>, key: Label) -> Option<&str>
where S: BuildHasher {
    labels?.get(key.to_string().as_str()).map(String::as_str)
}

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
pub mod registry;
