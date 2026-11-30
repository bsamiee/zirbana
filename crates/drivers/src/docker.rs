use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::HashMap;
use std::error::Report;
use std::ffi::OsStr;
use std::io::{self, ErrorKind, Read as _};
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE};
use bollard::auth::DockerCredentials;
use bollard::errors::Error;
use bollard::exec::{CreateExecResults, StartExecResults};
use bollard::models::{ContainerCreateResponse, ContainerInspectResponse, ContainerSummary, ExecConfig, NetworkCreateResponse, Volume, VolumeCreateRequest, VolumeListResponse};
use bollard::query_parameters::{
    CreateContainerOptions, CreateImageOptions, DownloadFromContainerOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RenameContainerOptions,
    UploadToContainerOptions, WaitContainerOptions,
};
use bollard::{API_DEFAULT_VERSION, BollardRequest, body_full};
use futures::channel::oneshot::{self, Canceled};
use futures::{StreamExt as _, TryStreamExt as _, future, stream};
use hmac_sha256::Hash;
use hyper::client::conn::http1;
use hyper::header::{HOST, HeaderValue};
use hyper::http::uri::PathAndQuery;
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use itertools::Itertools as _;
use nonempty_collections::{NEVec, nev};
use oci_spec::image::{Digest, Platform, Sha256Digest};
use secrecy::ExposeSecret as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio_util::either::Either;
use validated::Validated;
use zirbana_document::{ImageBuild, Os, SOURCE_DATE_EPOCH, Upload};
use zirbana_plan::EngineHome;
use zirbana_planner::docker::{Change, Daemon, Gateway, Image, Observed, Project, Route, Signer, Wanted, carries, endpoint, network};
use zirbana_ssh::Connection;

use self::probe::ready;
use self::solve::solved;
use crate::{At, DriverError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const HOST_NAME: &str = "api.moby.localhost";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Reach {
    Socket(Arc<Path>),
    Guest(Arc<Path>),
    Machine(Connection),
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Deref)]
pub struct Docker {
    #[deref]
    api: bollard::Docker,
    reach: Reach,
}

