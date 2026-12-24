mod file_sync;
mod progress;
mod session;

use core::fmt;
use core::pin::pin;
use core::task::{Context, Poll};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{CacheOptions, CacheOptionsEntry, Exporter, ListWorkersRequest, SolveRequest, SolveResponse, StatusRequest};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, SourceOp, WorkerConstraints, op};
use futures::{StreamExt, TryStreamExt, stream};
use hyper::body::Incoming;
use hyper::client::conn::http2;
use hyper::http::uri::Scheme;
use hyper::{Request, Response, Uri};
use hyper_util::rt::{TokioExecutor, TokioIo};
use itertools::Itertools;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, Os, Platform};
use prost::Message;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::task::AbortOnDropHandle;
use tonic::body::Body;
use tower_service::Service;
use zirbana_docker::client::AUTHORITY;
use zirbana_docker::{Daemon, Docker, ImageStore};
use zirbana_registry::{AuthConfig, platforms};

pub(crate) use self::file_sync::FileTree;
pub use self::progress::Observer;
use self::progress::Progress;
use self::session::Session;
use crate::definition::{CONTEXT, ImageDefinition, hash};
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Builder {
    pub credentials: AuthConfig,
    pub secrets: BTreeMap<String, SecretString>,
    pub cache: Option<Reference>,
    pub observer: Option<Observer>,
    platforms: Vec<Platform>,
    engine: Option<(Docker, ImageStore)>,
    client: ControlClient<Connection>,
    _connection: Arc<AbortOnDropHandle<()>>,
}

impl fmt::Debug for Builder {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Builder").field("platforms", &self.platforms).field("cache", &self.cache).finish_non_exhaustive() }
}

#[derive(Clone)]
struct Connection(http2::SendRequest<Body>);

