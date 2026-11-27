use core::net::{AddrParseError, IpAddr, Ipv4Addr};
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
use zirbana_planner::PlanError;
use zirbana_planner::docker::access::{RELEASE, SCRIPT, SCRIPT_SHA256};
use zirbana_planner::docker::{Change, Daemon, Gateway, Image, Route, Store, Wanted, network, outdated, project};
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

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error(
        "{message}, and `curl -fsSL {SCRIPT} -o install.sh && echo '{SCRIPT_SHA256}  install.sh' | sha256sum -c && \
         sudo sh install.sh --version {RELEASE}` installs Docker {RELEASE}, the release the engine pins"
    )]
    Outdated { message: String },
    #[error("`{image}` is no longer at {digest}, the digest `plan` read for it")]
    Moved { image: String, digest: String },
    #[error("the build reached {built}, where the catalog's pin names {pinned}")]
    Unreproduced { built: String, pinned: String },
    #[error("Docker could not read `{image}` from its registry")]
    Registry { image: String, source: Error },
    #[error("Docker answered of `{subject}` with no value its API requires")]
    Unanswered { subject: String },
    #[error("`{name}` is not ready by its `keep.ready`: {reason}")]
    Unready { name: String, reason: Unready },
    #[error("the deadline file `{}`", file.display())]
    Record { file: PathBuf, source: io::Error },
    #[error(transparent)]
    Plan(Box<PlanError>),
    #[error("could not fetch Docker's install script")]
    Fetch(#[from] Unfetched),
    #[error("{command} ended with {status}")]
    Ended { command: String, status: ExitStatus },
    #[error("could not reach `{}`", socket.display())]
    Unreached { socket: PathBuf, source: io::Error },
    #[error("no daemon answers `{}`: `sudo systemctl enable --now docker.socket` starts Docker", socket.display())]
    Stopped { socket: PathBuf },
    #[error("`{}` refuses this process", socket.display())]
    Refused { socket: PathBuf, source: Box<PlanError> },
    #[error("Docker holds no network `bridge` with an IPv4 gateway, the address each container names as `host.docker.internal`")]
    Bridgeless,
    #[error("Docker names a gateway of its network `bridge` that is no IP address")]
    Gateway(AddrParseError),
    #[error("user id {uid} of this process names no user of `/etc/passwd`")]
    Nameless { uid: u32 },
    #[error("`{command}` ended with status {code} in a container of `{image}`: {said}")]
    Evaluated { image: String, command: String, code: i64, said: String },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Machine(Box<MachineError>),
    #[error("BuildKit failed the build of `{name}`")]
    Built { name: String, source: Box<tonic::Status> },
    #[error(transparent)]
    Connection(#[from] hyper::Error),
    #[error(transparent)]
    Docker(Error),
}

impl From<MachineError> for DriverError {
    fn from(value: MachineError) -> Self { Self::Machine(Box::new(value)) }
}

impl From<PlanError> for DriverError {
    fn from(value: PlanError) -> Self { Self::Plan(Box::new(value)) }
}

impl From<Error> for DriverError {
    fn from(value: Error) -> Self {
        match value {
            Error::DockerResponseServerError { status_code, message } if outdated(status_code, &message) => Self::Outdated { message },
            source => Self::Docker(source),
        }
    }
}

impl From<DriverError> for NEVec<DriverError> {
    fn from(value: DriverError) -> Self { Self::new(value) }
}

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

#[derive(Debug, Clone)]
enum Reach {
    Socket(Arc<Path>),
    Machine(Machine),
}

pub fn reached(socket: &Path) -> Result<Docker, Error> { transported(Reach::Socket(socket.into())) }

pub fn dialed(machine: &Machine) -> Result<Docker, Error> { transported(Reach::Machine(machine.clone())) }

async fn opened(reach: &Reach) -> Result<impl AsyncRead + AsyncWrite + Unpin + Send + use<>, DriverError> {
    match reach {
        Reach::Socket(socket) => UnixStream::connect(socket).await.map(Either::Left).map_err(|source| DriverError::Unreached { socket: socket.to_path_buf(), source }),
        Reach::Machine(machine) => Ok(Either::Right(ssh::dial_stdio(machine).await.map_err(MachineError::from)?)),
    }
}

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

pub async fn digest(docker: &Docker, image: &str) -> Result<String, DriverError> {
    match zirbana_catalog::digest(image) {
        Some(digest) => Ok(digest.to_owned()),
        None => match docker.inspect_registry_image(image, None).await {
            Ok(inspected) => inspected.descriptor.digest.ok_or_else(|| DriverError::Unanswered { subject: image.to_owned() }),
            Err(Error::DockerResponseServerError { status_code, message }) if outdated(status_code, &message) => Err(DriverError::Outdated { message }),
            Err(source) => Err(DriverError::Registry { image: image.to_owned(), source }),
        },
    }
}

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
        (Ok(network), Ok(prefix @ 0..=32)) => (u32::from(network) ^ u32::from(Ipv4Addr::LOCALHOST)).checked_shr(32 - prefix).is_none_or(|differing| differing == 0),
        (_, _) => false,
    });
    let guest = match &docker.reach {
        Reach::Socket(_) => cfg_select! {
            target_os = "macos" => true,
            _ => false,
        },
        Reach::Machine(_) => false,
    };
    let gateway = if guest {
        Gateway::Lima
    } else {
        let ipam = gone(docker.inspect_network("bridge", None).await)?.and_then(|bridge| bridge.ipam);
        let configs = ipam.and_then(|ipam| ipam.config).into_iter().flatten();
        let address = configs.filter_map(|config| config.gateway).find_map(|gateway| match gateway.parse::<IpAddr>() {
            Ok(IpAddr::V4(address)) => Some(Ok(address)),
            Ok(IpAddr::V6(_)) => None,
            Err(source) => Some(Err(DriverError::Gateway(source))),
        });
        Gateway::Bridge(address.transpose()?.ok_or(DriverError::Bridgeless)?)
    };
    Ok(Daemon { platform, store: if snapshotted { Store::Containerd } else { Store::Graph }, loopback, gateway })
}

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

pub async fn inspected(docker: &Docker, name: &str) -> Result<Option<ContainerInspectResponse>, DriverError> { Ok(gone(docker.inspect_container(name, None).await)?) }

pub(crate) fn gone<T>(call: Result<T, Error>) -> Result<Option<T>, Error> {
    match call {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(None),
        call => call.map(Some),
    }
}

fn warned(name: &str, warnings: impl IntoIterator<Item = String>) {
    for warning in warnings.into_iter().filter(|warning| !warning.is_empty()) {
        tracing::warn!(name, warning, "Docker warned of a create");
    }
}

pub async fn changed(docker: &Docker, change: Change) -> Result<(), NEVec<DriverError>> {
    let removed = async |name: &str| -> Result<(), DriverError> {
        let Some(held) = gone(docker.inspect_container(name, None).await)? else { return Ok(()) };
        let automatic = held.host_config.is_some_and(|host| host.auto_remove == Some(true)) && held.state.is_some_and(|state| state.running == Some(true));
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
            let at = |inspected: ImageInspect| inspected.id.as_ref() == Some(&digest) || inspected.repo_digests.iter().flatten().any(|held| zirbana_catalog::digest(held) == Some(digest.as_str()));
            let held = async || Ok::<_, DriverError>(gone(docker.inspect_image(&name).await)?.is_some_and(at));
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