impl Docker {
    #[must_use]
    pub fn with_timeout(self, timeout: Duration) -> Self { Self { api: self.api.with_timeout(timeout), ..self } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn reached(socket: &Path) -> Result<Docker, DriverError> { transported(Reach::Socket(socket.into())) }

pub fn dialed(machine: &Connection) -> Result<Docker, DriverError> { transported(Reach::Machine(machine.clone())) }

pub async fn local(os: Os, home: EngineHome<'_>) -> Result<Option<Docker>, DriverError> {
    let socket = Arc::<Path>::from(endpoint(os, home));
    let reach = match os {
        Os::Macos => Reach::Guest(Arc::clone(&socket)),
        Os::Linux => Reach::Socket(Arc::clone(&socket)),
    };
    match UnixStream::connect(&socket).await {
        Ok(_) => Ok(Some(transported(reach)?)),
        Err(stopped) if matches!(stopped.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
        Err(source) => Err(DriverError::Unreached { socket: socket.to_path_buf(), source }),
    }
}

async fn opened(reach: &Reach) -> Result<(impl AsyncRead + AsyncWrite + Unpin + Send + use<>, Option<oneshot::Receiver<zirbana_ssh::SshError>>), DriverError> {
    match reach {
        Reach::Socket(socket) | Reach::Guest(socket) => {
            let stream = UnixStream::connect(socket).await.map_err(|source| DriverError::Unreached { socket: socket.to_path_buf(), source })?;
            Ok((Either::Left(stream), None))
        }
        Reach::Machine(machine) => {
            let (stream, ended) = zirbana_ssh::exec_stdio(machine, "docker system dial-stdio").await?;
            Ok((Either::Right(stream), Some(ended)))
        }
    }
}

fn transported(reach: Reach) -> Result<Docker, DriverError> {
    const AUTH: &str = "X-Registry-Auth";
    let dialing = reach.clone();
    let transport = move |request: BollardRequest| {
        let dialed = dialing.clone();
        async move {
            let (mut head, body) = request.into_parts();
            head.uri = Uri::try_from(format!("/v{API_DEFAULT_VERSION}{}", head.uri.path_and_query().map_or("/", PathAndQuery::as_str)))?;
            head.headers.insert(HOST, HeaderValue::from_static(HOST_NAME));
            if let Some(sent) = head.headers.get(AUTH) {
                let encoded = BASE64_URL_SAFE.encode(BASE64_STANDARD.decode(sent.as_bytes())?);
                head.headers.insert(AUTH, HeaderValue::try_from(encoded).map_err(http::Error::from)?);
            }
            let (stream, mut ended) = opened(&dialed).await.map_err(io::Error::other)?;
            let sent = async {
                let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
                #[cfg_attr(
                    dylint_lib = "rasm_lints",
                    expect(detached_task, reason = "It ends once its sender and the body bollard reads both drop, and hyper hands its failure to that request or body")
                )]
                tokio::spawn(connection.with_upgrades());
                sender.send_request(Request::from_parts(head, body)).await
            };
            let sent = sent.await;
            let stated = ended.as_mut().map(oneshot::Receiver::try_recv);
            match (sent, stated) {
                (Ok(answer), _) => Ok(answer),
                (Err(hyper::Error { .. }), Some(Ok(Some(failed)))) => Err(Error::from(io::Error::other(failed))),
                (Err(failure), Some(Ok(None) | Err(Canceled)) | None) => Err(Error::from(failure)),
            }
        }
    };
    let api = bollard::Docker::connect_with_custom_transport(transport, Some(format!("http://{HOST_NAME}")), 120, API_DEFAULT_VERSION)?;
    Ok(Docker { api, reach })
}

pub(crate) fn gone<T>(call: Result<T, Error>) -> Result<Option<T>, DriverError> {
    match call {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(None),
        call => Ok(call.map(Some)?),
    }
}

fn filters(key: &str, values: Vec<String>) -> HashMap<String, Vec<String>> { HashMap::from([(key.to_owned(), values)]) }

fn spelled(platform: &Platform) -> String { format!("{}/{}", platform.os(), platform.architecture()) }

fn hashed(bytes: &[u8]) -> Digest {
    #[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
    let digest = hex::encode(Hash::hash(bytes)).parse::<Sha256Digest>().expect("a SHA-256 digest");
    Digest::from(digest)
}

fn identified(container: &ContainerSummary) -> Result<&str, DriverError> {
    container.id.as_deref().ok_or_else(|| DriverError::Unanswered { subject: container.names.as_deref().unwrap_or_default().join(", ") })
}

fn archived<'bytes, P>(entries: impl IntoIterator<Item = (P, u32, u32, u32, &'bytes [u8])>) -> io::Result<Vec<u8>>
where P: AsRef<Path> {
    let archive = entries.into_iter().try_fold(tar::Builder::new(Vec::new()), |mut archive, (path, mode, uid, gid, bytes)| {
        let mut header = tar::Header::new_gnu();
        header.set_size(u64::try_from(bytes.len()).map_err(io::Error::other)?);
        header.set_mode(mode);
        header.set_uid(uid.into());
        header.set_gid(gid.into());
        archive.append_data(&mut header, path, bytes)?;
        Ok::<_, io::Error>(archive)
    })?;
    archive.into_inner()
}

fn warned(subject: &str, warnings: impl IntoIterator<Item = String>) {
    for warning in warnings.into_iter().filter(|warning| !warning.is_empty()) {
        tracing::warn!(subject, warning, "Docker answered with a warning");
    }
}

