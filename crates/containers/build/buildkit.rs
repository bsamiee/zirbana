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

use core::num::NonZero;
use core::pin::pin;
use core::{fmt, iter, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{self, Exporter, ListWorkersRequest, SolveRequest, SolveResponse};
use futures::future::{Either, select};
use futures::{FutureExt, TryFutureExt};
use hyper_util::rt::TokioIo;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, Os, Platform};
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use tonic::Status;
use tonic::transport::{self, Certificate, Channel, ClientTlsConfig, Endpoint, Uri};
use tower::service_fn;
use tracing::Instrument;
use uuid::Uuid;
use zirbana_docker::{Daemon, Docker, progress::Observer};
use zirbana_registry::{Client, platforms};

use self::cache::insecure;
use self::file_sync::Folders;
use self::frontend::option;
use self::gateway::Gateway;
use self::progress::{Progress, reason};
use self::session::{Archive, Session};
use self::solve::{INACTIVITY, Solve};
use crate::definition::ImageDefinition;
use crate::dockerfile::{BUILD_CONTEXT, Files};
use crate::errors::BuildError;
use crate::secrets::Secrets;
use crate::variables::{VariableError, VariableName};

// --- [VALUES] --------------------------------------------------------------------------

const COMPRESSION: &str = "zstd";
const EPOCH: &str = "0";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [BUILDERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub native: Platform,
    pub emulated: Vec<Platform> = Vec::new(),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Execution {
    Native,
    CrossCompiled,
    Emulated,
}

impl Offer {
    pub(crate) fn select<'offers, K>(platform: &Platform, cross_compiles: bool, builders: impl IntoIterator<Item = (K, &'offers [Self])>) -> Option<K> {
        let executions = |offers: &[Self]| offers.iter().filter_map(|offer| offer.execution(platform, cross_compiles)).min();
        let able = builders.into_iter().filter_map(|(builder, offers)| Some((executions(offers)?, builder)));
        able.min_by_key(|(execution, _)| *execution).map(|(_, builder)| builder)
    }

    fn execution(&self, platform: &Platform, cross_compiles: bool) -> Option<Execution> {
        let is_native = |offered: &Platform| (offered.os(), offered.architecture()) == (self.native.os(), self.native.architecture());
        let running = iter::chain([&self.native], &self.emulated).filter(|offered| platforms::runs(offered, platform));
        let executions = running.map(|offered| if is_native(offered) { Execution::Native } else { Execution::Emulated });
        iter::chain(executions, cross_compiles.then_some(Execution::CrossCompiled)).min()
    }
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

    async fn over(channel: Channel) -> Result<Self, BuildError> {
        let workers = ControlClient::new(channel.clone()).list_workers(ListWorkersRequest::default()).await.map_err(|status| BuildError::Connection { reason: reason(&status).into() })?;
        let offers = workers.into_inner().record.into_iter().filter_map(|worker| {
            let mut offered = worker.platforms.into_iter().map(|offered| platforms::new(Os::from(&*offered.os), Arch::from(&*offered.architecture), Some(offered.variant)));
            Some(Offer { native: offered.next()?, emulated: offered.collect() })
        });
        Ok(Self { offers: offers.collect(), engine: None, channel, slots: Arc::new(Semaphore::new(Semaphore::MAX_PERMITS)) })
    }

    pub fn with_slots(self, slots: NonZero<usize>) -> Self { Self { slots: Arc::new(Semaphore::new(slots.get().min(Semaphore::MAX_PERMITS))), ..self } }

    pub fn offers(&self) -> &[Offer] { &self.offers }

    pub(crate) fn belongs_to(&self, engine: &str) -> bool { self.engine.as_deref() == Some(engine) }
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

