//! The Docker driver, row 01 of `docs/ARCHITECTURE.md` section 02.2: Docker, through `bollard`'s custom transport with no feature of its own.

use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::HashMap;
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;

pub use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{
    BuildInfo, ContainerCreateResponse, ContainerInspectResponse, ContainerSummary, ImageId, ImageInspect, Network, NetworkCreateRequest, NetworkCreateResponse, SystemInfo, SystemVersion, Volume,
    VolumeCreateRequest, VolumeListResponse,
};
use bollard::query_parameters::{
    BuildImageOptions, BuilderVersion, CreateContainerOptions, CreateImageOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RenameContainerOptions,
    UploadToContainerOptions, WaitContainerOptions,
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
use zirbana_planner::access::{RELEASE, SCRIPT, SCRIPT_SHA256, Unregrouped, outdated};
use zirbana_planner::deadline::RenewalError;
use zirbana_planner::docker::{Change, Daemon, Image, Route, Store, Untunnelled, Wanted, network};
use zirbana_types::Name;

use self::probe::{Unready, ready};
use crate::fetch::Unfetched;
use crate::ssh::{self, Machine, MachineError};

pub mod context;
pub mod deadline;
pub mod guest;
pub mod install;
pub mod probe;
pub mod registry;
pub mod removal;
pub mod solve;

/// The `moby` exporter's options of every build: `rewrite-timestamp`, OCI media types, and no unpack (decision 482).
const EXPORTED: [(&str, &str); 3] = [("rewrite-timestamp", "true"), ("oci-mediatypes", "true"), ("unpack", "false")];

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

/// Docker at a Unix socket, each request on a connection of its own (decision 395), within `bollard`'s 120 seconds (decision 397).
pub fn reached(socket: &Path) -> Result<Docker, Error> {
    let socket = Arc::<Path>::from(socket);
    transported(move || UnixStream::connect(Arc::clone(&socket)))
}

/// Docker on a machine, each request on a stream of its own over the machine's one connection (decisions 202 and 395).
pub fn dialed(machine: &Machine) -> Result<Docker, Error> {
    let machine = machine.clone();
    transported(move || {
        let machine = machine.clone();
        async move { ssh::dial_stdio(&machine).await.map_err(io::Error::other) }
    })
}

/// Docker through `bollard`'s custom transport, each request on the stream `dial` opens.
///
/// `bollard` 0.21.1 hands a custom transport the URI it built with its version dropped, so the transport writes each request in origin form
/// as `/v1.53<path>` from `bollard`'s own version and adds the `Host` Moby's client sends to a local socket, which Docker requires (decision
/// 202). A request modifier returns no error, and that URI is built fallibly, so both sit in the transport. Its connection serves an upgrade,
/// as an attached exec asks.
///
/// Each `/build` takes the `moby` exporter's options of decision 482, `rewrite-timestamp`, OCI media types, and no unpack, which `bollard-stubs`
/// types under no field outside its `buildkit` feature, so the transport writes them as the raw `outputs` value of the query (open row 173).
fn transported<D, F, S>(dial: D) -> Result<Docker, Error>
where
    D: Fn() -> F + Send + Sync + 'static,
    F: Future<Output = io::Result<S>> + Send + 'static,
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    const HOST_NAME: &str = "api.moby.localhost";
    let outputs = serde_json::json!([{ "Type": "moby", "Attrs": HashMap::from(EXPORTED) }]).to_string();
    let outputs = Arc::<str>::from(serde_urlencoded::to_string([("outputs", outputs)])?);
    let transport = move |request: BollardRequest| {
        let (stream, outputs) = (dial(), Arc::clone(&outputs));
        async move {
            let (mut head, body) = request.into_parts();
            let asked = head.uri.path_and_query().map_or("/", PathAndQuery::as_str);
            let query = if head.uri.path() == "/build" { format!("{asked}&{outputs}") } else { asked.to_owned() };
            head.uri = Uri::try_from(format!("/v{API_DEFAULT_VERSION}{query}"))?;
            head.headers.insert(HOST, HeaderValue::from_static(HOST_NAME));
            let (mut sender, connection) = http1::handshake(TokioIo::new(stream.await?)).await?;
            #[cfg_attr(dylint_lib = "rasm_lints", expect(detached_task, reason = "It ends once its sender and the body bollard reads both drop"))]
            tokio::spawn(connection.with_upgrades());
            Ok(sender.send_request(Request::from_parts(head, body)).await?)
        }
    };
    Docker::connect_with_custom_transport(transport, Some(format!("http://{HOST_NAME}")), 120, API_DEFAULT_VERSION)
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
    let NetworkCreateRequest { name, labels, .. } = network(backend);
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
/// it, every route that fails logged and each failure returned where none does (decision 482): a reference that names neither a tag nor a
/// digest is pulled at `latest`, since Docker pulls every tag of one otherwise (moby `api/swagger.yaml`, `fromImage`), and the digest it then
/// holds is checked (decision 401).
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
            // A pull of a reference for a platform, or every platform where none is named, its failure the registry's.
            let pulled = async |reference: &str, platform: &str| {
                let tag = (!reference.rsplit_once('/').map_or(reference, |(_, last)| last).contains([':', '@'])).then(|| "latest".to_owned());
                let options = CreateImageOptions { from_image: Some(reference.to_owned()), tag, platform: platform.to_owned(), ..CreateImageOptions::default() };
                docker.create_image(Some(options), None, None).try_for_each(async |_| Ok(())).await.map_err(|source| match source {
                    Error::DockerResponseServerError { status_code, message } if outdated(status_code, &message) => DriverError::Outdated { message },
                    source => DriverError::Registry { image: reference.to_owned(), source },
                })
            };
            // A build pulls its base for its platform first, since a build with no session pulls none, and fails naming both digests where it
            // reaches another than the pin's.
            let brought = async |route: &Route| match route {
                Route::Registry(reference) => pulled(reference, "").await,
                Route::Build { dockerfile, base, platform, epoch, tag } => {
                    pulled(base, platform).await?;
                    let buildargs = HashMap::from([("BASE".to_owned(), (*base).to_owned()), ("SOURCE_DATE_EPOCH".to_owned(), epoch.to_string())]);
                    let options = BuildImageOptions { t: Some((*tag).to_owned()), platform: platform.clone(), buildargs: Some(buildargs), ..BuildImageOptions::default() };
                    let made = built(docker, options, (*dockerfile).to_owned()).await?;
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

/// Builds an image under `BuildKit` from the Dockerfile the engine holds in memory, sent as the whole body of `/build` with no session, and
/// answers the id of the image it made.
///
/// `BuildKit` takes a body that is no archive as the Dockerfile itself, so no archive is written. The build is quiet: without `bollard`'s
/// `buildkit_providerless` feature its stream decodes no `BuildKit` progress record and ends at the first one, while a quiet build answers the
/// image id alone, in `aux` or in a line of `stream`. Docker sends no answer until the build ends, so the client's timeout bounds the whole build,
/// and a refused build answers its buffered progress first, which ends the stream before Docker's own words. That bound is 30 minutes of its own
/// in place of decision 397's 120 seconds, since the member's image built from nothing in 100 seconds on arm64 and in 484 under emulation for
/// amd64 on this Mac's Colima.
pub async fn built(docker: &Docker, options: BuildImageOptions, dockerfile: String) -> Result<String, DriverError> {
    const BUILD: Duration = Duration::from_mins(30);
    let subject = options.t.clone().unwrap_or_else(|| "the build".to_owned());
    let docker = docker.clone().with_timeout(BUILD);
    let answered = docker.build_image(BuildImageOptions { version: BuilderVersion::BuilderBuildKit, q: true, ..options }, None, Some(body_full(dockerfile.into())));
    let line = |stream: Option<String>| stream.map(|line| line.trim().to_owned()).filter(|line| !line.is_empty());
    let id = answered.try_fold(None, async |id, BuildInfo { stream, aux, .. }| Ok(aux.and_then(|ImageId { id: made }| made).or_else(|| line(stream)).or(id))).await?;
    id.ok_or(DriverError::Unanswered { subject })
}
