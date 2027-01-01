use core::num::NonZero;
use core::{fmt, iter, slice};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{self, Exporter, ListWorkersRequest, SolveRequest};
use futures::{FutureExt, TryFutureExt};
use hyper_util::rt::TokioIo;
use itertools::Itertools;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, Os, Platform};
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::sync::Semaphore;
use tonic::Status;
use tonic::transport::{self, Certificate, Channel, ClientTlsConfig, Endpoint, Uri};
use tower::service_fn;
use zirbana_docker::{Daemon, Docker, progress::Observer};
use zirbana_registry::{Client, platforms};

use self::cache::insecure;
use self::file_sync::Folders;
use self::frontend::option;
use self::gateway::Gateway;
use self::progress::reason;
use self::session::Archive;
use crate::definition::{BUILD_CONTEXT, Capture, Definition, Origin};
use crate::dockerfile::Files;
use crate::errors::BuildError;
use crate::secrets::Secrets;
use crate::variables::{VariableError, VariableName, secrets};

// --- [MODULES] -------------------------------------------------------------------------

mod cache;
mod file_sync;
mod frontend;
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

#[derive(Debug, Clone, Default)]
pub struct Tls {
    pub authority: Option<String> = None,
    pub identity: Option<Identity> = None,
}

#[derive(Debug, Clone)]
pub struct Identity {
    pub certificate: String,
    pub key: SecretString,
}

#[derive(Debug, Clone)]
pub struct Builder {
    offers: Vec<Offer>,
    engine: Option<String>,
    channel: Channel,
    slots: Arc<Semaphore>,
}

impl Builder {
    const EPOCH: &str = "0";

    pub async fn docker(docker: &Docker) -> Result<Self, BuildError> {
        let Daemon { id, info, .. } = docker.daemon().await?;
        let engine = docker.clone();
        let open = move || {
            let engine = engine.clone();
            async move { engine.open_stream().await.map_err(io::Error::other) }
        };
        let builder = Self { engine: Some(id), ..Self::connect(open).await? };
        let processors = info.ncpu.and_then(|count| usize::try_from(count).ok()).and_then(NonZero::new);
        Ok(match processors {
            Some(processors) => builder.with_slots(processors),
            None => builder,
        })
    }

    pub async fn unix(socket: &Path) -> Result<Self, BuildError> {
        let socket = socket.to_owned();
        Self::connect(move || UnixStream::connect(socket.clone())).await
    }

    pub async fn tcp(address: &str, tls: Option<&Tls>) -> Result<Self, BuildError> {
        let endpoint = |scheme: &str| Endpoint::from_shared(format!("{scheme}://{address}")).map(limited).map_err(io::Error::other);
        let endpoint = match tls {
            None => endpoint("http")?,
            Some(Tls { authority, identity }) => {
                let trusted = match authority {
                    Some(authority) => ClientTlsConfig::new().ca_certificate(Certificate::from_pem(authority)),
                    None => ClientTlsConfig::new().with_native_roots(),
                };
                let proven = identity.iter().fold(trusted, |tls, Identity { certificate, key }| tls.identity(transport::Identity::from_pem(certificate, key.expose_secret())));
                endpoint("https")?.tls_config(proven).map_err(io::Error::other)?
            }
        };
        Self::over(endpoint.connect_lazy()).await
    }