impl Service<Request<Body>> for Connection {
    type Response = Response<Incoming>;
    type Error = hyper::Error;
    type Future = impl Future<Output = Result<Response<Incoming>, hyper::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), hyper::Error>> { self.0.poll_ready(cx) }

    fn call(&mut self, request: Request<Body>) -> Self::Future { self.0.send_request(request) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Builder {
    pub async fn docker(docker: &Docker, daemon: &Daemon) -> Result<Self, BuildError> {
        #[expect(clippy::expect_used, reason = "The scheme http, a host name and the path / form an absolute URI")]
        let origin = Uri::builder().scheme(Scheme::HTTP).authority(AUTHORITY).path_and_query("/").build().expect("the origin of Docker's gRPC server");
        Ok(Self { engine: Some((docker.clone(), daemon.store)), ..Self::connect(docker.open_stream().await?, origin).await? })
    }

    pub async fn connect(socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, origin: Uri) -> Result<Self, BuildError> {
        const MESSAGE_LIMIT: usize = 16 * 1024 * 1024;
        let (sender, driving) = http2::handshake(TokioExecutor::new(), TokioIo::new(socket)).await?;
        let connection = tokio::spawn(async move {
            if let Err(error) = driving.await {
                tracing::warn!(%error, "the connection to BuildKit ended");
            }
        });
        let mut client = ControlClient::with_origin(Connection(sender), origin).max_encoding_message_size(MESSAGE_LIMIT).max_decoding_message_size(MESSAGE_LIMIT);
        let listed = client.list_workers(ListWorkersRequest::default()).await.map_err(|source| BuildError::Workers(Box::new(source)))?.into_inner();
        let platforms = listed.record.into_iter().flat_map(|worker| worker.platforms).map(|offered| {
            let mut platform = Platform::default();
            platform.set_os(Os::from(offered.os.as_str())).set_architecture(Arch::from(offered.architecture.as_str())).set_variant(Some(offered.variant).filter(|variant| !variant.is_empty()));
            platform
        });
        Ok(Self {
            credentials: AuthConfig::default(),
            secrets: BTreeMap::new(),
            cache: None,
            observer: None,
            platforms: platforms.collect(),
            engine: None,
            client,
            _connection: Arc::new(AbortOnDropHandle::new(connection)),
        })
    }

    #[must_use]
    pub fn platforms(&self) -> &[Platform] { &self.platforms }

    pub(crate) const fn engine(&self) -> Option<&(Docker, ImageStore)> { self.engine.as_ref() }

    pub async fn solve(&self, name: &str, request: SolveRequest) -> Result<SolveResponse, BuildError> {
        let request = if request.r#ref.is_empty() { SolveRequest { r#ref: identifier(), ..request } } else { request };
        let (mut watching, mut client) = (self.client.clone(), self.client.clone());
        let status = StatusRequest { r#ref: request.r#ref.clone() };
        let mut progress = Progress::new(name, self.observer.as_ref());
        let mut reports = pin!(stream::once(async move { watching.status(status).await.map(tonic::Response::into_inner) }).try_flatten());
        let mut solving = pin!(client.solve(request));
        let answer = loop {
            tokio::select! {
                answer = &mut solving => {
                    if answer.is_err() {
                        progress.drain(&mut reports).await;
                    }
                    break answer;
                }
                report = reports.next() => {
                    if !progress.record(report) { break solving.await; }
                }
            }
        };
        answer.map(tonic::Response::into_inner).map_err(|source| {
            let (step, output) = progress.failure();
            BuildError::Solve { name: name.to_owned(), step, output, source: Box::new(source) }
        })
    }

    pub(crate) async fn image(&self, name: &str, definition: &ImageDefinition, files: FileTree, push: Option<&AuthConfig>) -> Result<Digest, BuildError> {
        definition.secrets.iter().find(|&secret| !self.secrets.contains_key(secret)).map_or(Ok(()), |missing| Err(BuildError::Secret { name: missing.clone() }))?;
        let session = identifier();
        let tree = definition.tree.to_string();
        let context = SourceOp { identifier: format!("local://{CONTEXT}"), attrs: BTreeMap::from([("local.session".to_owned(), session.clone()), ("local.sharedkeyhint".to_owned(), tree)]) };
        let dockerfile = FileActionMkFile { path: "/Dockerfile".to_owned(), mode: 0o644, data: definition.dockerfile.as_bytes().to_vec(), owner: None, timestamp: -1 };
        let dockerfile = FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(dockerfile)) };
        let inputs = HashMap::from([
            ("dockerfile".to_owned(), operation(op::Op::File(FileOp { actions: vec![dockerfile] }), &["file.base"])),
            (CONTEXT.to_owned(), operation(op::Op::Source(context), &["source.local", "source.local.sessionid", "source.local.sharedkeyhint"])),
        ]);
        let platform = definition.platforms.iter().map(platforms::display).join(",");
        let attributes = [("build-arg:SOURCE_DATE_EPOCH".to_owned(), "0".to_owned()), (format!("context:{CONTEXT}"), format!("input:{CONTEXT}")), ("platform".to_owned(), platform.clone())]
            .into_iter()
            .chain(definition.arguments.iter().map(|(key, value)| (format!("build-arg:{key}"), value.clone())))
            .chain(definition.labels.iter().map(|(key, value)| (format!("label:{key}"), value.clone())))
            .chain(push.map(|_| ("attest:provenance".to_owned(), "mode=max".to_owned())));
        let exported =
            [("rewrite-timestamp", "true"), ("oci-mediatypes", "true"), ("unpack", "false")].into_iter().chain(push.into_iter().flat_map(|_| [("name", name), ("push", "true"), ("store", "false")]));
        let cache = self.cache.as_ref().map(|cache| {
            let tag = format!("{}-{}", cache.tag().unwrap_or("cache"), platform.replace(['/', ','], "-"));
            let located = Reference::with_tag(cache.registry().to_owned(), cache.repository().to_owned(), tag).to_string();
            let entry = |options: &[(&str, &str)]| CacheOptionsEntry {
                r#type: "registry".to_owned(),
                attrs: options.iter().copied().chain([("ref", located.as_str())]).map(|(key, value)| (key.to_owned(), value.to_owned())).collect(),
            };
            CacheOptions {
                exports: vec![entry(&[("mode", "max"), ("image-manifest", "true"), ("oci-mediatypes", "true"), ("ignore-error", "true")])],
                imports: vec![entry(&[])],
                ..CacheOptions::default()
            }
        });
        let request = SolveRequest {
            session: session.clone(),
            frontend: "dockerfile.v0".to_owned(),
            frontend_attrs: attributes.collect(),
            frontend_inputs: inputs,
            exporters: vec![Exporter { r#type: if push.is_some() { "image" } else { "moby" }.to_owned(), attrs: exported.map(|(key, value)| (key.to_owned(), value.to_owned())).collect() }],
            cache,
            ..SolveRequest::default()
        };
        let served = Session { files, credentials: push.into_iter().chain([&self.credentials]).cloned().collect(), secrets: self.secrets.clone() };
        let solved = Box::pin(session::serve(self.client.clone(), &session, served, self.solve(name, request))).await;
        let mut answer = solved.map_err(|failure| match failure {
            BuildError::Solve { step: Some(step), source, .. } if let Some(image) = definition.images.iter().find(|image| step.contains(image.as_str())) =>
                BuildError::BaseImage { image: image.clone(), source },
            failure => failure,
        })?;
        let digest = answer.exporter_response.remove("containerimage.digest").and_then(|digest| digest.parse().ok());
        digest.ok_or_else(|| BuildError::NoDigest { name: name.to_owned() })
    }
}

fn identifier() -> String { format!("{:032x}", UnwrapErr(SysRng).random::<u128>()) }

fn operation(operation: op::Op, capabilities: &[&str]) -> Definition {
    let encoded = Op { constraints: Some(WorkerConstraints::default()), op: Some(operation), ..Op::default() }.encode_to_vec();
    let digest = hash(&encoded).to_string();
    let result = Op { inputs: vec![Input { digest: digest.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    let metadata = OpMetadata { caps: capabilities.iter().map(|&capability| (capability.to_owned(), true)).collect(), ..OpMetadata::default() };
    Definition { def: vec![encoded, result], metadata: BTreeMap::from([(digest, metadata)]), source: None }
}
