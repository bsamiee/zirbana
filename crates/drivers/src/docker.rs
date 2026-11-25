//! The Docker driver, row 01 of `docs/ARCHITECTURE.md` section 02.2: Docker, through `bollard`'s custom transport with no feature of its own.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;

pub use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{
    BuildInfo, ContainerCreateResponse, ContainerInspectResponse, ContainerSummary, ImageId, ImageInspect, Network, NetworkCreateRequest, NetworkCreateResponse, VolumeCreateRequest,
};
use bollard::query_parameters::{
    BuildImageOptions, BuilderVersion, CreateContainerOptions, CreateImageOptions, ListContainersOptions, ListNetworksOptions, RemoveContainerOptions, RenameContainerOptions, WaitContainerOptions,
};
use bollard::{API_DEFAULT_VERSION, BollardRequest, body_full};
use futures::{TryStreamExt as _, future, stream};
use hyper::client::conn::http1;
use hyper::header::{HOST, HeaderValue};
use hyper::http::uri::PathAndQuery;
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use nonempty_collections::NEVec;
use tokio::net::UnixStream;
use zirbana_planner::access::{RELEASE, SCRIPT, SCRIPT_SHA256, Unregrouped, outdated};
use zirbana_planner::deadline::RenewalError;
use zirbana_planner::docker::{Change, Wanted, network};
use zirbana_types::Name;

use self::probe::{Unready, ready};
use crate::fetch::Unfetched;

pub mod deadline;
pub mod guest;
pub mod install;
pub mod probe;
pub mod removal;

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
    /// A reference by tag whose registry Docker could not reach or read at `plan`, which breaks no relation of the document (decision 402).
    #[error("Docker could not read the digest of `{image}` from its registry")]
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
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Docker(Error),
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
///
/// `bollard` 0.21.1 hands a custom transport the URI it built with its version dropped, so the transport writes each request in origin form
/// as `/v1.53<path>` from `bollard`'s own version and adds the `Host` Moby's client sends to a local socket, which Docker requires (decision
/// 202). A request modifier returns no error, and that URI is built fallibly, so both sit in the transport. Its connection serves an upgrade,
/// as an attached exec asks.
pub fn reached(socket: &Path) -> Result<Docker, Error> {
    const HOST_NAME: &str = "api.moby.localhost";
    let socket = Arc::<Path>::from(socket);
    let transport = move |request: BollardRequest| {
        let socket = Arc::clone(&socket);
        async move {
            let (mut head, body) = request.into_parts();
            head.uri = Uri::try_from(format!("/v{API_DEFAULT_VERSION}{}", head.uri.path_and_query().map_or("/", PathAndQuery::as_str)))?;
            head.headers.insert(HOST, HeaderValue::from_static(HOST_NAME));
            let (mut sender, connection) = http1::handshake(TokioIo::new(UnixStream::connect(&*socket).await?)).await?;
            #[cfg_attr(dylint_lib = "rasm_lints", expect(detached_task, reason = "It ends once its sender and the body bollard reads both drop"))]
            tokio::spawn(connection.with_upgrades());
            Ok(sender.send_request(Request::from_parts(head, body)).await?)
        }
    };
    Docker::connect_with_custom_transport(transport, Some(format!("http://{HOST_NAME}")), 120, API_DEFAULT_VERSION)
}

