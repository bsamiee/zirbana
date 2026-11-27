use core::iter;
use core::net::{AddrParseError, IpAddr, Ipv4Addr};
use core::num::{NonZero, ParseIntError};
use core::time::Duration;
use std::collections::HashMap;
use std::error::Report;
use std::io;
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE};
use bollard::auth::DockerCredentials;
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
use futures::{StreamExt as _, TryStreamExt as _, future, stream};
use hyper::client::conn::http1;
use hyper::header::{HOST, HeaderValue};
use hyper::http::uri::PathAndQuery;
use hyper::{Request, Uri};
use hyper_util::rt::TokioIo;
use itertools::Itertools as _;
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio_util::either::Either;
use validated::Validated;
use zirbana_catalog::{SOURCE_DATE_EPOCH, Upload};
use zirbana_planner::docker::{Change, Daemon, Gateway, Image, Route, Signer, Store, Wanted, network, project};
use zirbana_types::Name;

use self::probe::ready;
use self::solve::solved;
use crate::DriverError;
use crate::ssh::{self, Machine};

// --- [CONSTANTS] -----------------------------------------------------------------------

const HOST_NAME: &str = "api.moby.localhost";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Reach {
    Socket(Arc<Path>),
    Machine(Machine),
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

pub fn dialed(machine: &Machine) -> Result<Docker, DriverError> { transported(Reach::Machine(machine.clone())) }

async fn opened(reach: &Reach) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DriverError> {
    match reach {
        Reach::Socket(socket) => UnixStream::connect(socket).await.map(Either::Left).map_err(|source| DriverError::Unreached { socket: socket.to_path_buf(), source }),
        Reach::Machine(machine) => Ok(Either::Right(ssh::dial_stdio(machine).await?)),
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
            let (mut sender, connection) = http1::handshake(TokioIo::new(opened(&dialed).await.map_err(io::Error::other)?)).await?;
            #[cfg_attr(dylint_lib = "rasm_lints", expect(detached_task, reason = "It ends once its sender and the body bollard reads both drop, and hyper hands its failure to that request or body"))]
            tokio::spawn(connection.with_upgrades());
            Ok(sender.send_request(Request::from_parts(head, body)).await?)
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

pub(crate) async fn pulled(docker: &Docker, reference: &str, platform: Option<&str>, signer: Option<&Signer>) -> Result<(), DriverError> {
    let options = CreateImageOptions { from_image: Some(reference.to_owned()), ..CreateImageOptions::default() };
    let options = match platform {
        Some(platform) => CreateImageOptions { platform: platform.to_owned(), ..options },
        None => options,
    };
    let credentials = signer.map(|Signer { host: _, credential }| DockerCredentials {
        username: Some(credential.user.clone()),
        password: Some(credential.token.expose_secret().to_owned()),
        ..DockerCredentials::default()
    });
    let pulling = docker.create_image(Some(options), None, credentials);
    pulling.try_for_each(async |_| Ok(())).await.map_err(|source| DriverError::registry(reference.to_owned(), source))
}

pub async fn observed(docker: &Docker, backend: &Name, bound: NonZero<usize>) -> Result<(Vec<ContainerInspectResponse>, Vec<Network>, Vec<ContainerSummary>, Vec<Volume>), NEVec<DriverError>> {
    let NetworkCreateRequest { name, labels, .. } = network(&project(backend));
    let listed = async |key: &str, values: Vec<String>| {
        let options = ListContainersOptions { all: true, filters: Some(filters(key, values)), ..ListContainersOptions::default() };
        docker.list_containers(Some(options)).await.map_err(DriverError::from)
    };
    let inspections = async {
        let labelled = listed("label", labels.into_iter().flatten().map(|(key, value)| format!("{key}={value}")).collect()).await;
        let ids = iter::once(labelled).flatten_ok().map(|held| identified(&held?).map(str::to_owned));
        let outcomes = stream::iter(ids).map(async |id| inspected(docker, &id?).await).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.transpose());
        outcomes.collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>()
    };
    let networks = docker.list_networks(None::<ListNetworksOptions>);
    let (inspections, named, networks, present) =
        future::join4(inspections, listed("name", vec![format!("^/{name}.")]), networks, listed_volumes(docker, filters("name", vec![format!("{name}.")]))).await;
    let networks = Validated::from(networks.map_err(DriverError::from));
    inspections.map4(Validated::from(named), networks, Validated::from(present), |containers, summaries, held, volumes| (containers, held, summaries, volumes)).ok()
}

pub async fn daemon(docker: &Docker) -> Result<Daemon, DriverError> {
    let guest = match &docker.reach {
        Reach::Socket(_) => cfg_select! {
            target_os = "macos" => true,
            _ => false,
        },
        Reach::Machine(_) => false,
    };
    let gateway = async {
        if guest {
            return Ok(Gateway::Lima);
        }
        let ipam = gone(docker.inspect_network("bridge", None).await)?.and_then(|bridge| bridge.ipam);
        let configs = ipam.and_then(|ipam| ipam.config).into_iter().flatten();
        let address = configs.filter_map(|config| config.gateway).find_map(|stated| match stated.parse::<IpAddr>() {
            Ok(IpAddr::V4(address)) => Some(Ok(address)),
            Ok(IpAddr::V6(_)) => None,
            Err(source) => Some(Err(DriverError::Gateway(source))),
        });
        Ok::<_, DriverError>(Gateway::Bridge(address.transpose()?.ok_or(DriverError::Bridgeless)?))
    };
    let (version, info, gateway) = future::join3(docker.version(), docker.info(), gateway).await;
    let SystemVersion { os, arch, .. } = version?;
    let platform = os.zip(arch).map(|(system, architecture)| format!("{system}/{architecture}")).ok_or(DriverError::Platformless)?;
    let SystemInfo { driver_status, registry_config, .. } = info?;
    let snapshotted = driver_status.iter().flatten().any(|pair| matches!(pair, [key, value] if key == "driver-type" && value == "io.containerd.snapshotter.v1"));
    let insecure = registry_config.and_then(|config| config.insecure_registry_cidrs).unwrap_or_default();
    let loopback = insecure.iter().filter_map(|cidr| cidr.split_once('/')).any(|(block, length)| match (block.parse::<Ipv4Addr>(), length.parse::<u32>()) {
        (Ok(start), Ok(prefix @ 0..=32)) => (u32::from(start) ^ u32::from(Ipv4Addr::LOCALHOST)).checked_shr(32 - prefix).is_none_or(|differing| differing == 0),
        (Ok(_), Ok(33..)) | (Err(AddrParseError { .. }), _) | (_, Err(ParseIntError { .. })) => false,
    });
    Ok(Daemon { platform, store: if snapshotted { Store::Containerd } else { Store::Graph }, loopback, gateway: gateway? })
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
        Change::Pull(Image { name, digest, routes }) => {
            let at = |image: ImageInspect| image.id.as_ref() == Some(&digest) || image.repo_digests.iter().flatten().any(|named| zirbana_catalog::digest(named) == Some(digest.as_str()));
            let held = async || Ok::<_, NEVec<DriverError>>(gone(docker.inspect_image(&name).await)?.is_some_and(at));
            let brought = async |route: &Route| match route {
                Route::Registry { reference, signer } => pulled(docker, reference, None, signer.as_ref()).await,
                Route::Build { dockerfile, base, platform, epoch, tag } => {
                    let attributes = [("build-arg:BASE".to_owned(), (*base).to_owned()), (format!("build-arg:{SOURCE_DATE_EPOCH}"), epoch.to_string())];
                    let produced = solved(docker, dockerfile, [*base], platform, attributes, tag).await?;
                    (produced == digest).ok_or(DriverError::Unreproduced { built: produced, pinned: digest.clone() })
                }
            };
            let moved = |route: Route| match route {
                Route::Registry { reference, signer: _ } => DriverError::Moved { image: reference, digest: digest.clone() },
                Route::Build { dockerfile: _, base: _, platform: _, epoch: _, tag } => DriverError::Moved { image: tag.to_owned(), digest: digest.clone() },
            };
            if held().await? {
                return Ok(());
            }
            let mut failed = Vec::new();
            for route in routes {
                let Err(failure) = brought(&route).await else {
                    failed.iter().map(Report::new).for_each(|earlier| tracing::warn!(%route, error = %earlier, "a route before this one brought no image"));
                    return held().await?.ok_or_else(|| nev![moved(route)]);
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
pub mod probe;
pub mod registry;
pub mod solve;
pub mod sweep;
