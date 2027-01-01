use core::convert::identity;
use core::num::NonZero;
use core::{fmt, iter, slice};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{self, Exporter, ListWorkersRequest, SolveRequest};
use futures::{FutureExt, TryFutureExt, future};
use hyper_util::rt::TokioIo;
use itertools::Itertools;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, Os, Platform};
use secrecy::SecretSlice;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;
use tonic::Status;
use tonic::transport::{Channel, ClientTlsConfig, Endpoint, Uri};
use tower::service_fn;
use zirbana_docker::{Daemon, Docker, progress::Observer};
use zirbana_registry::{Client, platforms};

use self::cache::insecure;
use self::gateway::{Gateway, option};
use self::progress::reason;
use self::session::{Archive, FileTree};
use self::sources::policy;
use crate::capture::BuildInputs;
use crate::definition::{BUILD_CONTEXT, Capture, Origin};
use crate::dockerfile::Files;
use crate::errors::BuildError;
use crate::secrets::Secrets;
use crate::source::SourceError;
use crate::variables::VariableName;

// --- [MODULES] -------------------------------------------------------------------------

mod cache;
mod gateway;
mod llb;
mod progress;
mod session;
mod solve;
mod sources;

// --- [VALUES] --------------------------------------------------------------------------

const COMPRESSION: &str = "zstd";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [BUILDERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub native: Platform,
    pub emulated: Vec<Platform> = Vec::new(),
}

#[derive(Debug, Clone)]
pub struct Builder {
    pub mut(self) offer: Offer,
    engine: Option<String>,
    channel: Channel,
    slots: Arc<Semaphore>,
}

impl Builder {
    const EPOCH: &str = "0";
    const HEADER_LIMIT: u32 = 16 * 1024 * 1024;

    pub async fn docker(docker: &Docker) -> Result<Self, BuildError> {
        let Daemon { id, info, .. } = docker.daemon().await?;
        let engine = docker.clone();
        let open = move || {
            let engine = engine.clone();
            async move { engine.open_stream().await.map_err(io::Error::other) }
        };
        let builder = Self { engine: Some(id), ..Self::connect(open).await? };
        let processors = info.ncpu.and_then(|count| usize::try_from(count).ok()).and_then(NonZero::new);
        Ok(processors.into_iter().fold(builder, Self::with_slots))
    }

    pub async fn buildkit(address: &str, tls: Option<ClientTlsConfig>) -> Result<Self, BuildError> {
        let endpoint = Endpoint::from_shared(address.replacen("tcp://", tls.as_ref().map_or("http://", |_| "https://"), 1)).map_err(io::Error::other)?;
        let secured = tls.into_iter().try_fold(endpoint, Endpoint::tls_config).map_err(io::Error::other)?;
        Self::over(secured.http2_max_header_list_size(Self::HEADER_LIMIT).connect_lazy()).await
    }

