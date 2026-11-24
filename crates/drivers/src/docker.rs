//! The Docker driver, row 01 of `docs/ARCHITECTURE.md` section 02.2: Docker, through `bollard`'s custom transport with no feature of its own.

use core::future;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use bollard::Docker;
use bollard::errors::Error;
use bollard::models::{BuildInfo, ContainerInspectResponse, ContainerSummary, ImageInspect, Network, NetworkCreateRequest};
use bollard::query_parameters::{
    BuildImageOptions, BuilderVersion, CreateContainerOptions, CreateImageOptions, ListContainersOptions, ListNetworksOptions, RemoveContainerOptions, RenameContainerOptions,
};
use bollard::{API_DEFAULT_VERSION, BollardRequest, body_full};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use hyper::client::conn::http1;
use hyper::header::{HOST, HeaderValue};
use hyper::http::uri::PathAndQuery;
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;
use zirbana_planner::docker::{Change, Wanted, network};
use zirbana_planner::supervisor::RenewalError;
use zirbana_resolver::Os;
use zirbana_types::Name;

use self::probe::{Unready, ready};

pub mod colima;
pub mod deadline;
pub mod install;
pub mod probe;

/// What Docker refuses the engine, or fails at.
#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    /// Docker is older than the API version the engine names, which a Mac's guest takes as a planned replacement (decision 429) and a Linux
    /// computer's owner meets with the command that installs the release the engine pins (decision 200).
    #[error("{message}, and `curl -fsSL https://get.docker.com | sh -s -- --version 29.10.0` installs Docker 29.10.0, the release the engine pins")]
    Outdated { message: String },
    /// A pull of an image by its tag gave another digest than the plan's, since the tag moved after `plan` read it (decision 217).
    #[error("`{image}` is no longer at {digest}, the digest `plan` read for it")]
    Moved { image: String, digest: String },
    /// Docker's answer lacks a value its API requires: an image's digest from its registry, or a container's id.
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

/// Docker refuses a client version newer than its own with status 400 and these words (moby `daemon/server/middleware/version.go`), and the
/// engine writes no version check of its own: its transport names `bollard`'s one version on every request, which the refusal names.
impl From<Error> for DriverError {
    fn from(value: Error) -> Self {
        match value {
            Error::DockerResponseServerError { status_code: 400, message } if message.starts_with("client version ") && message.contains(" is too new") => Self::Outdated { message },
            source => Self::Docker(source),
        }
    }
}

/// The socket of this computer's Docker.
///
/// It is the engine's own Colima guest at `colima/zirbana/docker.sock` of the engine's folder on a Mac (decision 396), and the system's
/// rootful daemon on Linux (`docs/DESIGN.md` section 07.1).
#[must_use]
pub fn endpoint(os: Os, folder: &Path) -> PathBuf {
    match os {
        Os::Macos => folder.join("colima/zirbana/docker.sock"),
        Os::Linux => PathBuf::from("/var/run/docker.sock"),
    }
}

/// Docker at a Unix socket, each request on a connection of its own (decision 395), within `bollard`'s 120 seconds (decision 397).
///
/// `bollard` 0.21.1 hands a custom transport the URI it built with its version dropped, so the transport writes each request in origin form
/// as `/v1.53<path>` from `bollard`'s own version and adds the `Host` Moby's client sends to a local socket, which Docker requires (decision
/// 202). A request modifier returns no error, and that URI is built fallibly, so both sit in the transport.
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
            #[cfg_attr(dylint_lib = "rasm_lints", expect(detached_task, reason = "The connection ends once its sender and its response's body drop, and the response bollard takes carries no owner"))]
            tokio::spawn(connection);
            Ok(sender.send_request(Request::from_parts(head, body)).await?)
        }
    };
    Docker::connect_with_custom_transport(transport, Some(format!("http://{HOST_NAME}")), 120, API_DEFAULT_VERSION)
}

/// Each container and network of a backend's `local`, and every container Docker holds under a name of its project.
///
/// The first two are found by the labels of the project's network, its project label alone, which each container of the project also holds
/// (decisions 212 and 216), and the third is listed by name, labelled or not, with no inspect. Docker reads a name filter as a pattern, where `.`
/// stands for any character, so that listing holds each name of the project, and the planner compares whole names.
pub async fn observed(docker: &Docker, backend: &Name) -> Result<(Vec<ContainerInspectResponse>, Vec<Network>, Vec<ContainerSummary>), DriverError> {
    let NetworkCreateRequest { name, labels, .. } = network(backend);
    let filters = Some(HashMap::from([("label".to_owned(), labels.into_iter().flatten().map(|(key, value)| format!("{key}={value}")).collect())]));
    let listed = async |by| docker.list_containers(Some(ListContainersOptions { all: true, filters: by, ..ListContainersOptions::default() })).await;
    let held = listed(filters.clone()).await?;
    let containers = stream::iter(held.into_iter().filter_map(|held| held.id)).then(async |id| docker.inspect_container(&id, None).await).try_collect().await?;
    let named = listed(Some(HashMap::from([("name".to_owned(), vec![format!("^/{name}.")])]))).await?;
    Ok((containers, docker.list_networks(Some(ListNetworksOptions { filters })).await?, named))
}

/// The digest an image reference names: its pin's own, or the one the registry resolves its tag to at `plan` (decision 217).
///
/// A reference holds its pin after its one `@`, which no name or tag holds.
pub async fn digest(docker: &Docker, image: &str) -> Result<String, DriverError> {
    match image.rsplit_once('@') {
        Some((_, digest)) => Ok(digest.to_owned()),
        None => docker.inspect_registry_image(image, None).await?.descriptor.digest.ok_or_else(|| DriverError::Unanswered { subject: image.to_owned() }),
    }
}

/// Carries out one change of a plan of `local` from the planner's own value, its bodies sent as the planner wrote them (decision 428).
///
/// A recreate follows Compose's order: the new container is created as `<id12>_<name>` beside the old, which is stopped, removed, and replaced
/// under its name (decision 213), and a stop sends no time, so Docker waits the old container's own stop timeout.
pub async fn changed(docker: &Docker, change: Change) -> Result<(), DriverError> {
    let removed = async |name: &str| {
        docker.stop_container(name, None).await?;
        docker.remove_container(name, Some(RemoveContainerOptions { v: true, ..RemoveContainerOptions::default() })).await
    };
    let created = async |name: String, wanted: &Wanted| docker.create_container(Some(CreateContainerOptions { name: Some(name), ..CreateContainerOptions::default() }), wanted.body.clone()).await;
    // A container `apply` starts is gated on its `ready` before the step that holds it ends.
    let started = async |wanted: &Wanted| {
        if wanted.started {
            docker.start_container(&wanted.name, None).await?;
            ready(docker, wanted).await?;
        }
        Ok(())
    };
    match change {
        // Pulled where Docker holds it at no repository digest of `digest`, its progress streamed, and the digest it then holds checked (decision 217).
        Change::Pull { image, digest } => {
            let held = |inspected: &ImageInspect| inspected.repo_digests.iter().flatten().any(|held| held.rsplit_once('@').is_some_and(|(_, held)| *held == *digest));
            match docker.inspect_image(&image).await {
                Ok(inspected) if held(&inspected) => Ok(()),
                Ok(_) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => {
                    docker.create_image(Some(CreateImageOptions { from_image: Some(image.clone()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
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
        .try_fold(None, |id, BuildInfo { stream, .. }| future::ready(Ok(stream.map(|line| line.trim_end().to_owned()).or(id))))
        .await
}
