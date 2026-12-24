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
use oci_spec::image::{Arch, Digest, Os, Platform};
use prost::Message;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::task::AbortOnDropHandle;
use tonic::body::Body;
use tower_service::Service;
use uuid::Uuid;
use zirbana_docker::Docker;
use zirbana_docker::client::AUTHORITY;
use zirbana_registry::{platforms, sha256};

pub(crate) use self::file_sync::FileTree;
pub use self::progress::Observer;
use self::progress::Progress;
use self::session::Session;
use crate::capture::{Build, Destination};
use crate::definition::{CONTEXT, ImageDefinition, part};
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Builder {
    platforms: Vec<Platform>,
    client: ControlClient<Connection>,
    _connection: Arc<AbortOnDropHandle<()>>,
}

impl fmt::Debug for Builder {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Builder").field("platforms", &self.platforms).finish_non_exhaustive() }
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
    pub async fn docker(docker: &Docker) -> Result<Self, BuildError> {
        #[expect(clippy::expect_used, reason = "The scheme http, a host name and the path / form an absolute URI")]
        let origin = Uri::builder().scheme(Scheme::HTTP).authority(AUTHORITY).path_and_query("/").build().expect("the origin of Docker's gRPC server");
        docker.daemon().await?;
        Self::connect(docker.open_stream().await?, origin).await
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
        let offered = listed.record.into_iter().flat_map(|worker| worker.platforms);
        let platforms = offered.map(|offered| platforms::new(Os::from(&*offered.os), Arch::from(&*offered.architecture), Some(offered.variant))).collect();
        Ok(Self { platforms, client, _connection: Arc::new(AbortOnDropHandle::new(connection)) })
    }

    #[must_use]
    pub fn platforms(&self) -> &[Platform] { &self.platforms }

    pub async fn solve(&self, name: &str, request: SolveRequest, observer: Option<&Observer>) -> Result<SolveResponse, BuildError> {
        let request = if request.r#ref.is_empty() { SolveRequest { r#ref: identifier(), ..request } } else { request };
        let (mut watching, mut client) = (self.client.clone(), self.client.clone());
        let status = StatusRequest { r#ref: request.r#ref.clone() };
        let mut progress = Progress::new(name, observer);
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

    pub(crate) async fn image(&self, name: &str, definition: &ImageDefinition, files: FileTree, build: &Build<'_>) -> Result<Digest, BuildError> {
        let missing = definition.secrets.iter().find(|&secret| !build.secrets.contains_key(secret));
        missing.map_or(Ok(()), |secret| Err(BuildError::Secret { name: secret.clone() }))?;
        let (session, platform, tree) = (identifier(), definition.platforms.iter().map(platforms::display).join(","), definition.tree.to_string());
        let pushed = matches!(build.destination, Destination::Registry(_));
        let repository = [build.repository.registry(), build.repository.repository()].join("/");
        let exporter = [("oci-mediatypes", "true"), ("rewrite-timestamp", "true"), ("unpack", "false"), ("push", flag(pushed)), ("push-by-digest", flag(pushed)), ("store", flag(!pushed))];
        let exporter = exporter.into_iter().chain(pushed.then_some(("name", &*repository)));
        let named = [("build-arg", &definition.arguments), ("label", &definition.labels)];
        let named = named.into_iter().flat_map(|(kind, stated)| stated.iter().map(move |(key, value)| (format!("{kind}:{key}"), value.clone())));
        let frontend = [(format!("context:{CONTEXT}"), format!("input:{CONTEXT}")), ("build-arg:SOURCE_DATE_EPOCH".to_owned(), "0".to_owned()), ("platform".to_owned(), platform.clone())];
        let provenance = pushed.then(|| ("attest:provenance".to_owned(), "mode=max".to_owned()));
        let cache = build.cache.map(|cache| part(cache, &platform).to_string());
        let cache = cache.as_deref().map(|located| {
            let entry = |options: &[(&'static str, &str)]| vec![CacheOptionsEntry { r#type: "registry".to_owned(), attrs: pairs(options.iter().copied().chain([("ref", located)])) }];
            CacheOptions { exports: entry(&[("mode", "max"), ("image-manifest", "true"), ("oci-mediatypes", "true"), ("ignore-error", "true")]), imports: entry(&[]), ..CacheOptions::default() }
        });
        let dockerfile = FileActionMkFile { path: "/Dockerfile".to_owned(), mode: 0o644, data: definition.dockerfile.as_bytes().to_vec(), owner: None, timestamp: -1 };
        let dockerfile = op::Op::File(FileOp { actions: vec![FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(dockerfile)) }] });
        let context = op::Op::Source(SourceOp { identifier: format!("local://{CONTEXT}"), attrs: pairs([("local.session", &*session), ("local.sharedkeyhint", &*tree)]) });
        let request = SolveRequest {
            session: session.clone(),
            frontend: "dockerfile.v0".to_owned(),
            frontend_attrs: frontend.into_iter().chain(provenance).chain(named).collect(),
            frontend_inputs: HashMap::from([("dockerfile".to_owned(), input(dockerfile)), (CONTEXT.to_owned(), input(context))]),
            exporters: vec![Exporter { r#type: if pushed { "image" } else { "moby" }.to_owned(), attrs: pairs(exporter) }],
            cache,
            ..SolveRequest::default()
        };
        let served = Session { credentials: build.registry.credentials().clone(), secrets: Arc::new(build.secrets.clone()) };
        let solve = self.solve(name, request, build.observer.as_ref());
        let mut answer = Box::pin(session::serve(self.client.clone(), &session, files, served, solve)).await?;
        let digest = answer.exporter_response.remove("containerimage.digest").unwrap_or_default();
        digest.parse().map_err(|_| BuildError::NoDigest { name: name.to_owned() })
    }
}

fn identifier() -> String { Uuid::new_v4().simple().to_string() }

const fn flag(set: bool) -> &'static str { if set { "true" } else { "false" } }

fn pairs<'value, C: FromIterator<(String, String)>>(stated: impl IntoIterator<Item = (&'static str, &'value str)>) -> C {
    stated.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect()
}

fn input(operation: op::Op) -> Definition {
    let encoded = Op { constraints: Some(WorkerConstraints::default()), op: Some(operation), ..Op::default() }.encode_to_vec();
    let digest = sha256(&encoded).to_string();
    let result = Op { inputs: vec![Input { digest: digest.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    Definition { def: vec![encoded, result], metadata: BTreeMap::from([(digest, OpMetadata::default())]), source: None }
}
