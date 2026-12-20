use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::pin::pin;
use core::task::{Context, Poll};
use core::time::Duration;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{Exporter, SolveRequest, SolveResponse, StatusRequest, StatusResponse};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, SourceOp, WorkerConstraints, op};
use futures::future::Either;
use futures::{StreamExt, TryStreamExt, future, stream};
use hmac_sha256::Hash;
use hyper::body::Incoming;
use hyper::client::conn::http2;
use hyper::http::uri::Scheme;
use hyper::{Request, Response, Uri};
use hyper_util::rt::{TokioExecutor, TokioIo};
use itertools::Itertools;
use oci_spec::image::{ANNOTATION_REVISION, Digest, Platform, Sha256Digest};
use prost::Message;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::time::timeout;
use tonic::body::Body;
use tower_service::Service;
use url::form_urlencoded::byte_serialize;
use url::{Host, Url};
use zirbana_docker::endpoint::{Docker, HOST_NAME, Reach, opened};
use zirbana_docker::project::Label;
use zirbana_document::application::source::SOURCE_DATE_EPOCH;
use zirbana_ssh::SshError;

use crate::acquisition::{observe_image, pull, spell_platform};
use crate::error::{Call, ImageError};
use crate::recipe::{BUILD_INPUT, Dockerfile};
use crate::repository::{Server, serve};
use crate::snapshot::{Snapshot, build_ref};

mod session;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct App<'app> {
    pub dockerfile: &'app Dockerfile,
    pub builder: &'app Platform,
    pub platform: &'app Platform,
    pub snapshot: &'app Snapshot,
    pub env: &'app BTreeMap<String, String>,
    pub name: &'app str,
}

// --- [SERVICES] ------------------------------------------------------------------------

#[derive(Clone)]
struct Connection(http2::SendRequest<Body>);

