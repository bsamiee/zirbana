use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::pin::pin;
use core::task::{Context, Poll};
use std::collections::{BTreeMap, HashMap};

use bollard::query_parameters::InspectImageOptions;
use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{Exporter, SolveRequest, SolveResponse, StatusRequest};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, WorkerConstraints, op};
use futures::future::Either;
use futures::{TryStreamExt, future, stream};
use hmac_sha256::Hash;
use hyper::body::Incoming;
use hyper::client::conn::http2;
use hyper::http::uri::Scheme;
use hyper::{Request, Response, Uri};
use hyper_util::rt::{TokioExecutor, TokioIo};
use itertools::Itertools;
use oci_spec::image::{ANNOTATION_REVISION, Arch, Digest, Os, Platform, Sha256Digest};
use prost::Message;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tonic::body::Body;
use tower_service::Service;
use url::form_urlencoded::byte_serialize;
use url::{Host, Url};
use zirbana_docker::{Docker, HOST_NAME, Label, Reach, gone, opened};
use zirbana_document::{SOURCE, SOURCE_DATE_EPOCH};
use zirbana_ssh::{SshError, Unforwarded, forwarded};

use crate::acquisition::{pull, spell_platform};
use crate::recipe::Dockerfile;
use crate::repository::RepositoryServer;
use crate::snapshot::{Snapshot, build_ref};
use crate::{Call, ImageError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct App<'app> {
    pub dockerfile: &'app Dockerfile,
    pub builder: &'app Platform,
    pub platform: &'app Platform,
    pub snapshot: &'app Snapshot,
    pub served: &'app RepositoryServer,
    pub env: &'app BTreeMap<String, String>,
    pub rebuild: &'app str,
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
    let App { dockerfile: Dockerfile { text, bases }, builder, platform, snapshot, served, env, rebuild, name } = *app;
    let (host, route) = match docker.reach() {
        Reach::Guest { socket: _, lima: _, limactl: _ } => (Host::Domain("host.lima.internal"), None),
        Reach::Socket(_) => (Host::Ipv4(Ipv4Addr::LOCALHOST), None),
        Reach::Machine(machine) => {
            let local = SocketAddr::from((Ipv4Addr::LOCALHOST, served.port));
            let route = match forwarded(machine, served.port.into(), local).await {
                Err(SshError::Forward { reason: Unforwarded::Held, .. }) => forwarded(machine, 0, local).await?,
                route => route?,
            };
            (Host::Ipv4(Ipv4Addr::LOCALHOST), Some(route))
        }
    };
    let port = route.as_ref().map_or_else(|| u32::from(served.port), zirbana_ssh::Forward::port);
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
    let arguments =
        iter::chain(env.iter().map(|(key, value)| (key.clone(), value.clone())), [(SOURCE.to_owned(), source.into()), (SOURCE_DATE_EPOCH.to_owned(), snapshot.epoch.as_second().to_string())]);
    let labels = iter::chain(
        [(Label::Tree.to_string(), snapshot.tree.to_string()), (Label::Build.to_string(), rebuild.to_owned())],
        snapshot.revision.map(|revision| (ANNOTATION_REVISION.to_owned(), revision.to_string())),
    );
    let attributes = arguments.map(|(key, value)| (format!("build-arg:{key}"), value)).chain(labels.map(|(key, value)| (format!("label:{key}"), value)));
    let solved = Box::pin(solve(docker, text, bases.iter().copied(), builder, platform, attributes, name)).await;
    let closed = match route {
        Some(route) => route.close().await,
        None => Ok(()),
    };
    match (solved, closed) {
        (Ok(digest), closed) => closed.map(|()| digest).map_err(ImageError::from),
        (Err(failed), closed) => {
            closed.unwrap_or_else(|error| tracing::warn!(%port, %error, "could not close the build's remote port"));
            Err(failed)
        }
    }
}