    pub async fn connect<S, F>(open: impl Fn() -> F + Send + 'static) -> Result<Self, BuildError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
        F: Future<Output = io::Result<S>> + Send + 'static,
    {
        let endpoint = Endpoint::from_static("http://localhost").http2_max_header_list_size(Self::HEADER_LIMIT);
        Self::over(endpoint.connect_with_connector_lazy(service_fn(move |_: Uri| open().map_ok(TokioIo::new).boxed()))).await
    }

    pub fn with_slots(self, slots: NonZero<usize>) -> Self { Self { slots: Arc::new(Semaphore::new(slots.get().min(Semaphore::MAX_PERMITS))), ..self } }

    async fn over(channel: Channel) -> Result<Self, BuildError> {
        let workers = ControlClient::new(channel.clone()).list_workers(ListWorkersRequest::default()).await.map_err(|status| BuildError::Connection { reason: reason(&status).into() })?;
        let default = workers.into_inner().record.into_iter().next().map_or_default(|worker| worker.platforms);
        let mut offered = default.into_iter().map(|offered| platforms::new(Os::from(&*offered.os), Arch::from(&*offered.architecture), Some(offered.variant)));
        let native = offered.next().ok_or_else(|| BuildError::Connection { reason: "it has no worker that names its platform".into() })?;
        Ok(Self { offer: Offer { native, emulated: offered.collect() }, engine: None, channel, slots: Arc::new(Semaphore::new(Semaphore::MAX_PERMITS)) })
    }

    pub(crate) fn belongs_to(&self, engine: &str) -> bool { self.engine.as_deref() == Some(engine) }

    pub(crate) async fn image(&self, request: &Request<'_>, platform: &Platform, output: Output<'_>) -> Result<Digest, BuildError> {
        let digest = Box::pin(self.build(request, platform, output)).await?;
        digest.ok_or_else(|| io::Error::other("BuildKit reported no digest of the image").into())
    }

    pub(crate) async fn build(&self, request: &Request<'_>, platform: &Platform, output: Output<'_>) -> Result<Option<Digest>, BuildError> {
        let Request { capture, build, .. } = request;
        let Build { registry, cache, sources, .. } = build;
        let annotations = build.annotations(capture);
        let exporter = |kind: &str, name: &str, pushed: &[(&str, &str)]| {
            let annotated = annotations.iter().flat_map(|(key, value)| ["index", "manifest"].map(|place| option(&format!("annotation-{place}.{key}"), value)));
            let layers = [("compression", COMPRESSION), ("name", name), ("rewrite-timestamp", "true"), ("source-date-epoch", Self::EPOCH)];
            Exporter { r#type: kind.to_owned(), attrs: annotated.chain(pushed.iter().chain(&layers).map(|(key, value)| option(key, value))).collect() }
        };
        let (image, files, archive, exporter) = match output {
            Output::Engine(image) => (Some(image), Files::Stage, None, exporter("moby", &image.whole(), &[])),
            Output::Files(files, archive) => (None, files, Some(archive), Exporter { r#type: "tar".to_owned(), ..Exporter::default() }),
            Output::Layout(image, archive) => (Some(image), Files::Stage, Some(archive), exporter("oci", &image.whole(), &[])),
            Output::Registry(image) => {
                let pushed = [("push", "true"), ("push-by-digest", "true"), ("store", "false")].into_iter().chain(insecure(registry, image)).collect::<Vec<_>>();
                (Some(image), Files::Stage, None, exporter("image", &repository(image), &pushed))
            }
        };
        let control = SolveRequest {
            exporters: vec![exporter],
            cache: Some(cache.exports(platform, registry)),
            frontend_attrs: image.map(|_| option("attest:provenance", "mode=min")).into_iter().collect(),
            source_policy: sources.map(policy),
            ..SolveRequest::default()
        };
        let solving = self.solve(request, control, image, archive, async |gateway| {
            let gateway = Gateway { cache: cache.imports(platform, registry), epoch: image.map(|_| Self::EPOCH), ..gateway };
            let request = gateway.frontend(&capture.definition, BUILD_CONTEXT, slice::from_ref(platform)).await?;
            Ok((gateway.files(request, files).await?, ()))
        });
        let (answer, ()) = solving.await?;
        Ok(answer.exporter_response.get("containerimage.digest").and_then(|digest| digest.parse().ok()))
    }

    async fn ask<T>(&self, request: &Request<'_>, question: impl AsyncFnOnce(Gateway) -> Result<T, Status>) -> Result<T, BuildError> {
        let control = SolveRequest { internal: true, ..SolveRequest::default() };
        let asking = self.solve(request, control, None, None, async |gateway| Ok((v1::frontend::Result::default(), question(Gateway { epoch: Some(Self::EPOCH), ..gateway }).await?)));
        asking.await.map(|(_, answer)| answer)
    }
}

// --- [BUILDS]

pub struct Build<'build> {
    pub builders: &'build [Builder],
    pub registry: &'build Client,
    pub secrets: &'build BTreeMap<VariableName, SecretSlice<u8>> = &BTreeMap::new(),
    pub cache: Cache = Cache { .. },
    pub sources: Option<&'build BTreeMap<String, Pin>> = None,
    pub observer: Option<Observer> = None,
}

impl Build<'_> {
    pub(crate) fn inputs(&self, capture: &Capture) -> BuildInputs { BuildInputs { capture: capture.digest(), sources: self.sources.cloned().unwrap_or_default() } }
    pub(crate) fn annotations(&self, capture: &Capture) -> BTreeMap<String, String> { capture.definition.labels.clone().into_iter().chain([self.inputs(capture).record()]).collect() }
}

impl fmt::Debug for Build<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Build").field("builders", &self.builders).field("cache", &self.cache).field("sources", &self.sources).finish_non_exhaustive()
    }
}

pub(crate) enum Output<'output> {
    Engine(&'output Reference),
    Files(Files<'output>, Archive),
    Layout(&'output Reference, Archive),
    Registry(&'output Reference),
}

pub(crate) struct Request<'build> {
    capture: &'build Capture,
    build: &'build Build<'build>,
    folders: Arc<BTreeMap<String, FileTree>>,
    secrets: Secrets,
}

impl<'build> Request<'build> {
    pub(crate) async fn new(capture: &'build Capture, build: &'build Build<'build>, secrets: Secrets) -> Result<Self, BuildError> {
        let reading = capture.folders().into_iter().map(async |(name, folder)| Ok::<_, SourceError>((name, FileTree::read(folder.clone()).await?)));
        let folders = future::join_all(reading).await.into_iter().collect::<Result<_, _>>()?;
        Ok(Self { capture, build, folders: Arc::new(folders), secrets })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Capture {
    pub fn select<'offers, K>(&self, platform: &Platform, builders: impl IntoIterator<Item = (K, &'offers Offer)>) -> Result<K, BuildError> {
        let compiles = matches!(self.definition.origin, Origin::Generated { native: true });
        let rank = |Offer { native, emulated }: &Offer| {
            let running = iter::chain([native], emulated).filter(|offered| platforms::runs(offered, platform)).collect::<Vec<_>>();
            let is_native = running.iter().any(|offered| (offered.os(), offered.architecture()) == (native.os(), native.architecture()));
            [is_native, compiles, !running.is_empty()].into_iter().position(identity)
        };
        let able = builders.into_iter().filter_map(|(builder, offer)| Some((rank(offer)?, builder)));
        able.min_by_key(|(rank, _)| *rank).map(|(_, builder)| builder).ok_or_else(|| BuildError::Unoffered { platform: Box::new(platform.clone()) })
    }
}

pub(crate) fn distinct<'platform>(platforms: impl IntoIterator<Item = &'platform Platform>) -> Vec<Platform> {
    let normalized = platforms.into_iter().cloned().map(platforms::normalized);
    normalized.sorted_by_cached_key(|platform| platforms::display(platform).to_string()).dedup().collect()
}

fn repository(image: &Reference) -> String { [image.registry(), image.repository()].join("/") }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::cache::Cache;
pub(crate) use self::cache::with_platform;
pub use self::sources::Pin;