impl Service<Request<Body>> for Connection {
    type Response = Response<Incoming>;
    type Error = hyper::Error;
    type Future = impl Future<Output = Result<Response<Incoming>, hyper::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), hyper::Error>> { self.0.poll_ready(cx) }

    fn call(&mut self, req: Request<Body>) -> Self::Future { self.0.send_request(req) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn build(docker: &Docker, app: &App<'_>) -> Result<Digest, ImageError> {
    let App { dockerfile, builder, platform, snapshot, env, name } = *app;
    let rebuild = dockerfile.identity(env, snapshot, builder, platform);
    let labels = iter::chain(
        [(Label::Tree.to_string(), snapshot.tree.to_string()), (Label::Build.to_string(), rebuild.digest().to_owned())],
        snapshot.revision.map(|revision| (ANNOTATION_REVISION.to_owned(), revision.to_string())),
    );
    let arguments = iter::chain(env.iter().map(|(key, value)| (key.clone(), value.clone())), [(SOURCE_DATE_EPOCH.to_owned(), snapshot.epoch.as_second().to_string())]);
    let attributes = arguments.map(|(key, value)| (format!("build-arg:{key}"), value)).chain(labels.map(|(key, value)| (format!("label:{key}"), value)));
    match (!snapshot.submodules).then(|| session::Context::capture(snapshot)) {
        Some(context) => match context.await? {
            Some(context) => {
                let opened = identifier();
                let shared = if snapshot.prefix.as_os_str().is_empty() {
                    snapshot.tree.to_string()
                } else {
                    hash(&[snapshot.tree.as_bytes(), b"\0".as_slice(), snapshot.prefix.as_os_str().as_encoded_bytes()].concat()).to_string()
                };
                let source = SourceOp {
                    identifier: format!("local://{BUILD_INPUT}"),
                    attrs: BTreeMap::from([("local.session".to_owned(), opened.clone()), ("local.sharedkeyhint".to_owned(), shared)]),
                };
                let attributes = iter::chain(attributes, [(format!("context:{BUILD_INPUT}"), format!("input:{BUILD_INPUT}"))]);
                let options = Some((opened.as_str(), definition(op::Op::Source(source), &["source.local", "source.local.sessionid", "source.local.sharedkeyhint"])));
                let solve = execute(docker, dockerfile, builder, platform, attributes, name, options);
                Box::pin(session::serve(docker, &opened, context, solve)).await
            }
            None => build_git(docker, app, attributes).await,
        },
        None => build_git(docker, app, attributes).await,
    }
}

async fn build_git(docker: &Docker, app: &App<'_>, attributes: impl IntoIterator<Item = (String, String)>) -> Result<Digest, ImageError> {
    let served = serve(app.snapshot).await?;
    let built = solve_git(docker, app, &served, attributes).await;
    let closed = served.close().await;
    match (built, closed) {
        (result, Ok(())) => result,
        (outcome, Err(source)) => Err(ImageError::BuildCleanup { name: app.name.to_owned(), build: outcome.map_err(Box::new), source: Box::new(source.into()) }),
    }
}

async fn solve_git(docker: &Docker, app: &App<'_>, served: &Server, attributes: impl IntoIterator<Item = (String, String)>) -> Result<Digest, ImageError> {
    let App { dockerfile, builder, platform, snapshot, name, .. } = *app;
    let (host, route) = match docker.reach() {
        Reach::Lima(_) => (Host::Domain("host.lima.internal"), None),
        Reach::Socket(_) => (Host::Ipv4(Ipv4Addr::LOCALHOST), None),
        Reach::Machine(machine) => {
            let bind = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            let target = Some(served.address);
            let route = match machine.forward_remote(bind(served.address.port()), target).await {
                Err(SshError::Forward { .. }) => machine.forward_remote(bind(0), target).await?,
                route => route?,
            };
            (Host::Ipv4(Ipv4Addr::LOCALHOST), Some(route))
        }
    };
    let port = route.as_ref().map_or_else(|| served.address.port(), |scope| scope.port().get());
    #[expect(clippy::expect_used, reason = "`git://` with the engine's own host and its served port is an absolute URL")]
    let mut source = Url::parse(&format!("git://{host}:{port}")).expect("a URL of the served repository");
    #[expect(clippy::expect_used, reason = "A `git://` URL holding a host is a base, whose path takes segments")]
    source.path_segments_mut().expect("a base URL").push(&served.path);
    let fetched = [("ref", build_ref(snapshot.commit)), ("checksum", snapshot.commit.to_string())];
    source.query_pairs_mut().extend_pairs(fetched);
    if !snapshot.prefix.as_os_str().is_empty() {
        let subdir = byte_serialize(snapshot.prefix.as_os_str().as_encoded_bytes()).collect::<String>();
        source.set_query(Some(&format!("{}&subdir={subdir}", source.query().unwrap_or_default())));
    }
    source.query_pairs_mut().extend_pairs((!snapshot.submodules).then_some(("submodules", "false")));
    let attributes = iter::chain(attributes, [(format!("context:{BUILD_INPUT}"), source.into())]);
    let solved = Box::pin(solve(docker, dockerfile, builder, platform, attributes, name)).await;
    let closed = match route {
        Some(route) => route.close().await,
        None => Ok(()),
    };
    match closed {
        Ok(()) => solved,
        Err(cleanup) => Err(ImageError::BuildCleanup { name: name.to_owned(), build: solved.map_err(Box::new), source: Box::new(cleanup.into()) }),
    }
}

pub async fn solve(
    docker: &Docker,
    dockerfile: &Dockerfile,
    builder: &Platform,
    platform: &Platform,
    attributes: impl IntoIterator<Item = (String, String)>,
    name: &str,
) -> Result<Digest, ImageError> {
    execute(docker, dockerfile, builder, platform, attributes, name, None).await
}

async fn execute(
    docker: &Docker,
    dockerfile: &Dockerfile,
    builder: &Platform,
    platform: &Platform,
    attributes: impl IntoIterator<Item = (String, String)>,
    name: &str,
    context: Option<(&str, Definition)>,
) -> Result<Digest, ImageError> {
    let bases = dockerfile.builder_images.iter().zip(iter::repeat(builder)).chain(dockerfile.target_images.iter().zip(iter::repeat(platform)));
    stream::iter(bases.unique_by(|(base, wanted)| (*base, spell_platform(wanted))).map(Ok))
        .try_for_each(async |(reference, wanted)| {
            let base = reference.whole();
            match reference.digest() {
                Some(digest) => {
                    let digest = Call::Manifest { reference: base }.digest(digest.to_owned())?;
                    crate::acquisition::Image::pinned(reference, digest, None).acquire_for(docker, wanted).await.map(drop)
                }
                None => match observe_image(docker, &base, Some(wanted)).await? {
                    Some(_) => Ok(()),
                    None => pull(docker, &base, Some(wanted), None).await,
                },
            }
        })
        .await?;
    let mkfile = FileActionMkFile { path: "/Dockerfile".to_owned(), mode: 0o644, data: dockerfile.text.as_bytes().to_vec(), owner: None, timestamp: -1 };
    let action = FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(mkfile)) };
    let recipe = definition(op::Op::File(FileOp { actions: vec![action] }), &["file.base"]);
    let exported = [("rewrite-timestamp", "true"), ("oci-mediatypes", "true"), ("unpack", "false"), ("name", name)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let (session, inputs) = match context {
        Some((session, tree)) => (session.to_owned(), HashMap::from([("dockerfile".to_owned(), recipe), (BUILD_INPUT.to_owned(), tree)])),
        None => (String::new(), HashMap::from([("dockerfile".to_owned(), recipe)])),
    };
    let solve = SolveRequest {
        session,
        frontend: "dockerfile.v0".to_owned(),
        frontend_attrs: iter::chain(attributes, [("platform".to_owned(), spell_platform(platform))]).collect(),
        frontend_inputs: inputs,
        exporters: vec![Exporter { r#type: "moby".to_owned(), attrs: exported.into() }],
        ..SolveRequest::default()
    };
    let call = || Call::Solve { name: name.to_owned() };
    let SolveResponse { mut exporter_response } = request(docker, name, solve).await?;
    let digest = exporter_response.remove("containerimage.digest").ok_or_else(|| ImageError::Unanswered { subject: name.to_owned() })?;
    call().digest(digest)
}

pub async fn request(docker: &Docker, name: &str, mut request: SolveRequest) -> Result<SolveResponse, ImageError> {
    const MESSAGE_LIMIT: usize = 16 * 1024 * 1024;
    if request.r#ref.is_empty() {
        request.r#ref = identifier();
    }
    let call = || Call::Solve { name: name.to_owned() };
    let exchanged = |source, build| ImageError::Exchange { call: call(), build, source };
    #[expect(clippy::expect_used, reason = "`http`, the host name Docker's own transport names, and `/` form an absolute URI")]
    let origin = Uri::builder().scheme(Scheme::HTTP).authority(HOST_NAME).path_and_query("/").build().expect("the origin of Docker's gRPC server");
    let stream = opened(docker.reach()).await?;
    let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream)).await.map_err(|source| exchanged(source, None))?;
    let mut client = ControlClient::with_origin(Connection(sender), origin).max_encoding_message_size(MESSAGE_LIMIT).max_decoding_message_size(MESSAGE_LIMIT);
    let answered = async {
        let mut progress = client.clone();
        let status = StatusRequest { r#ref: request.r#ref.clone() };
        let mut logs = HashMap::<String, Vec<u8>>::new();
        let mut latest = String::new();
        let mut failures = Vec::new();
        let mut update = |StatusResponse { vertexes, logs: chunks, warnings, .. }: StatusResponse| {
            const LIMIT: usize = 64 * 1024;
            vertexes
                .into_iter()
                .filter(|vertex| !vertex.error.is_empty() && !matches!(vertex.error.as_str(), "canceled" | "context canceled"))
                .for_each(|vertex| {
                    if !failures.contains(&vertex.digest) {
                        failures.push(vertex.digest);
                    }
                });
            warnings.iter().for_each(|warning| tracing::warn!(build = name, vertex = %warning.vertex, "{}", String::from_utf8_lossy(&warning.short)));
            chunks.into_iter().for_each(|log| {
                let blank = log.msg.trim_ascii().is_empty();
                let output = match (blank, logs.entry(log.vertex)) {
                    (true, Entry::Vacant(_)) => return,
                    (true, Entry::Occupied(entry)) => entry.into_mut(),
                    (false, entry) => {
                        tracing::info!(build = name, vertex = %entry.key(), stream = log.stream, "{}", String::from_utf8_lossy(&log.msg).trim_end());
                        latest.clone_from(entry.key());
                        entry.or_default()
                    }
                };
                let tail = log.msg.get(log.msg.len().saturating_sub(LIMIT)..).unwrap_or_default();
                drop(output.drain(..(output.len() + tail.len()).saturating_sub(LIMIT)));
                output.extend_from_slice(tail);
            });
        };
        let mut receive = |received| match received {
            Some(Ok(value)) => {
                update(value);
                true
            }
            Some(Err(error)) => {
                tracing::warn!(build = name, %error, "BuildKit stopped sending progress");
                false
            }
            None => false,
        };
        let mut reports = pin!(stream::once(async move { progress.status(status).await.map(tonic::Response::into_inner) }).try_flatten());
        let mut solving = pin!(client.solve(request));
        let answer = loop {
            tokio::select! {
                answer = &mut solving => {
                    if answer.is_err() {
                        const FAILURE_LOG_DEADLINE: Duration = Duration::from_secs(2);
                        let drain = async {
                            while receive(reports.next().await) {}
                        };
                        let _drained = timeout(FAILURE_LOG_DEADLINE, drain).await;
                    }
                    break answer;
                }
                report = reports.next() => {
                    if !receive(report) { break solving.await; }
                }
            }
        };
        answer.map(tonic::Response::into_inner).map_err(|source| {
            let diagnose = failures.iter().find_map(|vertex| logs.get(vertex)).or_else(|| logs.get(&latest));
            let output = String::from_utf8_lossy(diagnose.map_or(&[], Vec::as_slice)).trim_end().into();
            ImageError::Unsolved { name: name.to_owned(), output, source: Box::new(source) }
        })
    };
    match future::select(pin!(answered), pin!(connection)).await {
        Either::Left((answered, _)) => answered,
        Either::Right((Ok(()), answering)) => answering.await,
        Either::Right((Err(source), answering)) => answering.await.map_err(|failure| exchanged(source, Some(Box::new(failure)))),
    }
}

fn identifier() -> String { format!("{:032x}", UnwrapErr(SysRng).random::<u128>()) }

fn definition(operation: op::Op, caps: &[&str]) -> Definition {
    let operation = Op { constraints: Some(WorkerConstraints::default()), op: Some(operation), ..Op::default() }.encode_to_vec();
    let made = hash(&operation).to_string();
    let returned = Op { inputs: vec![Input { digest: made.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    let metadata = OpMetadata { caps: caps.iter().map(|&cap| (cap.to_owned(), true)).collect(), ..OpMetadata::default() };
    Definition { def: vec![operation, returned], metadata: BTreeMap::from([(made, metadata)]), source: None }
}

pub(crate) fn hash(bytes: &[u8]) -> Digest {
    #[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
    let digest = hex::encode(Hash::hash(bytes)).parse::<Sha256Digest>().expect("a SHA-256 digest");
    Digest::from(digest)
}