/// Each container of a backend's `local`, every network Docker holds, and every container Docker holds under a name of its project.
///
/// The containers are found by the label of the project's network, its project label alone, which each container of the project also holds
/// (decisions 212 and 216), and one that removes itself between the listing and its inspection is gone. Every network is listed, a daemon holding
/// few, so the planner reads both the project's and a network of its name another writer made (decision 435). The third is listed by name,
/// labelled or not, with no inspect: Docker reads a name filter as a pattern, where `.` stands for any character, so that listing holds each name
/// of the project, and the planner compares whole names. The three listings run at once.
pub async fn observed(docker: &Docker, backend: &Name) -> Result<(Vec<ContainerInspectResponse>, Vec<Network>, Vec<ContainerSummary>), DriverError> {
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
    let (containers, named, networks) = future::join3(inspected, listed("name", vec![format!("^/{name}.")]), docker.list_networks(None::<ListNetworksOptions>)).await;
    Ok((containers?, networks?, named?))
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
/// A pull runs where Docker holds the image at no repository digest of the plan's, a reference that names neither a tag nor a digest at `latest`,
/// since Docker pulls every tag of one otherwise (moby `api/swagger.yaml`, `fromImage`), and the digest it then holds is checked (decision 401).
/// A recreate follows Compose's order: the new container is created as `<id12>_<name>` beside the old, which is stopped, removed, and replaced
/// under its name (decision 213), and a stop sends no time, so Docker waits the old container's own stop timeout (decision 403). A removal ends
/// once Docker holds the container no more, an ephemeral one that runs among them (decision 406), and a container gone since `plan`, as `AutoRemove`
/// removes one, is removed already and created under its name. Each create logs Docker's warnings and fails on none. A container `apply` starts
/// is gated on its `ready` before its change ends (decision 411).
pub async fn changed(docker: &Docker, change: Change) -> Result<(), NEVec<DriverError>> {
    // Docker removes a running container with `AutoRemove` itself once it stops, and a wait for `removed` ends when it is gone.
    let removed = async |name: &str| -> Result<(), DriverError> {
        let Some(held) = gone(docker.inspect_container(name, None).await)? else { return Ok(()) };
        let automatic = held.host_config.is_some_and(|host| host.auto_remove == Some(true)) && held.state.is_some_and(|state| state.running == Some(true));
        gone(docker.stop_container(name, None).await)?;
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
    let created = async |name: &str, wanted: &Wanted| -> Result<(), DriverError> {
        let options = CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() };
        let ContainerCreateResponse { id: _, warnings } = docker.create_container(Some(options), wanted.body.clone()).await?;
        warned(name, warnings);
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
        Change::Pull { image, digest } => {
            let held = |inspected: &ImageInspect| inspected.repo_digests.iter().flatten().any(|held| held.rsplit_once('@').is_some_and(|(_, held)| *held == *digest));
            if !gone(docker.inspect_image(&image).await).map_err(DriverError::from)?.is_some_and(|inspected| held(&inspected)) {
                let tag = (!image.rsplit_once('/').map_or(image.as_str(), |(_, last)| last).contains([':', '@'])).then(|| "latest".to_owned());
                let options = CreateImageOptions { from_image: Some(image.clone()), tag, ..CreateImageOptions::default() };
                docker.create_image(Some(options), None, None).try_for_each(async |_| Ok(())).await.map_err(DriverError::from)?;
                held(&docker.inspect_image(&image).await.map_err(DriverError::from)?).ok_or(DriverError::Moved { image, digest })?;
            }
            Ok(())
        }
        Change::CreateNetwork(network) => {
            let name = network.name.clone();
            let NetworkCreateResponse { id: _, warning } = docker.create_network(network).await.map_err(DriverError::from)?;
            warned(&name, [warning]);
            Ok(())
        }
        Change::RemoveNetwork { name } => Ok(docker.remove_network(&name).await.map_err(DriverError::from)?),
        // Slice S6 of `research/phase-06-plan.md` tests this call on a live Docker.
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
/// and a refused build answers its buffered progress first, which ends the stream before Docker's own words.
pub async fn built(docker: &Docker, options: BuildImageOptions, dockerfile: String) -> Result<String, DriverError> {
    let subject = options.t.clone().unwrap_or_else(|| "the build".to_owned());
    let answered = docker.build_image(BuildImageOptions { version: BuilderVersion::BuilderBuildKit, q: true, ..options }, None, Some(body_full(dockerfile.into())));
    let line = |stream: Option<String>| stream.map(|line| line.trim().to_owned()).filter(|line| !line.is_empty());
    let id = answered.try_fold(None, async |id, BuildInfo { stream, aux, .. }| Ok(aux.and_then(|ImageId { id: made }| made).or_else(|| line(stream)).or(id))).await?;
    id.ok_or(DriverError::Unanswered { subject })
}
