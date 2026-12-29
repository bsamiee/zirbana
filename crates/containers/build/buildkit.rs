// --- [MODULES] -------------------------------------------------------------------------

pub(super) mod file_sync;
mod frontend;
mod gateway;
mod llb;
mod progress;
mod session;

use core::future::{pending, ready};
use core::pin::pin;
use core::time::Duration;
use std::collections::HashMap;
use std::path::Path;
use std::{io, path::PathBuf, sync::Arc};

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{CacheOptions, CacheOptionsEntry, Exporter, ListWorkersRequest, SolveRequest, SolveResponse, StatusRequest};
use futures::{TryFutureExt, TryStreamExt, future};
use hyper_util::rt::TokioIo;
use itertools::Itertools;
use oci_spec::image::{Arch, Digest, Os, Platform};
use tempfile::NamedTempFile;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Response, Status};
use tower::service_fn;
use uuid::Uuid;
use zirbana_docker::{Docker, progress::Observer};
use zirbana_registry::platforms;

use self::file_sync::FileTree;
use self::frontend::Frontend;
use self::gateway::Gateway;
use self::progress::Progress;
use self::session::Session;
use crate::capture::{Build, Destination};
use crate::errors::BuildError;
use crate::image::{ImageDefinition, tag_with_suffix};
use crate::secrets::{self, Redaction};

// --- [VALUES] --------------------------------------------------------------------------

const STATUS_INACTIVITY: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Files<'stage> {
    Stage,
    Difference { from: &'stage str, to: &'stage str },
}

struct Output<'stage> {
    exporter: Exporter,
    options: Vec<(String, String)>,
    files: Files<'stage>,
    archive: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct Builder {
    platforms: Vec<Platform>,
    channel: Channel,
}

impl Builder {
    pub async fn docker(docker: &Docker) -> Result<Self, BuildError> {
        let (daemon, socket) = future::join(docker.daemon(), docker.open_stream()).await;
        daemon?;
        Self::connect(socket?).await
    }

