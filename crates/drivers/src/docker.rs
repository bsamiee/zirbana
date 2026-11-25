//! The Docker driver, row 01 of `docs/ARCHITECTURE.md` section 02.2.
//!
//! Docker's API goes through `bollard`'s custom transport with no feature of its own, and `BuildKit`'s controller over gRPC, each request on a
//! stream of its own to the one daemon.

use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::HashMap;
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;

use bollard::errors::Error;
use bollard::models::{
    ContainerCreateResponse, ContainerInspectResponse, ContainerSummary, ImageInspect, Network, NetworkCreateRequest, NetworkCreateResponse, SystemInfo, SystemVersion, Volume, VolumeCreateRequest,
    VolumeListResponse,
};
use bollard::query_parameters::{
    CreateContainerOptions, CreateImageOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RenameContainerOptions, UploadToContainerOptions,
    WaitContainerOptions,
};
use bollard::{API_DEFAULT_VERSION, BollardRequest, body_full};
use futures::{TryStreamExt as _, future, stream};
use hyper::client::conn::http1;
use hyper::header::{HOST, HeaderValue};
use hyper::http::uri::PathAndQuery;
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio_util::either::Either;
use zirbana_planner::access::{RELEASE, SCRIPT, SCRIPT_SHA256, Unregrouped, outdated};
use zirbana_planner::deadline::RenewalError;
use zirbana_planner::docker::{Change, Daemon, Image, Route, Store, Untunnelled, Wanted, network, project};
use zirbana_types::Name;

use self::probe::{Unready, ready};
use self::solve::solved;
use crate::fetch::Unfetched;
use crate::ssh::{self, Machine, MachineError};

pub mod access;
pub mod context;
pub mod deadline;
pub mod guest;
pub mod probe;
pub mod registry;
pub mod removal;
pub mod solve;