async fn listed_volumes(docker: &Docker, filters: HashMap<String, Vec<String>>) -> Result<Vec<Volume>, DriverError> {
    let VolumeListResponse { volumes, warnings } = docker.list_volumes(Some(ListVolumesOptions { filters: Some(filters) })).await?;
    warned("volumes", warnings.into_iter().flatten());
    Ok(volumes.unwrap_or_default())
}

pub async fn inspected(docker: &Docker, container: &str) -> Result<Option<ContainerInspectResponse>, DriverError> { gone(docker.inspect_container(container, None).await) }

pub(crate) async fn discarded(docker: &Docker, container: &str) -> Result<(), DriverError> {
    let forced = RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() };
    match docker.remove_container(container, Some(forced.clone())).await {
        Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => {
            let ended = docker.wait_container(container, Some(WaitContainerOptions { condition: "removed".to_owned() })).try_for_each(async |_| Ok(())).await;
            gone(ended.or_else(|refusal| match refusal {
                Error::DockerContainerWaitError { error: _, code: _ } => Ok(()),
                other => Err(other),
            }))?;
            gone(docker.remove_container(container, Some(forced)).await).map(drop)
        }
        removal => gone(removal).map(drop),
    }
}

pub(crate) async fn pulled(docker: &Docker, reference: &str, platform: Option<&Platform>, signer: Option<&Signer>) -> Result<(), DriverError> {
    let options = CreateImageOptions { from_image: Some(reference.to_owned()), platform: platform.map_or_default(spelled), ..CreateImageOptions::default() };
    let credentials = signer.map(|Signer { host: _, credential }| DockerCredentials {
        username: Some(credential.user().to_owned()),
        password: Some(credential.token().expose_secret().to_owned()),
        ..DockerCredentials::default()
    });
    let pulling = docker.create_image(Some(options), None, credentials);
    pulling.try_for_each(async |_| Ok(())).await.map_err(|source| DriverError::registry(reference.to_owned(), source))
}

pub(crate) async fn read(docker: &Docker, container: &str, path: &str) -> Result<Option<Vec<u8>>, DriverError> {
    let options = DownloadFromContainerOptions { path: path.to_owned() };
    let Some(archive) = gone(docker.download_from_container(container, Some(options)).map_ok(|chunk| chunk.to_vec()).try_concat().await)? else { return Ok(None) };
    let mut archive = tar::Archive::new(archive.as_slice());
    let mut entry = archive.entries()?.next().ok_or_else(|| DriverError::Unanswered { subject: format!("{container}:{path}") })??;
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

pub(crate) async fn written(docker: &Docker, container: &str, path: &str, (uid, gid): (u32, u32), bytes: &[u8]) -> Result<(), DriverError> {
    async fn executed(docker: &Docker, container: &str, command: &[&str]) -> Result<(), DriverError> {
        let config = ExecConfig { attach_stderr: Some(true), user: Some("0".to_owned()), cmd: Some(command.iter().map(|&word| word.to_owned()).collect()), ..ExecConfig::default() };
        let CreateExecResults { id } = docker.create_exec(container, config).await?;
        let StartExecResults::Attached { output, input: _ } = docker.start_exec(&id, None).await? else { return Err(DriverError::Unanswered { subject: id }) };
        let said = output.map_ok(|logged| logged.into_bytes().to_vec()).try_concat().await?;
        let line = || zirbana_ssh::spoken(command.iter().map(OsStr::new)).display().to_string();
        match docker.inspect_exec(&id).await?.exit_code {
            Some(0) => Ok(()),
            Some(status) => Err(DriverError::Exited { at: At::Container(container.to_owned()), command: line(), status, said: String::from_utf8_lossy(&said).into_owned() }),
            None => Err(DriverError::Unanswered { subject: line() }),
        }
    }
    let staged = format!("{path}.staged");
    let archive = archived([(staged.trim_start_matches('/'), 0o600, uid, gid, bytes)])?;
    let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
    docker.upload_to_container(container, Some(root), body_full(archive.into())).await?;
    executed(docker, container, &["mv", "-f", &staged, path]).await
}

pub async fn observed(docker: &Docker, project: &Project, bound: NonZero<usize>) -> Result<Observed, NEVec<DriverError>> {
    let request = network(project);
    let prefix = regex_syntax::escape(&format!("{}.", request.name));
    let listing = async |key: &str, values: Vec<String>| {
        let options = ListContainersOptions { all: true, filters: Some(filters(key, values)), ..ListContainersOptions::default() };
        docker.list_containers(Some(options)).await.map_err(DriverError::from)
    };
    let inspections = async {
        let labelled = listing("label", request.labels.into_iter().flatten().map(|(key, value)| format!("{key}={value}")).collect()).await;
        let ids = iter::once(labelled).flatten_ok().map(|held| identified(&held?).map(str::to_owned));
        let outcomes = stream::iter(ids).map(async |id| inspected(docker, &id?).await).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.transpose());
        outcomes.collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>()
    };
    let (named, volumes) = (listing("name", vec![format!("^/{prefix}")]), listed_volumes(docker, filters("name", vec![format!("^{prefix}")])));
    let (inspections, named, networks, volumes) = future::join4(inspections, named, docker.list_networks(None::<ListNetworksOptions>), volumes).await;
    let networks = Validated::from(networks.map_err(DriverError::from));
    let observed = inspections.map4(Validated::from(named), networks, Validated::from(volumes), |containers, listed, networks, volumes| Observed { containers, networks, listed, volumes });
    observed.ok()
}