impl<'output> Output<'output> {
    const fn image(&self) -> Option<&'output Reference> {
        match self {
            Self::Engine(image) | Self::Layout(image, _) | Self::Registry(image) => Some(*image),
            Self::Files(..) => None,
        }
    }

    fn options(&self, labels: &BTreeMap<String, String>) -> HashMap<String, String> {
        match self {
            Self::Engine(_) | Self::Layout(..) | Self::Registry(_) =>
                labels.iter().map(|(label, value)| option(&format!("label:{label}"), value)).chain([option("attest:provenance", "mode=min")]).collect(),
            Self::Files(..) => HashMap::new(),
        }
    }

    fn exporter(&self, annotations: &BTreeMap<String, String>, registry: &Client) -> Exporter {
        let (kind, name, pushed) = match self {
            Self::Files(..) => return Exporter { r#type: "tar".to_owned(), ..Exporter::default() },
            Self::Engine(image) => ("moby", image.whole(), Vec::new()),
            Self::Layout(image, _) => ("oci", image.whole(), Vec::new()),
            Self::Registry(image) => {
                let pushed = [("push", "true"), ("push-by-digest", "true"), ("store", "false")].into_iter().chain(insecure(registry, image));
                ("image", repository(image), pushed.collect())
            }
        };
        let annotated = annotations.iter().flat_map(|(key, value)| ["index", "manifest"].map(|place| option(&format!("annotation-{place}.{key}"), value)));
        let layers = [("compression", COMPRESSION), ("name", name.as_str()), ("rewrite-timestamp", "true"), ("source-date-epoch", EPOCH)];
        Exporter { r#type: kind.to_owned(), attrs: annotated.chain(pushed.into_iter().chain(layers).map(|(key, value)| option(key, value))).collect() }
    }
}

pub(crate) struct Request<'build> {
    definition: &'build ImageDefinition,
    build: &'build Build<'build>,
    folders: Folders,
    secrets: Secrets,
}

impl<'build> Request<'build> {
    pub(crate) async fn new(definition: &'build ImageDefinition, build: &'build Build<'build>, secrets: Secrets) -> Result<Self, BuildError> {
        Ok(Self { definition, build, folders: Folders::read(definition.build.folders(BUILD_CONTEXT)).await?, secrets })
    }

