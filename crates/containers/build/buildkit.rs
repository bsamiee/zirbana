mod file_sync;
mod progress;
mod session;

use core::task::{Context, Poll};
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::error::Report;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{CacheOptions, CacheOptionsEntry, Exporter, ListWorkersRequest, SolveRequest, SolveResponse, StatusRequest};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, SourceOp, op};
use futures::{FutureExt, StreamExt, TryStreamExt, future, stream};
use hyper::body::Incoming;
use hyper::client::conn::http2;
use hyper::{Request, Response, Uri};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use itertools::Itertools;
use oci_spec::image::{Arch, Digest, Os, Platform};
use prost::Message;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;
use tokio::time;
use tokio_util::task::AbortOnDropHandle;
use tonic::body::Body;
use tower_service::Service;
use uuid::Uuid;
use zirbana_docker::Docker;
use zirbana_registry::{platforms, sha256};

pub(crate) use self::file_sync::FileTree;
pub use self::progress::Observer;
use self::progress::Progress;
use self::session::Session;
use crate::capture::{Build, Destination};
use crate::definition::{CONTEXT, ImageDefinition, part};
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, derive_more::Debug)]
pub struct Builder {
    platforms: Vec<Platform>,
    #[debug(skip)]
    client: ControlClient<Connection>,
    #[debug(skip)]
    _connection: Arc<AbortOnDropHandle<()>>,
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
        let (daemon, socket) = future::join(docker.daemon(), docker.open_stream()).await;
        daemon?;
        Self::connect(socket?, Uri::from_static("http://localhost")).await
    }

    pub async fn connect(socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, origin: Uri) -> Result<Self, BuildError> {
        const MESSAGE_LIMIT: u32 = 16 * 1024 * 1024;
        const SILENCE: Duration = Duration::from_mins(6);
        let mut transport = http2::Builder::new(TokioExecutor::new());
        transport.timer(TokioTimer::new()).keep_alive_interval(SILENCE).max_header_list_size(MESSAGE_LIMIT);
        let (sender, driving) = transport.handshake(TokioIo::new(socket)).await?;
        let connection = tokio::spawn(async move {
            if let Err(error) = driving.await {
                tracing::warn!(error = %Report::new(error), "the connection to BuildKit ended");
            }
        });
        let mut client = ControlClient::with_origin(Connection(sender), origin).max_decoding_message_size(MESSAGE_LIMIT as usize);
        let listed = client.list_workers(ListWorkersRequest::default()).await.map_err(|source| BuildError::Workers(Box::new(source)))?.into_inner();
        let offered = listed.record.into_iter().flat_map(|worker| worker.platforms);
        let platforms = offered.map(|offered| platforms::new(Os::from(&*offered.os), Arch::from(&*offered.architecture), Some(offered.variant))).collect();
        Ok(Self { platforms, client, _connection: Arc::new(AbortOnDropHandle::new(connection)) })
    }

    #[must_use]
    pub fn platforms(&self) -> &[Platform] { &self.platforms }

    pub async fn solve(&self, name: &str, request: SolveRequest, observer: Option<&Observer>) -> Result<SolveResponse, BuildError> {
        const LAST_REPORTS: Duration = Duration::from_secs(2);
        let request = if request.r#ref.is_empty() { SolveRequest { r#ref: identifier(), ..request } } else { request };
        let (mut watching, mut client) = (self.client.clone(), self.client.clone());
        let status = StatusRequest { r#ref: request.r#ref.clone() };
        let (solving, answered) = oneshot::channel::<()>();
        let answer = async move {
            let answer = client.solve(request).await.map(tonic::Response::into_inner);
            drop(solving);
            answer
        };
        let reports = stream::once(async move { watching.status(status).await.map(tonic::Response::into_inner) }).try_flatten();
        let reports = reports.take_until(answered.then(|_| time::sleep(LAST_REPORTS)));
        let progress = reports.fold(Progress::new(name, observer), |progress, report| core::future::ready(progress.after(report)));
        let (answer, progress) = future::join(answer, progress).await;
        progress.finish(answer)
    }

    pub(crate) async fn image(&self, name: &str, definition: &ImageDefinition, files: FileTree, build: &Build<'_>) -> Result<Digest, BuildError> {
        let missing = definition.secrets.iter().find(|&secret| !build.secrets.contains_key(secret));
        missing.map_or(Ok(()), |secret| Err(BuildError::Secret { name: secret.clone() }))?;
        let (session, platform) = (identifier(), definition.platforms.iter().map(platforms::display).join(","));
        let repository = [build.repository.registry(), build.repository.repository()].join("/");
        let (exporter, attributes, provenance) = match build.destination {
            Destination::Registry(_) =>
                ("image", vec![("name", &*repository), ("push", "true"), ("push-by-digest", "true"), ("store", "false")], Some(("attest:provenance".to_owned(), String::new()))),
            Destination::Engines(_) => ("moby", vec![("name", name), ("compression", "zstd")], None),
        };
        let cache = build.cache.map(|cache| part(cache, &platform).to_string());
        let imports = cache.as_ref().map(|located| ("cache-imports".to_owned(), json!([{ "Type": "registry", "Attrs": { "ref": located } }]).to_string()));
        let cache = cache.as_deref().map(|located| {
            let export = CacheOptionsEntry { r#type: "registry".to_owned(), attrs: pairs([("ref", located), ("mode", "max"), ("ignore-error", "true")]) };
            CacheOptions { exports: vec![export], ..CacheOptions::default() }
        });
        let named = [("build-arg", &definition.arguments), ("label", &definition.labels)];
        let named = named.into_iter().flat_map(|(kind, stated)| stated.iter().map(move |(key, value)| (format!("{kind}:{key}"), value.clone())));
        let frontend = [(format!("context:{CONTEXT}"), format!("input:{CONTEXT}")), ("build-arg:SOURCE_DATE_EPOCH".to_owned(), "0".to_owned()), ("platform".to_owned(), platform)];
        let dockerfile = FileActionMkFile { path: "/Dockerfile".to_owned(), mode: 0o644, data: definition.dockerfile.as_bytes().to_vec(), ..FileActionMkFile::default() };
        let dockerfile = op::Op::File(FileOp { actions: vec![FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(dockerfile)) }] });
        let context = op::Op::Source(SourceOp { identifier: format!("local://{CONTEXT}"), attrs: pairs([("local.session", &*session), ("local.sharedkeyhint", &*repository)]) });
        let request = SolveRequest {
            session: session.clone(),
            frontend: "dockerfile.v0".to_owned(),
            frontend_attrs: frontend.into_iter().chain(provenance).chain(imports).chain(named).collect(),
            frontend_inputs: HashMap::from([("dockerfile".to_owned(), input(dockerfile)), (CONTEXT.to_owned(), input(context))]),
            exporters: vec![Exporter { r#type: exporter.to_owned(), attrs: pairs(attributes.into_iter().chain([("rewrite-timestamp", "true")])) }],
            cache,
            ..SolveRequest::default()
        };
        let served = Session { credentials: build.registry.credentials().clone(), secrets: Arc::new(build.secrets.clone()) };
        let solve = self.solve(name, request, build.observer.as_ref());
        let mut answer = Box::pin(session::serve(self.client.clone(), (name, &session), files, served, solve)).await?;
        let digest = answer.exporter_response.remove("containerimage.digest").unwrap_or_default();
        digest.parse().map_err(|_| BuildError::NoDigest { name: name.to_owned() })
    }
}

fn identifier() -> String { Uuid::new_v4().simple().to_string() }

fn pairs<'value, C: FromIterator<(String, String)>>(stated: impl IntoIterator<Item = (&'static str, &'value str)>) -> C {
    stated.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect()
}

fn input(operation: op::Op) -> Definition {
    let encoded = Op { op: Some(operation), ..Op::default() }.encode_to_vec();
    let digest = sha256(&encoded).to_string();
    let result = Op { inputs: vec![Input { digest: digest.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    Definition { def: vec![encoded, result], metadata: BTreeMap::from([(digest, OpMetadata::default())]), source: None }
}
