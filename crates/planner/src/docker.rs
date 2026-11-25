//! Each container of `local` on Docker, over Docker's own models.
//!
//! Its name and create body, the containers and volume of a development part as a declared container takes them, the config hash and the
//! deadline its labels carry, the bridge network of its project, and the changes that bring what a driver observed to what is wanted, in the
//! steps that carry them out.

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

/// Each label key the engine writes on a Docker object, under `zirbana.` (decision 212), stated here alone.
pub const PROJECT: &str = "zirbana.project";
const NAME: &str = "zirbana.name";
const CONFIG_HASH: &str = "zirbana.config-hash";
const IMAGE: &str = "zirbana.image";
pub const LIFETIME: &str = "zirbana.lifetime";
pub const RENEW: &str = "zirbana.renew";
pub const TIME: &str = "zirbana.time";
pub const DEADLINE: &str = "zirbana.deadline";
/// The session label of an object a test process or an `up` holds, and the version of the engine whose session process holds it (decisions 248
/// and 361).
pub const SESSION: &str = "zirbana.session";
pub const ENGINE: &str = "zirbana.engine";
/// The hash of the files a part's container takes before its first start, which its create body never holds (open row 201).
const UPLOADS: &str = "zirbana.uploads";

/// The `zirbana.project` of a probe helper (decision 223).
pub const PROBE: &str = "probe";

/// One container as the driver creates it.
#[derive(Clone, PartialEq)]
pub struct Wanted {
    /// Docker's name for it, with no `/`.
    pub name: String,
    pub body: ContainerCreateBody,
    /// Whether `apply` starts it once created, which its `start` of `'boot'` states and `'manual'` leaves to a stated act (decision 405), an `up`
    /// that starts a part among them.
    pub started: bool,
    /// The create body of the helper that probes its `{ http }` or `{ tcp }` once it starts, where its `ready` is one (decision 223).
    pub helper: Option<ContainerCreateBody>,
    /// Each way Docker comes to hold the image its body names, tried in order: a pull of that image for a declared container (decision 217).
    pub routes: NEVec<Route>,
    /// Each file put into it once created and before its first start, a part's alone (decision 452).
    pub uploads: Vec<Upload>,
}

/// Each variable of its body by its name alone, since a part's hold the secrets of its instance, which `catalog::Server` shows by no `Debug`.
impl fmt::Debug for Wanted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, body, started, helper, routes, uploads } = self;
        let env = body.env.as_ref().map(|env| env.iter().map(|pair| format!("{}=[REDACTED]", pair.split_once('=').map_or(pair.as_str(), |(variable, _)| variable))).collect());
        let body = ContainerCreateBody { env, ..body.clone() };
        f.debug_struct("Wanted").field("name", name).field("body", &body).field("started", started).field("helper", helper).field("routes", routes).field("uploads", uploads).finish()
    }
}

/// An image a create names, which Docker holds where it holds that name with its id or a repository digest at `digest`, and the routes that
/// bring it, tried in order until one does (decision 482).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub name: String,
    pub digest: String,
    pub routes: NEVec<Route>,
}

/// One way Docker comes to hold an image.
#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Route {
    /// A pull of this reference.
    #[display("{_0}")]
    Registry(String),
    /// A build of a catalog member's Dockerfile for `platform`, tagged `tag`, on `base`, pulled first, under `epoch` as `SOURCE_DATE_EPOCH`,
    /// which reaches the pinned digest or is refused naming both (decision 482).
    #[display("a build of {tag} for {platform}")]
    Build { dockerfile: &'static str, base: &'static str, platform: String, epoch: u64, tag: &'static str },
}

/// What a Docker is to the image a part or an app runs there.
///
/// It holds the platform its containers run, as Docker writes one, the store that names its images, and whether it pulls over plain HTTP from
/// a registry on its own `127.0.0.1`, as the tunnelled registry serves (`DESIGN.md` section 09.2), which Moby does while `insecure-registries`
/// is unset or lists that address's range (`daemon/pkg/registry/config.go:142-153`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    pub platform: String,
    pub store: Store,
    pub loopback: bool,
}

/// A Docker that pulls over TLS alone from its loopback, where the tunnelled registry serves plain HTTP.
///
/// Docker 29.10.0 and later treat loopback so where `insecure-registries` lists anything without it, and its machine is refused at planning
/// (gap 04.10 row 04 of `research/phase-07-plan.md`).
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("its Docker lists `insecure-registries` without `127.0.0.0/8`, so it pulls no image from the tunnelled registry on its loopback: add `127.0.0.0/8` to that list and reload Docker")]
pub struct Untunnelled;