    fn solve(&self, control: SolveRequest, image: Option<&Reference>, archive: Option<Archive>) -> Solve {
        let Build { registry, observer, .. } = self.build;
        let name = image.map_or_else(|| self.definition.digest().to_string(), Reference::whole);
        Solve {
            request: SolveRequest { r#ref: unique_id(), session: unique_id(), ..control },
            session: Session {
                credentials: Arc::clone(registry.credentials()),
                folders: self.folders.clone(),
                secrets: self.secrets.clone(),
                shared_key: image.map_or_default(repository),
                archive: Mutex::new(archive),
            },
            progress: Progress::new(&name, observer.clone(), self.secrets.mask()),
        }
    }

    async fn explained(&self, failure: BuildError) -> BuildError {
        let BuildError::Dockerfile { image: Some(image), .. } = &failure else { return failure };
        match self.build.registry.resolve(image).await {
            Err(refused) if matches!(refused.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::ResourceBusy) => refused.into(),
            Ok(_) | Err(_) => failure,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Build<'_> {
    pub(crate) fn select_secrets(&self, definition: &ImageDefinition) -> Result<Secrets, VariableError> {
        let apps = definition.build.with_apps();
        let secrets = Secrets::select(apps.iter().flat_map(|app| &app.variables.secrets), self.secrets)?;
        secrets.variables(apps.iter().filter(|app| app.declared().is_none()).flat_map(|app| &app.variables.secrets))?;
        Ok(secrets)
    }

    pub(crate) fn annotations(&self, definition: &ImageDefinition) -> BTreeMap<String, String> {
        let origin = iter::once(definition.record()).chain(self.sources.and_then(Sources::record));
        definition.labels.clone().into_iter().chain(origin).collect()
    }
}

impl Builder {
    pub(crate) async fn image(&self, request: &Request<'_>, platform: &Platform, output: Output<'_>) -> Result<Digest, BuildError> {
        let name = output.image().map_or_default(Reference::whole);
        let answer = Box::pin(self.build(request, platform, output)).await?;
        let digest = answer.exporter_response.get("containerimage.digest").and_then(|digest| digest.parse().ok());
        digest.ok_or_else(|| BuildError::Solve { name, step: None, reason: "BuildKit reported no digest of the image".into(), output: "".into() })
    }

    pub(crate) async fn build(&self, request: &Request<'_>, platform: &Platform, output: Output<'_>) -> Result<SolveResponse, BuildError> {
        let Request { definition, build, .. } = request;
        let Build { registry, cache, sources, .. } = build;
        let (image, options) = (output.image(), output.options(&definition.labels));
        let control = SolveRequest {
            exporters: vec![output.exporter(&build.annotations(definition), registry)],
            cache: Some(cache.exports(platform, registry)),
            frontend_attrs: options.clone(),
            source_policy: sources.map(Sources::policy),
            ..SolveRequest::default()
        };
        let (files, archive) = match output {
            Output::Engine(_) | Output::Registry(_) => (Files::Stage, None),
            Output::Files(files, archive) => (files, Some(archive)),
            Output::Layout(_, archive) => (Files::Stage, Some(archive)),
        };
        let solve = request.solve(control, image, archive);
        let gateway = Gateway { cache: cache.imports(platform, registry), epoch: image.map(|_| EPOCH), ..self.gateway(&solve)? };
        let solving = async |gateway: &Gateway| {
            let frontend = gateway.frontend(&definition.build, BUILD_CONTEXT, slice::from_ref(platform)).await?.with_options(options);
            Ok::<_, Status>((gateway.files(&frontend, files).await?, ()))
        };
        match self.run(solve, &gateway, solving).await {
            Ok((answer, ())) => Ok(answer),
            Err(failure) => Err(request.explained(failure).await),
        }
    }

    pub(crate) async fn sources(&self, request: &Request<'_>, platforms: &[Platform]) -> Result<Sources, BuildError> {
        self.ask(request, async |gateway: Gateway| gateway.sources(&request.definition.build, platforms).await).await
    }

    pub(crate) async fn paths(&self, request: &Request<'_>, platform: &Platform) -> Result<BTreeSet<String>, BuildError> {
        self.ask(request, async |gateway: Gateway| gateway.paths(&request.definition.build, platform).await).await
    }

    async fn ask<T>(&self, request: &Request<'_>, question: impl AsyncFnOnce(Gateway) -> Result<T, Status>) -> Result<T, BuildError> {
        let solve = request.solve(SolveRequest { internal: true, ..SolveRequest::default() }, None, None);
        let gateway = Gateway { epoch: Some(EPOCH), ..self.gateway(&solve)? };
        let asking = async |gateway: &Gateway| Ok::<_, Status>((v1::frontend::Result::default(), question(gateway.clone()).await?));
        match self.run(solve, &gateway, asking).await {
            Ok((_, answer)) => Ok(answer),
            Err(failure) => Err(request.explained(failure).await),
        }
    }

    // --- [SOLVES]

    fn gateway(&self, Solve { request, .. }: &Solve) -> Result<Gateway, BuildError> {
        let native = self.offers.first().map(|offer| offer.native.clone());
        Ok(Gateway::new(self.channel.clone(), &request.r#ref, request.session.clone(), native).map_err(io::Error::other)?)
    }

    async fn run<T>(&self, solve: Solve, gateway: &Gateway, evaluation: impl AsyncFnOnce(&Gateway) -> Result<(v1::frontend::Result, T), Status>) -> Result<(SolveResponse, T), BuildError> {
        let lost = |status: Status| BuildError::Connection { reason: reason(&status).into() };
        let slot = Arc::clone(&self.slots).acquire_owned().await.map_err(io::Error::other)?;
        let cancellation = CancellationToken::new();
        let _caller = cancellation.clone().drop_guard();
        let solving = solve.open(self.channel.clone()).await.run(self.channel.clone(), cancellation).inspect(move |_| drop(slot));
        let solving = tokio::spawn(Box::pin(solving.in_current_span()));
        let running = async { solving.await.map_err(io::Error::from)? };
        let evaluating = async {
            let (answer, value) = evaluation(gateway).await.map_or_else(|status| (Err(status.clone()), Err(status)), |(answer, value)| (Ok(answer), Ok(value)));
            gateway.finish(answer).await.and(value)
        };
        match select(pin!(running), pin!(evaluating)).await {
            Either::Left((answer, evaluating)) => Ok((answer?, evaluating.await.map_err(lost)?)),
            Either::Right((Ok(value), running)) => Ok((running.await?, value)),
            Either::Right((Err(status), running)) => match timeout(INACTIVITY, running).await {
                Ok(Err(failure)) => Err(failure),
                Ok(Ok(_)) | Err(_) => Err(lost(status)),
            },
        }
    }
}

fn limited(endpoint: Endpoint) -> Endpoint {
    const ERROR_LIMIT: u32 = 16 * 1024 * 1024;
    endpoint.http2_max_header_list_size(ERROR_LIMIT)
}

fn repository(image: &Reference) -> String { [image.registry(), image.repository()].join("/") }

fn unique_id() -> String { Uuid::new_v4().simple().to_string() }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::cache::Cache;
pub(crate) use self::cache::with_platform;
pub use self::sources::{Pin, Sources};