    pub async fn connect<S, F>(open: impl Fn() -> F + Send + 'static) -> Result<Self, BuildError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
        F: Future<Output = io::Result<S>> + Send + 'static,
    {
        Self::over(limited(Endpoint::from_static("http://localhost")).connect_with_connector_lazy(service_fn(move |_: Uri| open().map_ok(TokioIo::new).boxed()))).await
    }

    pub fn with_slots(self, slots: NonZero<usize>) -> Self { Self { slots: Arc::new(Semaphore::new(slots.get().min(Semaphore::MAX_PERMITS))), ..self } }

    async fn over(channel: Channel) -> Result<Self, BuildError> {
        let workers = ControlClient::new(channel.clone()).list_workers(ListWorkersRequest::default()).await.map_err(|status| BuildError::Connection { reason: reason(&status).into() })?;
        let offers = workers.into_inner().record.into_iter().filter_map(|worker| {
            let mut offered = worker.platforms.into_iter().map(|offered| platforms::new(Os::from(&*offered.os), Arch::from(&*offered.architecture), Some(offered.variant)));
            Some(Offer { native: offered.next()?, emulated: offered.collect() })
        });
        Ok(Self { offers: offers.collect(), engine: None, channel, slots: Arc::new(Semaphore::new(Semaphore::MAX_PERMITS)) })
    }

    pub fn offers(&self) -> &[Offer] { &self.offers }

    pub(crate) fn belongs_to(&self, engine: &str) -> bool { self.engine.as_deref() == Some(engine) }

    pub(crate) async fn image(&self, request: &Request<'_>, platform: &Platform, output: Output<'_>) -> Result<Digest, BuildError> {
        let digest = Box::pin(self.build(request, platform, output)).await?;
        digest.ok_or_else(|| BuildError::Solve { name: request.capture.digest().to_string(), step: None, reason: "BuildKit reported no digest of the image".into(), output: "".into() })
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
            source_policy: sources.map(Sources::policy),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Execution {
    Native,
    CrossCompiled,
    Emulated,
}

// --- [BUILDS]

pub struct Build<'build> {
    pub builders: &'build [Builder],
    pub registry: &'build Client,
    pub secrets: &'build BTreeMap<VariableName, SecretSlice<u8>> = &BTreeMap::new(),
    pub cache: Cache = Cache { .. },
    pub sources: Option<&'build Sources> = None,
    pub observer: Option<Observer> = None,
}

impl Build<'_> {
    pub(crate) fn select_secrets(&self, definition: &Definition) -> Result<Secrets, VariableError> {
        let apps = definition.apps();
        let selected = Secrets::select(apps.iter().flat_map(|app| secrets(&app.variables)), self.secrets)?;
        selected.variables(apps.iter().filter(|app| app.is_generated()).flat_map(|app| secrets(&app.variables)))?;
        Ok(selected)
    }

    pub(crate) fn annotations(&self, capture: &Capture) -> BTreeMap<String, String> {
        capture.definition.labels.clone().into_iter().chain([capture.record()]).chain(self.sources.and_then(Sources::record)).collect()
    }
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
    folders: Folders,
    secrets: Secrets,
}

impl<'build> Request<'build> {
    pub(crate) async fn new(capture: &'build Capture, build: &'build Build<'build>, secrets: Secrets) -> Result<Self, BuildError> {
        Ok(Self { capture, build, folders: Folders::read(capture.folders()).await?, secrets })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Capture {
    pub fn select<'offers, K>(&self, platform: &Platform, builders: impl IntoIterator<Item = (K, &'offers [Offer])>) -> Option<K> {
        let compiled = matches!(self.definition.origin, Origin::Generated { native: true }).then_some(Execution::CrossCompiled);
        let execution = |Offer { native, emulated }: &Offer| {
            let is_native = |offered: &Platform| (offered.os(), offered.architecture()) == (native.os(), native.architecture());
            let running = iter::chain([native], emulated).filter(|offered| platforms::runs(offered, platform));
            iter::chain(running.map(|offered| if is_native(offered) { Execution::Native } else { Execution::Emulated }), compiled).min()
        };
        let able = builders.into_iter().filter_map(|(builder, offers)| Some((offers.iter().filter_map(execution).min()?, builder)));
        able.min_by_key(|(execution, _)| *execution).map(|(_, builder)| builder)
    }
}

pub(crate) fn distinct<'platform>(platforms: impl IntoIterator<Item = &'platform Platform>) -> Vec<Platform> {
    let normalized = platforms.into_iter().cloned().map(platforms::normalized);
    normalized.sorted_by_cached_key(|platform| platforms::display(platform).to_string()).dedup().collect()
}

fn limited(endpoint: Endpoint) -> Endpoint {
    const ERROR_LIMIT: u32 = 16 * 1024 * 1024;
    endpoint.http2_max_header_list_size(ERROR_LIMIT)
}

fn repository(image: &Reference) -> String { [image.registry(), image.repository()].join("/") }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::cache::Cache;
pub(crate) use self::cache::with_platform;
pub use self::sources::{Pin, Sources};