    pub async fn connect(socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static) -> Result<Self, BuildError> {
        const ERROR_LIMIT: u32 = 16 * 1024 * 1024;
        let mut socket = Some(TokioIo::new(socket));
        let connector = service_fn(move |_: Uri| ready(socket.take().ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))));
        let channel = Endpoint::from_static("http://localhost").http2_max_header_list_size(ERROR_LIMIT).connect_with_connector_lazy(connector);
        let workers = ControlClient::new(channel.clone()).list_workers(ListWorkersRequest::default()).await.map_err(|refused| BuildError::Connection(Box::new(refused)))?.into_inner().record;
        let offered = workers.into_iter().flat_map(|worker| worker.platforms);
        let platforms = offered.map(|offered| platforms::new(Os::from(&*offered.os), Arch::from(&*offered.architecture), Some(offered.variant))).collect();
        Ok(Self { platforms, channel })
    }

    #[must_use]
    pub fn platforms(&self) -> &[Platform] { &self.platforms }

    pub(crate) fn select<'held, T>(builders: impl Iterator<Item = (T, &'held Self)>, definition: &ImageDefinition) -> Result<(T, &'held Self), BuildError> {
        let platform = definition.platforms.first();
        let rank = |builder: &Self| builder.platforms.iter().position(|offered| platforms::runs(offered, platform));
        let ranked = builders.filter_map(|(owner, builder)| Some((rank(builder).or(definition.cross.then_some(usize::MAX))?, (owner, builder))));
        ranked.min_by_key(|(position, _)| *position).map(|(_, selected)| selected).ok_or_else(|| BuildError::Unoffered { platform: platforms::display(platform).to_string() })
    }

    pub async fn solve(&self, name: &str, request: SolveRequest, observer: Option<Observer>) -> Result<SolveResponse, BuildError> {
        self.follow(request, Progress::new(name, observer, &Redaction::default()), pending()).await
    }

    async fn follow(&self, request: SolveRequest, mut progress: Progress<'_>, interrupted: impl Future<Output = Status>) -> Result<SolveResponse, BuildError> {
        let id = Some(request.r#ref.clone()).filter(|id| !id.is_empty()).unwrap_or_else(request_id);
        let request = SolveRequest { r#ref: id.clone(), ..request };
        let [mut watching, mut client] = [&self.channel; 2].map(|channel| ControlClient::new(channel.clone()));
        let mut reports = pin!(watching.status(StatusRequest { r#ref: id }).map_ok(Response::into_inner).try_flatten_stream());
        let mut solve = pin!(async {
            let mut solving = pin!(client.solve(request));
            tokio::select! {
                biased;
                answer = &mut solving => Ok(answer),
                ended = interrupted => timeout(STATUS_INACTIVITY, solving).await.map_err(|_| BuildError::Connection(Box::new(ended))),
            }
        });
        let answer = loop {
            tokio::select! {
                answer = &mut solve => {
                    while let Ok(Ok(Some(report))) = timeout(STATUS_INACTIVITY, reports.try_next()).await {
                        progress.record(report);
                    }
                    break answer;
                }
                report = reports.try_next() => match report {
                    Ok(Some(report)) => progress.record(report),
                    Ok(None) | Err(_) => break solve.await,
                },
            }
        };
        progress.finish(answer)
    }

    pub(crate) async fn image(&self, name: &str, reference: &str, definition: &ImageDefinition, context: FileTree, build: &Build<'_>) -> Result<Digest, BuildError> {
        const EPOCH: &str = "0";
        let exporting = |kind: &str, attributes: &[(&str, &str)]| {
            let shared = [("name", reference), ("source-date-epoch", EPOCH), ("rewrite-timestamp", "true")];
            Exporter { r#type: kind.to_owned(), attrs: shared.iter().chain(attributes).map(|&(key, value)| (key.to_owned(), value.to_owned())).collect() }
        };
        let (exporter, attestation) = match build.destination {
            Destination::Registry(_) => (exporting("image", &[("push", "true"), ("push-by-digest", "true"), ("store", "false")]), Some(("attest:provenance".to_owned(), "mode=min".to_owned()))),
            Destination::Engines(_) => (exporting("moby", &[("compression", "zstd")]), None),
        };
        let epoch = definition.frontend.as_ref().map(|_| ("build-arg:SOURCE_DATE_EPOCH".to_owned(), EPOCH.to_owned()));
        let options = attestation.into_iter().chain(epoch).collect();
        let answer = self.build(name, definition, context, build, Output { exporter, options, files: Files::Stage, archive: None }).await?;
        let digest = answer.exporter_response.get("containerimage.digest").and_then(|digest| digest.parse().ok());
        digest.ok_or_else(|| BuildError::Solve { name: name.to_owned(), step: None, output: "".into(), status: Box::new(Status::internal("BuildKit reported no image digest")) })
    }

    pub(crate) async fn files(&self, name: &str, files: Files<'_>, definition: &ImageDefinition, context: FileTree, build: &Build<'_>, archive: &Path) -> Result<(), BuildError> {
        let received = NamedTempFile::new_in(archive.parent().unwrap_or(archive))?;
        let exporter = Exporter { r#type: "tar".to_owned(), attrs: HashMap::new() };
        self.build(name, definition, context, build, Output { exporter, options: Vec::new(), files, archive: Some(received.path().to_owned()) }).await?;
        received.persist(archive).map(drop).map_err(|refused| refused.error.into())
    }

    async fn build(&self, name: &str, definition: &ImageDefinition, context: FileTree, build: &Build<'_>, output: Output<'_>) -> Result<SolveResponse, BuildError> {
        let Output { exporter, options, files, archive } = output;
        let secrets = secrets::select(&definition.secrets, build.secrets)?;
        definition.frontend.is_none().then(|| secrets::variables(&secrets)).transpose()?;
        let (id, session, platform) = (request_id(), request_id(), definition.platforms.iter().map(platforms::display).join(","));
        let cache = build.cache.map(|cache| tag_with_suffix(cache, &platform).to_string());
        let options = options.into_iter().chain([("platform".to_owned(), platform)]).chain(cache.clone().map(|cache| ("cache-from".to_owned(), cache)));
        let frontend = Frontend::new(definition, build, &session, options);
        let exports = cache.into_iter().map(|cache| {
            let attributes = [("ref", cache), ("mode", "max".to_owned()), ("ignore-error", "true".to_owned())].map(|(key, value)| (key.to_owned(), value));
            CacheOptionsEntry { r#type: "registry".to_owned(), attrs: attributes.into() }
        });
        let request = SolveRequest {
            r#ref: id.clone(),
            session: session.clone(),
            frontend_attrs: frontend.options.clone(),
            cache: Some(CacheOptions { exports: exports.collect(), ..CacheOptions::default() }),
            exporters: vec![exporter],
            ..SolveRequest::default()
        };
        let services = Session { credentials: Arc::clone(build.registry.credentials()), secrets: secrets.iter().map(|(name, value)| (name.to_string(), value.to_vec().into())).collect(), archive };
        let serving = services.serve(&session, context, ControlClient::new(self.channel.clone())).await?;
        let gateway = Gateway::new(self.channel.clone(), &id).map_err(io::Error::other)?;
        let redaction = Redaction::new(secrets);
        let evaluating = async {
            match gateway.evaluate(&frontend, files).await {
                Ok(()) => pending().await,
                Err(status) => redaction.status(status),
            }
        };
        let interrupted = async {
            tokio::select! {
                ended = serving => ended,
                failed = evaluating => failed,
            }
        };
        Box::pin(self.follow(request, Progress::new(name, build.observer.clone(), &redaction), interrupted)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn request_id() -> String { Uuid::new_v4().simple().to_string() }