/// What Docker refuses the engine or fails at, and what keeps the engine from Docker on Linux.
#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    /// Docker is older than the API version the engine names, which a Mac's guest meets as a planned restart at the release the engine pins
    /// (decision 429) and a Linux computer's owner with the command that installs that release from the script it pins (decisions 200 and 203).
    #[error(
        "{message}, and `curl -fsSL {SCRIPT} -o install.sh && echo '{SCRIPT_SHA256}  install.sh' | sha256sum -c && \
         sudo sh install.sh --version {RELEASE}` installs Docker {RELEASE}, the release the engine pins"
    )]
    Outdated { message: String },
    /// A pull of an image by its tag gave another digest than the plan's, since the tag moved after `plan` read it (decision 217).
    #[error("`{image}` is no longer at {digest}, the digest `plan` read for it")]
    Moved { image: String, digest: String },
    /// A build of a catalog member's image that reached another digest than its pin's, which a changed or lost input of its Dockerfile gives,
    /// since every input is pinned (decision 482).
    #[error("the build reached {built}, where the catalog's pin names {pinned}")]
    Unreproduced { built: String, pinned: String },
    /// A reference whose registry Docker could not reach or read, its digest at `plan` (decision 402) or its image at a pull of one route.
    #[error("Docker could not read `{image}` from its registry")]
    Registry { image: String, source: Error },
    /// Docker's answer lacks a value its API requires: an image's digest from its registry, a container's id, its stats, a helper's exit, or a
    /// build's image.
    #[error("Docker answered of `{subject}` with no value its API requires")]
    Unanswered { subject: String },
    /// A container started and not ready, which `apply` leaves as it is (decision 411).
    #[error("`{name}` is not ready by its `keep.ready`: {reason}")]
    Unready { name: String, reason: Unready },
    /// An expiring container's deadline file, which a renewal could not read or write (decision 226).
    #[error("the deadline file `{}`", file.display())]
    Record { file: PathBuf, source: io::Error },
    #[error(transparent)]
    Renewal(#[from] RenewalError),
    #[error("could not fetch Docker's install script")]
    Fetch(#[from] Unfetched),
    /// A step of Docker's install on Linux, `sudo -n` among them where no terminal can take a password (decision 418).
    #[error("{command} ended with {status}")]
    Ended { command: String, status: ExitStatus },
    #[error("could not reach `{}`", socket.display())]
    Unreached { socket: PathBuf, source: io::Error },
    /// A socket present on Linux with no daemon behind it (decision 417).
    #[error("no daemon answers `{}`: `sudo systemctl enable --now docker.socket` starts Docker", socket.display())]
    Stopped { socket: PathBuf },
    /// A socket that refuses this process, which is not run again under group `docker` (decision 204).
    #[error("`{}` refuses this process", socket.display())]
    Refused { socket: PathBuf, source: Unregrouped },
    #[error("user id {uid} of this process names no user of `/etc/passwd`")]
    Nameless { uid: u32 },
    /// A base's tool that ended with a status other than 0 in a container of its image, with what it printed to its standard error.
    #[error("`{command}` ended with status {code} in a container of `{image}`: {said}")]
    Evaluated { image: String, command: String, code: i64, said: String },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Machine(Box<MachineError>),
    #[error(transparent)]
    Untunnelled(#[from] Untunnelled),
    /// A build `BuildKit` refused or failed, a wrong checksum of its snapshot's commit among them, boxed, since gRPC's status holds its metadata.
    #[error("BuildKit failed the build of `{name}`")]
    Built { name: String, source: Box<tonic::Status> },
    /// The HTTP/2 connection of a build's gRPC call to Docker.
    #[error(transparent)]
    Connection(#[from] hyper::Error),
    #[error(transparent)]
    Docker(Error),
}

/// A machine's failure, boxed, since it holds the command it ran and both of its streams' text.
impl From<MachineError> for DriverError {
    fn from(value: MachineError) -> Self { Self::Machine(Box::new(value)) }
}

/// The engine's transport names `bollard`'s one version on every request, which an older daemon's refusal names.
impl From<Error> for DriverError {
    fn from(value: Error) -> Self {
        match value {
            Error::DockerResponseServerError { status_code, message } if outdated(status_code, &message) => Self::Outdated { message },
            source => Self::Docker(source),
        }
    }
}

/// A change that fails once or more, as a probe and the removal of its helper both fail.
impl From<DriverError> for NEVec<DriverError> {
    fn from(value: DriverError) -> Self { Self::new(value) }
}

/// A Docker the engine reaches: its API, which a call of `bollard` reads through `Deref`, and the daemon each of its requests dials, which a
/// build's gRPC call dials too.
#[derive(Debug, Clone, derive_more::Deref)]
pub struct Docker {
    #[deref]
    api: bollard::Docker,
    reach: Reach,
}

impl Docker {
    /// This Docker with each request of its API bounded by `timeout`, its daemon the same.
    #[must_use]
    pub fn with_timeout(self, timeout: Duration) -> Self { Self { api: self.api.with_timeout(timeout), ..self } }
}

/// Where a Docker answers: this computer's at its socket, or a machine's over its one connection.
#[derive(Debug, Clone)]
enum Reach {
    Socket(Arc<Path>),
    Machine(Machine),
}

/// Docker at a Unix socket, each request on a connection of its own (decision 395), within `bollard`'s 120 seconds (decision 397).
pub fn reached(socket: &Path) -> Result<Docker, Error> { transported(Reach::Socket(socket.into())) }

/// Docker on a machine, each request on a stream of its own over the machine's one connection (decisions 202 and 395).
pub fn dialed(machine: &Machine) -> Result<Docker, Error> { transported(Reach::Machine(machine.clone())) }

/// A stream of one request to the Docker `reach` names: a connection to its socket, or `docker system dial-stdio` on the machine.
async fn opened(reach: &Reach) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DriverError> {
    match reach {
        Reach::Socket(socket) => UnixStream::connect(socket).await.map(Either::Left).map_err(|source| DriverError::Unreached { socket: socket.to_path_buf(), source }),
        Reach::Machine(machine) => Ok(Either::Right(ssh::dial_stdio(machine).await.map_err(MachineError::from)?)),
    }
}

/// Docker through `bollard`'s custom transport, each request on the stream `reach` opens.
///
/// `bollard` 0.21.1 hands a custom transport the URI it built with its version dropped, so the transport writes each request in origin form
/// as `/v1.53<path>` from `bollard`'s own version and adds the `Host` Moby's client sends to a local socket, which Docker requires (decision
/// 202). A request modifier returns no error, and that URI is built fallibly, so both sit in the transport. Its connection serves an upgrade,
/// as an attached exec asks.
fn transported(reach: Reach) -> Result<Docker, Error> {
    const HOST_NAME: &str = "api.moby.localhost";
    let dialing = reach.clone();
    let transport = move |request: BollardRequest| {
        let dialed = dialing.clone();
        async move {
            let (mut head, body) = request.into_parts();
            head.uri = Uri::try_from(format!("/v{API_DEFAULT_VERSION}{}", head.uri.path_and_query().map_or("/", PathAndQuery::as_str)))?;
            head.headers.insert(HOST, HeaderValue::from_static(HOST_NAME));
            let (mut sender, connection) = http1::handshake(TokioIo::new(opened(&dialed).await.map_err(io::Error::other)?)).await?;
            #[cfg_attr(dylint_lib = "rasm_lints", expect(detached_task, reason = "It ends once its sender and the body bollard reads both drop"))]
            tokio::spawn(connection.with_upgrades());
            Ok(sender.send_request(Request::from_parts(head, body)).await?)
        }
    };
    let api = bollard::Docker::connect_with_custom_transport(transport, Some(format!("http://{HOST_NAME}")), 120, API_DEFAULT_VERSION)?;
    Ok(Docker { api, reach })
}

/// Each container of a backend's `local`, every network Docker holds, every container Docker holds under a name of its project, and every
/// volume whose name holds the project's.
///
/// The containers are found by the label of the project's network, its project label alone, which each container of the project also holds
/// (decisions 212 and 216), and one that removes itself between the listing and its inspection is gone. Every network is listed, a daemon holding
/// few, so the planner reads both the project's and a network of its name another writer made (decision 435). The third is listed by name,
/// labelled or not, with no inspect: Docker reads a name filter as a pattern, where `.` stands for any character, so that listing holds each name
/// of the project, and the planner compares whole names. Docker reads a volume's name filter as text the name holds, labelled or not, so the
/// planner refuses a part's volume another writer made (decision 435). The four listings run at once.
pub async fn observed(docker: &Docker, backend: &Name) -> Result<(Vec<ContainerInspectResponse>, Vec<Network>, Vec<ContainerSummary>, Vec<Volume>), DriverError> {
    let NetworkCreateRequest { name, labels, .. } = network(&project(backend));
    let listed = async |filter: &str, values: Vec<String>| {
        let filters = Some(HashMap::from([(filter.to_owned(), values)]));
        docker.list_containers(Some(ListContainersOptions { all: true, filters, ..ListContainersOptions::default() })).await
    };
    let inspected = async {
        let labelled = listed("label", labels.into_iter().flatten().map(|(key, value)| format!("{key}={value}")).collect()).await?;
        let ids = labelled.into_iter().map(|held| held.id.ok_or_else(|| DriverError::Unanswered { subject: held.names.unwrap_or_default().join(", ") }));
        stream::iter(ids).try_filter_map(async |id| Ok(gone(docker.inspect_container(&id, None).await)?)).try_collect().await
    };
    let volumes = docker.list_volumes(Some(ListVolumesOptions { filters: Some(HashMap::from([("name".to_owned(), vec![format!("{name}.")])])) }));
    let (containers, named, networks, volumes) = future::join4(inspected, listed("name", vec![format!("^/{name}.")]), docker.list_networks(None::<ListNetworksOptions>), volumes).await;
    let VolumeListResponse { volumes, warnings: _ } = volumes?;
    Ok((containers?, networks?, named?, volumes.unwrap_or_default()))
}

/// The digest an image reference names: its pin's own, or the one the registry resolves its tag to at `plan` (decision 217).
///
/// A reference holds its pin after its one `@`, which no name or tag holds. A failure of the registry's answer names the reference, and an older
/// daemon's refusal stays its own.
pub async fn digest(docker: &Docker, image: &str) -> Result<String, DriverError> {
    match image.rsplit_once('@') {
        Some((_, digest)) => Ok(digest.to_owned()),
        None => match docker.inspect_registry_image(image, None).await {
            Ok(inspected) => inspected.descriptor.digest.ok_or_else(|| DriverError::Unanswered { subject: image.to_owned() }),
            Err(Error::DockerResponseServerError { status_code, message }) if outdated(status_code, &message) => Err(DriverError::Outdated { message }),
            Err(source) => Err(DriverError::Registry { image: image.to_owned(), source }),
        },
    }
}

/// The platform a Docker runs its containers on and the store that names its images, which a part's image is chosen by (decision 482).
///
/// Docker's version names its platform, and its containerd image store reports one pair of its driver's status, the snapshotter it runs on,
/// where the graph driver's reports its own (Docker 29.5.2's `[["driver-type", "io.containerd.snapshotter.v1"]]`, read). Its registry configuration
/// lists each range it pulls plain HTTP from, as Moby parsed and masked each one (`daemon/pkg/registry/config.go:181-184`), which names whether
/// `127.0.0.1` is among them.
pub async fn daemon(docker: &Docker) -> Result<Daemon, DriverError> {
    let (version, info) = future::join(docker.version(), docker.info()).await;
    let SystemVersion { os, arch, .. } = version?;
    #[cfg_attr(
        dylint_lib = "rasm_lints",
        expect(empty_string_default, reason = "Moby sets both from Go's runtime on every daemon, and a platform of empty text is one the pin builds no image of, which `image` refuses")
    )]
    let platform = format!("{}/{}", os.unwrap_or_default(), arch.unwrap_or_default());
    let SystemInfo { driver_status, registry_config, .. } = info?;
    let snapshotted = driver_status.iter().flatten().any(|pair| matches!(pair, [key, value] if key == "driver-type" && value == "io.containerd.snapshotter.v1"));
    let insecure = registry_config.and_then(|config| config.insecure_registry_cidrs).unwrap_or_default();
    let loopback = insecure.iter().filter_map(|cidr| cidr.split_once('/')).any(|(network, prefix)| match (network.parse::<Ipv4Addr>(), prefix.parse::<u32>()) {
        // The addresses of the range share its first `prefix` bits, and a shift by 32 for a prefix of 0 leaves none to compare.
        (Ok(network), Ok(prefix @ 0..=32)) => (u32::from(network) ^ u32::from(Ipv4Addr::LOCALHOST)).checked_shr(32 - prefix).is_none_or(|differing| differing == 0),
        (_, _) => false,
    });
    Ok(Daemon { platform, store: if snapshotted { Store::Containerd } else { Store::Graph }, loopback })
}

/// Pulls `reference` for `platform`, or for every platform where none is named, its failure the registry's and an older daemon's refusal its own.
///
/// A reference that names neither a tag nor a digest is pulled at `latest`, since Docker pulls every tag of one otherwise (moby
/// `api/swagger.yaml`, `fromImage`).
pub(crate) async fn pulled(docker: &Docker, reference: &str, platform: Option<&str>) -> Result<(), DriverError> {
    let tag = (!reference.rsplit_once('/').map_or(reference, |(_, last)| last).contains([':', '@'])).then(|| "latest".to_owned());
    let options = CreateImageOptions { from_image: Some(reference.to_owned()), tag, ..CreateImageOptions::default() };
    let options = match platform {
        Some(platform) => CreateImageOptions { platform: platform.to_owned(), ..options },
        None => options,
    };
    docker.create_image(Some(options), None, None).try_for_each(async |_| Ok(())).await.map_err(|source| match source {
        Error::DockerResponseServerError { status_code, message } if outdated(status_code, &message) => DriverError::Outdated { message },
        source => DriverError::Registry { image: reference.to_owned(), source },
    })
}

/// The container Docker holds under `name`, or none (decision 476).
pub async fn inspected(docker: &Docker, name: &str) -> Result<Option<ContainerInspectResponse>, DriverError> { Ok(gone(docker.inspect_container(name, None).await)?) }

/// A call on an object Docker answers 404, which finds the object gone already, as a container with `AutoRemove` is once it stops.
pub(crate) fn gone<T>(call: Result<T, Error>) -> Result<Option<T>, Error> {
    match call {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(None),
        call => call.map(Some),
    }
}

/// Logs each warning Docker answered a create of `name` with as an event at warn, and fails nothing by it, since Docker warns of a limit it
/// discards where the kernel lacks its control (`moby daemon/daemon_unix.go:404-450`), and a field a guest system lacks is refused at planning by
/// name (`DESIGN.md` section 07.1).
fn warned(name: &str, warnings: impl IntoIterator<Item = String>) {
    for warning in warnings.into_iter().filter(|warning| !warning.is_empty()) {
        tracing::warn!(name, warning, "Docker warned of a create");
    }
}

/// Carries out one change of a plan of `local` from the planner's own value, its bodies sent as the planner wrote them (decision 428), with each
/// of its failures.
///
/// A pull runs where Docker holds the image under its name at no id or repository digest of the plan's, by each route in turn until one brings
/// it, every route that fails logged and each failure returned where none does, and the digest it then holds is checked (decisions 401 and
/// 482). A build is one solve of the catalog's Dockerfile on the pin's base under its epoch, as an app's is (open row 120).
/// A recreate follows Compose's order: the new container is created as `<id12>_<name>` beside the old, which is stopped, removed, and replaced
/// under its name (decision 213), and a stop sends no time, so Docker waits the old container's own stop timeout (decision 403), which the wait
/// for its answer adds to the client's own (decision 397). A removal ends
/// once Docker holds the container no more, an ephemeral one that runs among them (decision 406), and a container gone since `plan`, as `AutoRemove`
/// removes one, is removed already and created under its name. Each create logs Docker's warnings and fails on none, and a part's files enter
/// its container between its create and its start, the new one's of a recreate before the old one stops. A container `apply` starts is gated on
/// its `ready` before its change ends (decision 411).
pub async fn changed(docker: &Docker, change: Change) -> Result<(), NEVec<DriverError>> {
    // Docker removes a running container with `AutoRemove` itself once it stops, and a wait for `removed` ends when it is gone.
    let removed = async |name: &str| -> Result<(), DriverError> {
        let Some(held) = gone(docker.inspect_container(name, None).await)? else { return Ok(()) };
        let automatic = held.host_config.is_some_and(|host| host.auto_remove == Some(true)) && held.state.is_some_and(|state| state.running == Some(true));
        // Docker answers a stop once the container stopped, its `StopTimeout` after the signal at most, so the wait for that answer adds it.
        let stop = held.config.and_then(|config| config.stop_timeout).map_or(0, |seconds| seconds.max(0).cast_unsigned());
        gone(docker.clone().with_timeout(docker.timeout() + Duration::from_secs(stop)).stop_container(name, None).await)?;
        if automatic {
            let wait = Some(WaitContainerOptions { condition: "removed".to_owned() });
            gone(docker.wait_container(name, wait).try_for_each(async |_| Ok(())).await.or_else(|error| match error {
                Error::DockerContainerWaitError { .. } => Ok(()),
                error => Err(error),
            }))?;
        } else {
            gone(docker.remove_container(name, Some(RemoveContainerOptions { v: true, ..RemoveContainerOptions::default() })).await)?;
        }
        Ok(())
    };
    // Each file a part reads at its first start enters the created container as one archive holding an entry per file at its own path, mode 0600,
    // owned by its image's user, which Docker unpacks at `/` with its owner (decision 452).
    let created = async |name: &str, wanted: &Wanted| -> Result<(), DriverError> {
        let options = CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() };
        let ContainerCreateResponse { id: _, warnings } = docker.create_container(Some(options), wanted.body.clone()).await?;
        warned(name, warnings);
        if !wanted.uploads.is_empty() {
            let mut archive = tar::Builder::new(Vec::new());
            wanted.uploads.iter().try_for_each(|upload| {
                let mut header = tar::Header::new_gnu();
                header.set_size(u64::try_from(upload.bytes.expose_secret().len()).map_err(io::Error::other)?);
                header.set_mode(0o600);
                header.set_uid(upload.uid.into());
                header.set_gid(upload.gid.into());
                archive.append_data(&mut header, upload.path.trim_start_matches('/'), upload.bytes.expose_secret())
            })?;
            let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
            docker.upload_to_container(name, Some(root), body_full(archive.into_inner()?.into())).await?;
        }
        Ok(())
    };
    let started = async |wanted: &Wanted| -> Result<(), NEVec<DriverError>> {
        if wanted.started {
            docker.start_container(&wanted.name, None).await.map_err(DriverError::from)?;
            ready(docker, wanted).await?;
        }
        Ok(())
    };
    match change {
        Change::Pull(Image { name, digest, routes }) => {
            let at =
                |inspected: ImageInspect| inspected.id.as_ref() == Some(&digest) || inspected.repo_digests.iter().flatten().any(|held| held.rsplit_once('@').is_some_and(|(_, held)| *held == *digest));
            let held = async || Ok::<_, DriverError>(gone(docker.inspect_image(&name).await)?.is_some_and(at));
            // A build fails naming both digests where it reaches another than the pin's.
            let brought = async |route: &Route| match route {
                Route::Registry(reference) => pulled(docker, reference, None).await,
                Route::Build { dockerfile, base, platform, epoch, tag } => {
                    let attributes = [("build-arg:BASE", (*base).to_owned()), ("build-arg:SOURCE_DATE_EPOCH", epoch.to_string()), ("platform", platform.clone())];
                    let made = solved(docker, dockerfile, [*base], attributes.map(|(key, value)| (key.to_owned(), value)), tag).await?;
                    (made == digest).ok_or(DriverError::Unreproduced { built: made, pinned: digest.clone() })
                }
            };
            if held().await? {
                return Ok(());
            }
            let mut failed = Vec::new();
            for route in routes {
                match brought(&route).await {
                    Ok(()) if held().await? => return Ok(()),
                    // Docker refuses a pull by digest that lands elsewhere, and a build reaches the pin, so a tag moved (decision 401).
                    Ok(()) => {
                        let image = match route {
                            Route::Registry(reference) => reference,
                            Route::Build { dockerfile: _, base: _, platform: _, epoch: _, tag } => tag.to_owned(),
                        };
                        return Err(nev![DriverError::Moved { image, digest }]);
                    }
                    Err(error) => {
                        tracing::warn!(%route, error = %Report::new(&error), "a route brought no image, and the next is tried");
                        failed.push(error);
                    }
                }
            }
            NEVec::try_from_vec(failed).map_or(Ok(()), Err)
        }
        Change::CreateNetwork(network) => {
            let name = network.name.clone();
            let NetworkCreateResponse { id: _, warning } = docker.create_network(network).await.map_err(DriverError::from)?;
            warned(&name, [warning]);
            Ok(())
        }
        Change::RemoveNetwork { name } => Ok(docker.remove_network(&name).await.map_err(DriverError::from)?),
        Change::CreateVolume { name, body } => {
            docker.create_volume(VolumeCreateRequest { name: Some(name), ..body }).await.map_err(DriverError::from)?;
            Ok(())
        }
        Change::Create(wanted) => {
            created(&wanted.name, &wanted).await?;
            started(&wanted).await
        }
        Change::Recreate(wanted) => {
            match gone(docker.inspect_container(&wanted.name, None).await).map_err(DriverError::from)? {
                None => created(&wanted.name, &wanted).await?,
                Some(held) => {
                    let id = held.id.ok_or_else(|| DriverError::Unanswered { subject: wanted.name.clone() })?;
                    let beside = format!("{}_{}", id.get(..12).unwrap_or(&id), wanted.name);
                    created(&beside, &wanted).await?;
                    removed(&wanted.name).await?;
                    docker.rename_container(&beside, RenameContainerOptions { name: wanted.name.clone() }).await.map_err(DriverError::from)?;
                }
            }
            started(&wanted).await
        }
        Change::Update { name, body } => Ok(docker.update_container(&name, body).await.map_err(DriverError::from)?),
        Change::Unchanged { name: _ } => Ok(()),
        Change::Remove { name } => Ok(removed(&name).await?),
    }
}
