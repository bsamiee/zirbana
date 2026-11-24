//! The Docker driver, row 01 of `docs/ARCHITECTURE.md` section 02.2: Docker, through `bollard`'s custom transport with no feature of its own.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{BuildInfo, ContainerInspectResponse, ContainerSummary, ImageInspect, Network, NetworkCreateRequest};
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
use tokio::net::UnixStream;
use zirbana_planner::access::{RELEASE, SCRIPT, SCRIPT_SHA256, outdated};
use zirbana_planner::docker::{Change, Wanted, network};
use zirbana_planner::supervisor::RenewalError;
use zirbana_types::Name;

use self::probe::{Unready, ready};

pub mod colima;
pub mod deadline;
pub mod install;
pub mod probe;
pub mod removal;

/// What Docker refuses the engine, or fails at.
#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    /// Docker is older than the API version the engine names, which a Mac's guest takes as a planned replacement (decision 429) and a Linux
    /// computer's owner meets with the command that installs the release the engine pins from the script it pins (decisions 200 and 203).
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
    /// Docker's answer lacks a value its API requires: an image's digest from its registry, a container's id, its stats, or a helper's exit.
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

/// Each container and network of a backend's `local`, and every container Docker holds under a name of its project.
///
/// The first two are found by the labels of the project's network, its project label alone, which each container of the project also holds
/// (decisions 212 and 216), and the third is listed by name, labelled or not, with no inspect. Docker reads a name filter as a pattern, where `.`
/// stands for any character, so that listing holds each name of the project, and the planner compares whole names. The three listings run at
/// once.
pub async fn observed(docker: &Docker, backend: &Name) -> Result<(Vec<ContainerInspectResponse>, Vec<Network>, Vec<ContainerSummary>), DriverError> {
    let NetworkCreateRequest { name, labels, .. } = network(backend);
    let filters = Some(HashMap::from([("label".to_owned(), labels.into_iter().flatten().map(|(key, value)| format!("{key}={value}")).collect())]));
    let listed = async |by| docker.list_containers(Some(ListContainersOptions { all: true, filters: by, ..ListContainersOptions::default() })).await;
    let inspected = async {
        let ids = listed(filters.clone()).await?.into_iter().map(|held| held.id.ok_or_else(|| DriverError::Unanswered { subject: held.names.unwrap_or_default().join(", ") }));
        stream::iter(ids).and_then(async |id| Ok(docker.inspect_container(&id, None).await?)).try_collect().await
    };
    let named = listed(Some(HashMap::from([("name".to_owned(), vec![format!("^/{name}.")])])));
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: filters.clone() }));
    let (containers, named, networks) = future::join3(inspected, named, networks).await;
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

/// A call on a container Docker answers 404, which finds it gone already, as a container with `AutoRemove` is once it stops.
fn gone(removal: Result<(), Error>) -> Result<(), Error> {
    match removal {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        removal => removal,
    }
}

/// Pulls an image, its progress streamed and read no further.
async fn pulled(docker: &Docker, image: Option<String>) -> Result<(), Error> {
    let options = CreateImageOptions { from_image: image, ..CreateImageOptions::default() };
    docker.create_image(Some(options), None, None).try_for_each(async |_| Ok(())).await
}