/// The image store of a Docker: containerd's, which names an image by its manifest's digest, or the graph driver's, which names it by its
/// config's, each refusing the other's (decision 482).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    Containerd,
    Graph,
}

/// A wanted name of a container, of the project's network, or of a part's volume that Docker holds under an object outside the project.
///
/// The engine neither removes nor renames that object, since it changes nothing it did not make (`DESIGN.md` section 13 and decision 435), and
/// its words name the holder's kind, since a part's volume and its container share one name (decision 270).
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
    /// Docker's name for the wanted object, with no `/`.
    pub name: String,
    pub holder: Holder,
}

/// What holds a wanted name outside the project.
///
/// A container or a network, with the first 12 digits of its id as Docker prints one where Docker gives one, or a volume, which Docker names by
/// its name alone and renames never.
#[derive(Debug, PartialEq, Eq)]
pub enum Holder {
    Container(Option<String>),
    Network(Option<String>),
    Volume,
}

/// What a development part refuses, or fails at.
#[derive(Debug, thiserror::Error)]
pub enum PartError {
    /// Each declared container of `local` under a name a container of the part takes, or a pooler's name that holds no name (decision 449).
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    /// A container port of the part the store kept no loopback port for, which the store draws before a part's first create (decision 360).
    #[error("the store keeps no loopback port for port {port} of `{container}`")]
    Unported { container: Name, port: NonZero<u16> },
    /// A built member's pin names no image of the platform of the Docker its part runs on.
    #[error("the catalog builds no image of `{platform}`")]
    Unbuilt { platform: String },
    /// A pin the catalog cannot read.
    #[error("the catalog's pin is unreadable")]
    Pin(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Hash(#[from] serde_json::Error),
}

/// What a plan does to one image, network, volume, or container, each `name` Docker's with no `/`.
#[derive(Debug, PartialEq)]
pub enum Change {
    /// The image a create runs, or the helper that probes it, which the driver brings by its routes where Docker holds it at no such digest.
    Pull(Image),
    CreateNetwork(NetworkCreateRequest),
    RemoveNetwork {
        name: String,
    },
    /// The volume a part's container mounts, where Docker holds none of its name, made before it (decision 457), its body naming no volume.
    CreateVolume {
        name: String,
        body: VolumeCreateRequest,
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

/// The changes of a plan of `local` in the steps of decisions 399 and 460, each run after the one before it ends.
#[derive(Debug, Default, PartialEq)]
pub struct Steps {
    /// Each pull a create runs, the project's network where one wanted container joins it and Docker holds none, each part's volume Docker holds
    /// none of, and the removal of each container of the project that no row wants and no session holds, which frees its name.
    pub prepared: Vec<Change>,
    /// The create, recreate, or update of each declared container and each part's server, or that it stays as it is.
    pub wanted: Vec<Change>,
    /// The same of each part's pooler, once its server is ready, since `PgBouncer`'s `auth_query` needs it (decision 460).
    pub pooled: Vec<Change>,
    /// The removal of each network of the project that no wanted container joins, once nothing of the project is attached to it.
    pub cleared: Vec<Change>,
}

/// The name and create body of one resolved container of the Docker project `project` over the fields of `base` it leaves, pulled at `digest`.
///
/// It takes the defaults of `DESIGN.md` sections 07.1 and 08.2, and a declared container passes an empty `base`, a part the fields no row states.
///
/// A `deadline`, which `carried` gives an expiring container, is its label `zirbana.deadline` in RFC 3339 in UTC (decision 226), and a stated
/// `renew` takes its time beside it as `zirbana.time` in jiff's friendly form, which a sweep renews by (decision 212). Its `ready` gates it as
/// `probe::gated` states, and the variables and labels of `base` come before its own.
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

/// The Docker project a part is created in, and the session label that holds the part.
///
/// The project names its containers, network, and volume: a development part's `<backend>.local` is both, and a fixture's server is of
/// `fixture.<label>` under its test runner's label (decisions 361 and 476).
#[derive(Debug, Clone, Copy)]
pub struct Project<'project> {
    pub name: &'project str,
    pub session: &'project str,
}

/// The containers of the part `instance` of a member on this computer in a Docker project, created from its `image`.
///
/// Each is what `wanted` gives a declared container of its name, held by the project's session label.
///
/// Each reads the secrets its `machine` holds, takes the files it reads at its first start under the label `zirbana.uploads`, SHA-256 over the
/// RFC 8785 array of each file's path, owner, and bytes in hex, since no create body holds them and a file a newer catalog writes recreates it
/// (open row 201), and publishes the loopback port the store kept for its container port, which the store draws before a first create, so a
/// port it lacks refuses the part (decisions 213, 254, 269, 270, 284, 360 to 362, and 452).
///
/// A part is kept as a development part is, `'manual'`, `'never'`, and ephemeral, so Docker removes it at its stop and keeps its volume, and the
/// `up` or `exec` whose session label it holds starts it (section 08.2 kept thing 08, decisions 336 and 361). Its server keeps its data in the
/// volume of its own name, and each container publishes its port on loopback at its kept port (finding 4.3 of
/// `research/behind/docker-api-150-newest.md`), so each create of a part sends one body. A declared container under the name of its server or of
/// its pooler, `<instance>-pgbouncer`, refuses it (decisions 449 and 460).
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
            // `wanted` leaves out a list that holds no variable.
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

/// The image a part of `member` runs on a Docker of `daemon`, by its pin (decisions 482 and 524).
///
/// Its project's image is pulled from its one registry and created by its reference. This repository's is created from the digest the Docker's
/// store names its platform's image by, pulled by its manifest's digest from each repository in turn, and else built from the catalog's
/// Dockerfile, which reaches that digest.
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

/// The image of `app` of `backend` a Docker of `daemon` pulls from the tunnelled registry at `port` of its loopback.
///
/// Its SSH connection forwards that port to the registry on the deploying computer (`DESIGN.md` section 09.2). It is pulled as
/// `127.0.0.1:<port>/<backend>/<app>@<manifest digest>` and held under the digest the Docker's store names it by, so a create naming that
/// digest names no port, which differs per connection (gap 04.10 row 02 of `research/phase-07-plan.md`), and a Docker that pulls no plain HTTP
/// from loopback is refused.
pub fn tunnelled(backend: &Name, app: &Name, port: u16, digests: &Digests<String>, daemon: &Daemon) -> Result<Image, Untunnelled> {
    let Digests { manifest, config } = digests;
    let id = match daemon.store {
        Store::Containerd => manifest,
        Store::Graph => config,
    };
    let reference = format!("127.0.0.1:{port}/{backend}/{app}@{manifest}");
    daemon.loopback.ok_or(Untunnelled).map(|()| Image { name: id.clone(), digest: id.clone(), routes: nev![Route::Registry(reference)] })
}

/// The image of a pin of one registry, pulled by the reference it names and held at the digest after its one `@` (decision 217): a published
/// member's and the probe helper's.
fn pulled(reference: &str) -> Image {
    let digest = reference.rsplit_once('@').map_or(reference, |(_, digest)| digest);
    Image { name: reference.to_owned(), digest: digest.to_owned(), routes: nev![Route::Registry(reference.to_owned())] }
}

/// The deadline `wanted` takes for a container at `now`, none where it is not expiring.
///
/// It is the `zirbana.deadline` label of the container Docker holds under its name where that label reads as an RFC 3339 instant, since a recreate
/// must not extend a lifetime (decision 226), and `now` plus its time otherwise, for a create and for a held container made expiring from stable or
/// labelled by another writer (decision 432).
pub fn carried(backend: &Name, container: &Container<Keep>, observed: &[ContainerInspectResponse], now: Timestamp) -> Result<Option<Timestamp>, jiff::Error> {
    let Lifetime::Expiring { time, renew: _ } = &container.lifetime else { return Ok(None) };
    let name = name(&project(backend), &container.id.name);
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
    serde_jcs::to_vec(&ContainerCreateBody { labels: None, host_config: body.host_config.map(cleared), ..body }).map(|bytes| hex::encode(Hash::hash(&bytes)))
}

/// The bridge network of a Docker project, labelled by its project alone (decisions 213 and 216).
#[must_use]
pub fn network(project: &str) -> NetworkCreateRequest {
    let labels = Some(HashMap::from([(PROJECT.to_owned(), project.to_owned())]));
    NetworkCreateRequest { name: format!("zirbana.{project}"), driver: Some("bridge".to_owned()), labels, ..NetworkCreateRequest::default() }
}

/// The changes that bring what a driver observed of a Docker project to what is wanted of its declared containers and its parts (decisions
/// 213, 218, 219, 380, 435, 457, 458, and 460).
///
/// `listed` holds every container Docker holds under a name of the project, labelled or not, `networks` every network, and `volumes` every
/// volume under a name of the project, and a wanted name one of them holds outside the project fails the plan, the network's name where a
/// container joins it and a volume's where a container mounts it, while a container of `observed` outside the project is neither kept nor
/// removed, and one a session holds is left to its session.
///
/// A held container differs by its labels or by a resource no update clears, which recreates it, or by its restart policy or a resource an update
/// sets, which an update changes in place. Each create pulls its image at its digest, and the helper that probes a container `apply` starts at
/// the digest of its pin, once per image and digest in their order (rule 11 of `STANDARD.md` section 02). Each volume a wanted container mounts
/// where Docker holds none is made, labelled by its project and its container's identity alone (decision 216), and the network a container a
/// session holds joins stays while it does (decision 458).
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
    // Each volume a wanted container mounts, in byte order of names, with the identity of the container that mounts it (decisions 216 and 270).
    let mounted = every.iter().flat_map(|row| row.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).map(move |mount| (mount, row)));
    let mounted = mounted.filter(|(mount, _)| mount.typ == Some(MountType::VOLUME)).filter_map(|(mount, row)| Some((mount.source.as_deref()?, row.body.labels.as_ref()?.get(NAME)?)));
    let mounted = mounted.collect::<BTreeMap<_, _>>();
    // A listed container under each name it answers to, and a volume under its own.
    let holders = listed.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect::<HashMap<_, _>>();
    let stored = volumes.iter().map(|held| (held.name.as_str(), &held.labels)).collect::<HashMap<_, _>>();
    let occupied =
        every.iter().filter_map(|row| holders.get(row.name.as_str()).filter(|held| foreign(held.labels.as_ref())).map(|held| (row.name.as_str(), Holder::Container(short(held.id.as_ref())))));
    let taken = networks.iter().filter(|held| !every.is_empty() && held.name.as_ref() == Some(&network.name) && foreign(held.labels.as_ref()));
    let taken = taken.map(|held| (network.name.as_str(), Holder::Network(short(held.id.as_ref()))));
    let kept = mounted.keys().filter(|volume| stored.get(*volume).is_some_and(|labels| foreign(Some(labels)))).map(|volume| (*volume, Holder::Volume));
    let refused = occupied.chain(taken).chain(kept).map(|(name, holder)| HeldError { name: name.to_owned(), holder });
    refused.try_into_nonempty_iter().map(NonEmptyIterator::collect::<NEVec<_>>).map_or(Ok(()), Err)?;
    // Each container of the project by its name, in byte order of names (rule 11 of `STANDARD.md` section 02).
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

/// Each loopback port a held container publishes, which a bind finds taken while it runs, so the store keeps it (decision 459).
#[must_use]
pub fn published(observed: &[ContainerInspectResponse]) -> BTreeSet<u16> {
    let bindings = observed.iter().flat_map(|held| held.host_config.iter().flat_map(|host| host.port_bindings.iter().flat_map(HashMap::values)));
    let ports = bindings.flatten().flatten().filter_map(|binding| binding.host_port.as_deref());
    #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A `HostPort` that reads as no port is Docker's draw of a create the engine never sends"))]
    ports.filter_map(|port| port.parse().ok()).collect()
}

/// Docker's `json-file` driver, which every container and helper states (decisions 211 and 581).
///
/// Its file rotates at the size a daemon's log rotates at unless stated and keeps five, as `tend` keeps `<name>.log` and four more, so a
/// container's own lines alone outrun a Collector that lags, uncompressed, since `file_log` reads a rotated file to its end. Each line carries
/// the container's name as its `tag` and its project and identity labels, by which a Collector keeps its own backend's records (decision 581).
pub(crate) fn logs() -> HostConfigLogConfig {
    let Logs { max_size: Size(size) } = Logs::default();
    let options = [("max-size", size.to_string()), ("max-file", 5.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", [PROJECT, NAME].join(","))];
    let config = options.into_iter().map(|(option, value)| (option.to_owned(), value)).collect();
    HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(config) }
}

/// `<backend>.local`, the project of a backend's `local` and the session label `up` and `exec` hold its parts under (decisions 212 and 361).
#[must_use]
pub fn project(backend: &Name) -> String { format!("{backend}.local") }

/// Docker's name for a container of the Docker project `project` named `name`, `zirbana.<project>.<name>`, and for the volume of a part's server
/// of that name (decisions 213 and 270).
#[must_use]
pub fn name(project: &str, name: &Name) -> String { format!("zirbana.{project}.{name}") }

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
