mod file_sync;
mod progress;
mod session;

use core::iter;
use core::pin::pin;
use core::task::{Context, Poll};
use std::collections::{BTreeMap, HashMap};

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{Exporter, SolveRequest, SolveResponse, StatusRequest};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, SourceOp, WorkerConstraints, op};
use futures::future::Either;
use futures::{StreamExt, TryStreamExt, future, stream};
use hyper::body::Incoming;
use hyper::client::conn::http2;
use hyper::http::uri::Scheme;
use hyper::{Request, Response, Uri};
use hyper_util::rt::{TokioExecutor, TokioIo};
use itertools::Itertools;
use oci_spec::image::{Digest, Platform};
use prost::Message;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::io::{AsyncRead, AsyncWrite};
use tonic::body::Body;
use tower_service::Service;
use zirbana_docker::Docker;
use zirbana_docker::client::AUTHORITY;
use zirbana_registry::{PinnedImage, platforms};

use self::file_sync::FileTree;
use self::progress::Progress;
use crate::definition::{CONTEXT, ImageDefinition, hash};
use crate::errors::BuildError;
use crate::source::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct ImageBuild<'build> {
    pub name: &'build str,
    pub definition: &'build ImageDefinition,
    pub source: &'build Snapshot,
    pub builder: &'build Platform,
    pub platform: &'build Platform,
    pub labels: &'build BTreeMap<String, String>,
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

pub async fn build(docker: &Docker, image: &ImageBuild<'_>) -> Result<Digest, BuildError> {
    let ImageBuild { name, definition, source, builder, platform, labels } = *image;
    let (files, acquired) = future::join(FileTree::read(source), acquire(docker, definition, builder, platform)).await;
    acquired?;
    let files = files?;
    let session = identifier();
    let shared = hash(&[source.tree().as_bytes(), b"\0".as_slice(), source.prefix().as_os_str().as_encoded_bytes()].concat()).to_string();
    let context = SourceOp { identifier: format!("local://{CONTEXT}"), attrs: BTreeMap::from([("local.session".to_owned(), session.clone()), ("local.sharedkeyhint".to_owned(), shared)]) };
    let dockerfile = FileActionMkFile { path: "/Dockerfile".to_owned(), mode: 0o644, data: definition.dockerfile.as_bytes().to_vec(), owner: None, timestamp: -1 };
    let dockerfile = FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(dockerfile)) };
    let inputs = HashMap::from([
        ("dockerfile".to_owned(), operation(op::Op::File(FileOp { actions: vec![dockerfile] }), &["file.base"])),
        (CONTEXT.to_owned(), operation(op::Op::Source(context), &["source.local", "source.local.sessionid", "source.local.sharedkeyhint"])),
    ]);
    let arguments = definition.arguments.iter().map(|(key, value)| (format!("build-arg:{key}"), value.clone()));
    let attributes = arguments
        .chain([
            ("build-arg:SOURCE_DATE_EPOCH".to_owned(), "0".to_owned()),
            (format!("context:{CONTEXT}"), format!("input:{CONTEXT}")),
            ("platform".to_owned(), platforms::display(platform).to_string()),
        ])
        .chain(labels.iter().map(|(key, value)| (format!("label:{key}"), value.clone())));
    let exported = [("rewrite-timestamp", "true"), ("oci-mediatypes", "true"), ("unpack", "false"), ("name", name)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let request = SolveRequest {
        session: session.clone(),
        frontend: "dockerfile.v0".to_owned(),
        frontend_attrs: attributes.collect(),
        frontend_inputs: inputs,
        exporters: vec![Exporter { r#type: "moby".to_owned(), attrs: exported.into() }],
        ..SolveRequest::default()
    };
    #[expect(clippy::expect_used, reason = "The scheme http, a host name and the path / form an absolute URI")]
    let origin = Uri::builder().scheme(Scheme::HTTP).authority(AUTHORITY).path_and_query("/").build().expect("the origin of Docker's gRPC server");
    let socket = docker.open_stream().await?;
    let mut answer = Box::pin(connected(socket, origin, name, async |client| Box::pin(session::serve(client.clone(), &session, files, submit(client, name, request))).await)).await?;
    let digest = answer.exporter_response.remove("containerimage.digest").and_then(|digest| digest.parse().ok());
    digest.ok_or_else(|| BuildError::NoDigest { name: name.to_owned() })
}

pub async fn solve(socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, origin: Uri, name: &str, request: SolveRequest) -> Result<SolveResponse, BuildError> {
    Box::pin(connected(socket, origin, name, async |client| submit(client, name, request).await)).await
}

async fn acquire(docker: &Docker, definition: &ImageDefinition, builder: &Platform, platform: &Platform) -> Result<(), BuildError> {
    let bases = definition.builder_images.iter().zip(iter::repeat(builder)).chain(definition.target_images.iter().zip(iter::repeat(platform)));
    let pulling = bases.unique_by(|(image, wanted)| (*image, platforms::display(wanted).to_string())).map(async |(image, wanted)| docker.acquire(&PinnedImage::parse(image)?, Some(wanted)).await);
    Ok(future::join_all(pulling).await.into_iter().try_for_each(|pulled| pulled.map(drop))?)
}

async fn connected<T>(
    socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    origin: Uri,
    name: &str,
    run: impl AsyncFnOnce(ControlClient<Connection>) -> Result<T, BuildError>,
) -> Result<T, BuildError> {
    const MESSAGE_LIMIT: usize = 16 * 1024 * 1024;
    let failed = |source| BuildError::Connection { name: name.to_owned(), source };
    let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(socket)).await.map_err(failed)?;
    let client = ControlClient::with_origin(Connection(sender), origin).max_encoding_message_size(MESSAGE_LIMIT).max_decoding_message_size(MESSAGE_LIMIT);
    match future::select(pin!(run(client)), pin!(connection)).await {
        Either::Left((answered, _)) => answered,
        Either::Right((Ok(()), answering)) => answering.await,
        Either::Right((Err(source), answering)) => answering.await.map_err(|failure| if matches!(failure, BuildError::Solve { .. }) { failure } else { failed(source) }),
    }
}

async fn submit(mut client: ControlClient<Connection>, name: &str, request: SolveRequest) -> Result<SolveResponse, BuildError> {
    let request = if request.r#ref.is_empty() { SolveRequest { r#ref: identifier(), ..request } } else { request };
    let mut watching = client.clone();
    let status = StatusRequest { r#ref: request.r#ref.clone() };
    let mut progress = Progress::new(name);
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
    answer.map(tonic::Response::into_inner).map_err(|source| BuildError::Solve { name: name.to_owned(), output: progress.failure().into(), source: Box::new(source) })
}

fn identifier() -> String { format!("{:032x}", UnwrapErr(SysRng).random::<u128>()) }

fn operation(operation: op::Op, capabilities: &[&str]) -> Definition {
    let encoded = Op { constraints: Some(WorkerConstraints::default()), op: Some(operation), ..Op::default() }.encode_to_vec();
    let digest = hash(&encoded).to_string();
    let result = Op { inputs: vec![Input { digest: digest.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    let metadata = OpMetadata { caps: capabilities.iter().map(|&capability| (capability.to_owned(), true)).collect(), ..OpMetadata::default() };
    Definition { def: vec![encoded, result], metadata: BTreeMap::from([(digest, metadata)]), source: None }
}