pub async fn daemon(docker: &Docker) -> Result<Daemon, DriverError> {
    let bridging = async {
        match &docker.reach {
            Reach::Guest(_) => Ok(Gateway::Lima),
            Reach::Socket(_) | Reach::Machine(_) => Ok::<_, DriverError>(zirbana_planner::docker::gateway(gone(docker.inspect_network("bridge", None).await)?)?),
        }
    };
    let (version, info, gateway) = future::join3(docker.version(), docker.info(), bridging).await;
    Ok(zirbana_planner::docker::daemon(version?, info?, gateway?)?)
}

pub async fn changed(docker: &Docker, change: Change) -> Result<(), NEVec<DriverError>> {
    let undone = async |container: &str, outcome: Result<(), DriverError>| match outcome {
        Ok(()) => Ok(()),
        Err(failure) => Validated::<(), _>::fail(failure).map2(Validated::from(discarded(docker, container).await), |(), ()| ()).ok(),
    };
    let made = async |container: &str, wanted: &Wanted| -> Result<(), NEVec<DriverError>> {
        let options = CreateContainerOptions { name: Some(container.to_owned()), ..CreateContainerOptions::default() };
        let ContainerCreateResponse { id: _, warnings } = docker.create_container(Some(options), wanted.body.clone()).await.map_err(DriverError::from)?;
        warned(container, warnings);
        let uploaded = async {
            if wanted.uploads.is_empty() {
                return Ok(());
            }
            let archive = archived(wanted.uploads.iter().map(|Upload { path, uid, gid, bytes }| (path.trim_start_matches('/'), 0o600, *uid, *gid, bytes.expose_secret())))?;
            let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
            Ok::<_, DriverError>(docker.upload_to_container(container, Some(root), body_full(archive.into())).await?)
        };
        undone(container, uploaded.await).await
    };
    let removed = async |container: &str| -> Result<(), DriverError> {
        let Some(held) = inspected(docker, container).await? else { return Ok(()) };
        let stop = held.config.and_then(|config| config.stop_timeout).map_or(0, |seconds| seconds.max(0).cast_unsigned());
        gone(docker.clone().with_timeout(docker.timeout() + Duration::from_secs(stop)).stop_container(container, None).await)?;
        discarded(docker, container).await
    };
    let swapped = async |beside: &str, wanted: &Wanted| -> Result<(), DriverError> {
        removed(&wanted.name).await?;
        Ok(docker.rename_container(beside, RenameContainerOptions { name: wanted.name.clone() }).await?)
    };
    let begun = async |wanted: &Wanted| -> Result<(), NEVec<DriverError>> {
        if !wanted.started {
            return Ok(());
        }
        undone(&wanted.name, docker.start_container(&wanted.name, None).await.map_err(DriverError::from)).await?;
        ready(docker, wanted).await
    };
    match change {
        Change::Pull(image) => {
            let Image { name, digest, routes } = &image;
            let holding = async || Ok::<_, DriverError>(gone(docker.inspect_image(name).await)?.map(|held| carries(&held, &image)).transpose()?.unwrap_or(false));
            let brought = async |route: &Route| match route {
                Route::Registry { reference, signer } => pulled(docker, reference, None, signer.as_ref()).await,
                Route::Build { built: ImageBuild { repositories, base, toolchain, epoch, platforms: _, dockerfile }, platform } => {
                    let arguments = [("BASE", (*base).to_owned()), ("TOOLCHAIN", (*toolchain).to_owned()), (SOURCE_DATE_EPOCH, epoch.to_string())];
                    let attributes = arguments.map(|(argument, value)| (format!("build-arg:{argument}"), value));
                    let produced = solved(docker, dockerfile, [*base, *toolchain], platform, platform, attributes, repositories.first()).await?;
                    (produced == *digest).ok_or(DriverError::Unreproduced { built: produced, pinned: digest.clone() })
                }
            };
            let moved = |route: &Route| match route {
                Route::Registry { reference, signer: _ } => DriverError::Moved { image: reference.clone(), digest: digest.clone() },
                Route::Build { built, platform: _ } => DriverError::Moved { image: (*built.repositories.first()).to_owned(), digest: digest.clone() },
            };
            if holding().await? {
                return Ok(());
            }
            let mut failed = Vec::new();
            for route in routes {
                let Err(failure) = brought(route).await else {
                    failed.iter().map(Report::new).for_each(|earlier| tracing::warn!(%route, error = %earlier, "a route before this one brought no image"));
                    return holding().await?.ok_or_else(|| nev![moved(route)]);
                };
                failed.push(failure);
            }
            NEVec::try_from_vec(failed).map_or(Ok(()), Err)
        }
        Change::CreateNetwork(request) => {
            let name = request.name.clone();
            let NetworkCreateResponse { id: _, warning } = docker.create_network(request).await.map_err(DriverError::from)?;
            warned(&name, [warning]);
            Ok(())
        }
        Change::RemoveNetwork { name } => Ok(gone(docker.remove_network(&name).await).map(drop)?),
        Change::CreateVolume { name, body } => {
            docker.create_volume(VolumeCreateRequest { name: Some(name), ..body }).await.map_err(DriverError::from)?;
            Ok(())
        }
        Change::Create(wanted) => {
            made(&wanted.name, &wanted).await?;
            begun(&wanted).await
        }
        Change::Recreate(wanted) => {
            let held = inspected(docker, &wanted.name).await?;
            let id = held.map(|container| container.id.ok_or_else(|| DriverError::Unanswered { subject: wanted.name.clone() })).transpose()?;
            let Some(id) = id else {
                made(&wanted.name, &wanted).await?;
                return begun(&wanted).await;
            };
            let beside = format!("{}_{}", id.get(..12).unwrap_or(&id), wanted.name);
            discarded(docker, &beside).await?;
            made(&beside, &wanted).await?;
            undone(&beside, swapped(&beside, &wanted).await).await?;
            begun(&wanted).await
        }
        Change::Update { name, body } => Ok(docker.update_container(&name, body).await.map_err(DriverError::from)?),
        Change::Unchanged { name: _ } => Ok(()),
        Change::Remove { name } => Ok(removed(&name).await?),
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod access;
pub mod context;
pub mod guest;
mod probe;
pub mod registry;
pub mod solve;
pub mod sweep;