pub async fn solve(
    docker: &Docker,
    dockerfile: &str,
    bases: impl IntoIterator<Item = &str>,
    builder: &Platform,
    platform: &Platform,
    attributes: impl IntoIterator<Item = (String, String)>,
    name: &str,
) -> Result<Digest, ImageError> {
    let platforms = iter::once(builder).chain((spell_platform(builder) != spell_platform(platform)).then_some(platform));
    stream::iter(bases.into_iter().unique().map(Ok))
        .try_for_each(async |base| {
            let inspected = gone(docker.inspect_image(base, Some(InspectImageOptions { manifests: true, platform: None })).await)?;
            let stored = |wanted: &Platform| {
                let matches = |os: Option<&str>, arch: Option<&str>, variant: Option<&str>| {
                    os.is_some_and(|os| Os::from(os) == *wanted.os())
                        && arch.is_some_and(|arch| Arch::from(arch) == *wanted.architecture())
                        && wanted.variant().as_deref().is_none_or(|wanted| variant == Some(wanted))
                };
                inspected.as_ref().is_some_and(|image| match &image.manifests {
                    Some(manifests) => manifests
                        .iter()
                        .filter(|manifest| manifest.available)
                        .filter_map(|manifest| manifest.image_data.as_ref())
                        .any(|data| matches(data.platform.os.as_deref(), data.platform.architecture.as_deref(), data.platform.variant.as_deref())),
                    None => matches(image.os.as_deref(), image.architecture.as_deref(), image.variant.as_deref()),
                })
            };
            let missing = platforms.clone().filter(|required| !stored(required));
            stream::iter(missing.map(Ok)).try_for_each(async |wanted| pull(docker, base, Some(wanted), None).await).await
        })
        .await?;
    let mkfile = FileActionMkFile { path: "/Dockerfile".to_owned(), mode: 0o644, data: dockerfile.as_bytes().to_vec(), owner: None, timestamp: -1 };
    let action = FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(mkfile)) };
    let file = Op { constraints: Some(WorkerConstraints::default()), op: Some(op::Op::File(FileOp { actions: vec![action] })), ..Op::default() }.encode_to_vec();
    let made = hash(&file).to_string();
    let returned = Op { inputs: vec![Input { digest: made.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    let metadata = OpMetadata { caps: BTreeMap::from([("file.base".to_owned(), true)]), ..OpMetadata::default() };
    let definition = Definition { def: vec![file, returned], metadata: BTreeMap::from([(made, metadata)]), source: None };
    let exported = [("rewrite-timestamp", "true"), ("oci-mediatypes", "true"), ("unpack", "false"), ("name", name)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let reference = format!("{:032x}", UnwrapErr(SysRng).random::<u128>());
    let request = SolveRequest {
        r#ref: reference,
        frontend: "dockerfile.v0".to_owned(),
        frontend_attrs: iter::chain(attributes, [("platform".to_owned(), spell_platform(platform))]).collect(),
        frontend_inputs: HashMap::from([("dockerfile".to_owned(), definition)]),
        exporters: vec![Exporter { r#type: "moby".to_owned(), attrs: exported.into() }],
        ..SolveRequest::default()
    };
    let call = || Call::Solve { name: name.to_owned() };
    let exchanged = |source| ImageError::Exchange { call: call(), source };
    #[expect(clippy::expect_used, reason = "`http`, the host name Docker's own transport names, and `/` form an absolute URI")]
    let origin = Uri::builder().scheme(Scheme::HTTP).authority(HOST_NAME).path_and_query("/").build().expect("the origin of Docker's gRPC server");
    let stream = opened(docker.reach()).await?;
    let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream)).await.map_err(exchanged)?;
    let mut client = ControlClient::with_origin(Connection(sender), origin);
    let answered = async {
        let mut progress = client.clone();
        let status = StatusRequest { r#ref: request.r#ref.clone() };
        let mut last = Vec::new();
        let reports = async {
            let mut responses = progress.status(status).await?.into_inner();
            while let Some(update) = responses.message().await? {
                for log in update.logs.into_iter().filter(|log| !log.msg.trim_ascii().is_empty()) {
                    tracing::info!(build = name, vertex = %log.vertex, stream = log.stream, "{}", String::from_utf8_lossy(&log.msg).trim_end());
                    last = log.msg;
                }
            }
            Ok::<_, tonic::Status>(())
        };
        let mut solve = pin!(client.solve(request));
        let answer = tokio::select! {
            result = reports => {
                if let Err(error) = result {
                    tracing::warn!(build = name, %error, "BuildKit stopped sending progress");
                }
                solve.await
            }
            result = &mut solve => result,
        };
        answer.map(tonic::Response::into_inner).map_err(|source| {
            let output = String::from_utf8_lossy(&last).trim_end().into();
            ImageError::Unsolved { name: name.to_owned(), output, source: Box::new(source) }
        })
    };
    let SolveResponse { exporter_response } = match future::select(pin!(answered), pin!(connection)).await {
        Either::Left((answered, _)) => answered,
        Either::Right((Ok(()), answering)) => answering.await,
        Either::Right((Err(source), _)) => Err(exchanged(source)),
    }?;
    let digest = exporter_response.get("containerimage.digest").ok_or_else(|| ImageError::Unanswered { subject: name.to_owned() })?;
    digest.parse::<Digest>().map_err(|source| ImageError::Misdigested { call: call(), found: digest.clone(), source })
}

pub(crate) fn hash(bytes: &[u8]) -> Digest {
    #[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
    let digest = hex::encode(Hash::hash(bytes)).parse::<Sha256Digest>().expect("a SHA-256 digest");
    Digest::from(digest)
}