/// Carries out one change of a plan of `local` from the planner's own value, its bodies sent as the planner wrote them (decision 428).
///
/// A pull runs where Docker holds the image at no repository digest of the plan's, and the digest it then holds is checked (decision 401). A
/// recreate follows Compose's order: the new container is created as `<id12>_<name>` beside the old, which is stopped, removed, and replaced
/// under its name (decision 213), and a stop sends no time, so Docker waits the old container's own stop timeout (decision 403). A removal
/// ends once Docker holds the container no more, an ephemeral one that runs among them (decision 406). A container `apply` starts is gated on
/// its `ready` before its change ends (decision 411).
pub async fn changed(docker: &Docker, change: Change) -> Result<(), DriverError> {
    // Docker removes a running container with `AutoRemove` itself once it stops, and a wait for `removed` ends when it is gone.
    let removed = async |name: &str| {
        let held = docker.inspect_container(name, None).await?;
        let automatic = held.host_config.is_some_and(|host| host.auto_remove == Some(true)) && held.state.is_some_and(|state| state.running == Some(true));
        gone(docker.stop_container(name, None).await)?;
        if automatic {
            let wait = Some(WaitContainerOptions { condition: "removed".to_owned() });
            gone(docker.wait_container(name, wait).try_for_each(async |_| Ok(())).await.or_else(|error| match error {
                Error::DockerContainerWaitError { .. } => Ok(()),
                error => Err(error),
            }))
        } else {
            gone(docker.remove_container(name, Some(RemoveContainerOptions { v: true, ..RemoveContainerOptions::default() })).await)
        }
    };
    let created = async |name: String, wanted: &Wanted| {
        let options = CreateContainerOptions { name: Some(name), ..CreateContainerOptions::default() };
        docker.create_container(Some(options), wanted.body.clone()).await
    };
    let started = async |wanted: &Wanted| {
        if wanted.started {
            docker.start_container(&wanted.name, None).await?;
            ready(docker, wanted).await?;
        }
        Ok(())
    };
    match change {
        Change::Pull { image, digest } => {
            let held = |inspected: &ImageInspect| inspected.repo_digests.iter().flatten().any(|held| held.rsplit_once('@').is_some_and(|(_, held)| *held == *digest));
            match docker.inspect_image(&image).await {
                Ok(inspected) if held(&inspected) => Ok(()),
                Ok(_) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {
                    pulled(docker, Some(image.clone())).await?;
                    held(&docker.inspect_image(&image).await?).ok_or(DriverError::Moved { image, digest })
                }
                Err(source) => Err(source.into()),
            }
        }
        Change::CreateNetwork(network) => Ok(docker.create_network(network).await.map(drop)?),
        Change::RemoveNetwork { name } => Ok(docker.remove_network(&name).await?),
        Change::Create(wanted) => {
            created(wanted.name.clone(), &wanted).await?;
            started(&wanted).await
        }
        Change::Recreate(wanted) => {
            let id = docker.inspect_container(&wanted.name, None).await?.id.ok_or_else(|| DriverError::Unanswered { subject: wanted.name.clone() })?;
            let beside = format!("{}_{}", id.get(..12).unwrap_or(&id), wanted.name);
            created(beside.clone(), &wanted).await?;
            removed(&wanted.name).await?;
            docker.rename_container(&beside, RenameContainerOptions { name: wanted.name.clone() }).await?;
            started(&wanted).await
        }
        Change::Update { name, body } => Ok(docker.update_container(&name, body).await?),
        Change::Unchanged { name: _ } => Ok(()),
        Change::Remove { name } => Ok(removed(&name).await?),
    }
}

/// Builds an image under `BuildKit` from the Dockerfile the engine holds in memory, sent as the whole body of `/build` with no session.
///
/// `BuildKit` takes a body that is no archive as the Dockerfile itself, so no archive is written. The build is quiet: without `bollard`'s
/// `buildkit_providerless` feature its stream decodes no `BuildKit` progress record and ends at the first one, while a quiet build answers
/// the image id alone. Docker sends no answer until the build ends, so the client's timeout bounds the whole build, and a refused build
/// answers its buffered progress first, which ends the stream before Docker's own words.
pub async fn built(docker: &Docker, options: BuildImageOptions, dockerfile: String) -> Result<Option<String>, Error> {
    docker
        .build_image(BuildImageOptions { version: BuilderVersion::BuilderBuildKit, q: true, ..options }, None, Some(body_full(dockerfile.into())))
        .try_fold(None, async |id, BuildInfo { stream, .. }| Ok(stream.map(|line| line.trim_end().to_owned()).or(id)))
        .await
}
