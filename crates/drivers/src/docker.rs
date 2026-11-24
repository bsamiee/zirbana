//! The Docker driver, row 01 of `docs/ARCHITECTURE.md` section 02.2: Docker, through `bollard`'s custom transport with no feature of its own.

use core::future;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bollard::errors::Error;
use bollard::models::{BuildInfo, ContainerInspectResponse};
use bollard::query_parameters::{BuildImageOptions, BuilderVersion, ListContainersOptions};
use bollard::{API_DEFAULT_VERSION, BollardRequest, Docker, body_full};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use hyper::client::conn::http1;
use hyper::header::{HOST, HeaderValue};
use hyper::http::uri::PathAndQuery;
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;
use zirbana_planner::docker::network;
use zirbana_resolver::Os;
use zirbana_types::Name;

pub mod probe;

/// What Docker refuses the engine, or fails at.
#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    /// Docker is older than the API version the engine names, which a Mac's guest takes as a planned replacement (decision 429) and a Linux
    /// computer's owner meets with the command that installs the release the engine pins (decision 200).
    #[error("{message}, and `curl -fsSL https://get.docker.com | sh -s -- --version 29.10.0` installs Docker 29.10.0, the release the engine pins")]
    Outdated { message: String },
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

/// Each container of a backend's `local`, found by the labels of its project's network: the project label alone, which each container of the
/// project also holds (decisions 212 and 216).
pub async fn observed(docker: &Docker, backend: &Name) -> Result<Vec<ContainerInspectResponse>, DriverError> {
    let labels = network(backend).labels.into_iter().flatten().map(|(key, value)| format!("{key}={value}")).collect();
    let options = ListContainersOptions { all: true, filters: Some(HashMap::from([("label".to_owned(), labels)])), ..ListContainersOptions::default() };
    let held = docker.list_containers(Some(options)).await?;
    Ok(stream::iter(held.into_iter().filter_map(|held| held.id)).then(async |id| docker.inspect_container(&id, None).await).try_collect().await?)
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
