use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::pin::pin;
use core::task::{Context, Poll};
use std::collections::{BTreeMap, HashMap};

use bollard::query_parameters::ListImagesOptions;
use bollard_buildkit_proto::moby::buildkit::v1::{Exporter, SolveRequest, SolveResponse};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, WorkerConstraints, op};
use futures::channel::oneshot;
use futures::channel::oneshot::Canceled;
use futures::future::Either;
use futures::{TryStreamExt as _, future, stream};
use hmac_sha256::Hash;
use hyper::body::Incoming;
use hyper::client::conn::http2;
use hyper::http::uri::{PathAndQuery, Scheme};
use hyper::{Request, Response, Uri};
use hyper_util::rt::{TokioExecutor, TokioIo};
use itertools::Itertools as _;
use oci_spec::image::{ANNOTATION_REVISION, Arch, Digest, Os, Platform, Sha256Digest};
use prost::Message as _;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tonic::body::Body;
use tonic::client::Grpc;
use tonic_prost::ProstCodec;
use tower_service::Service;
use url::{Host, Url};
use zirbana_docker::{Docker, HOST_NAME, Label, Reach, gone, opened};
use zirbana_document::{SOURCE, SOURCE_DATE_EPOCH};

use crate::acquisition::{pull, spell_platform};
use crate::recipe::Dockerfile;
use crate::snapshot::{RepositoryServer, SNAPSHOTS, Snapshot};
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
    let host: Host<&str> = match docker.reach() {
        Reach::Guest { socket: _, lima: _, limactl: _ } => Host::Domain("host.lima.internal"),
        Reach::Socket(_) => Host::Ipv4(Ipv4Addr::LOCALHOST),
        Reach::Machine(machine) => {
            zirbana_ssh::forwarded(machine, served.port.into(), SocketAddr::from((Ipv4Addr::LOCALHOST, served.port))).await?;
            Host::Ipv4(Ipv4Addr::LOCALHOST)
        }
    };
    #[expect(clippy::expect_used, reason = "`git://` with the engine's own host and its served port is an absolute URL")]
    let mut source = Url::parse(&format!("git://{host}:{}", served.port)).expect("a URL of the served repository");
    #[expect(clippy::expect_used, reason = "A `git://` URL holding a host is a base, whose path takes segments")]
    source.path_segments_mut().expect("a base URL").push(&served.path);
    let fetched = [("ref", format!("{SNAPSHOTS}{}", snapshot.tree)), ("checksum", snapshot.commit.to_string())];
    source.query_pairs_mut().extend_pairs(iter::chain(fetched, (!snapshot.submodules).then(|| ("submodules", "false".to_owned()))));
    let arguments = iter::chain([(SOURCE.to_owned(), source.into()), (SOURCE_DATE_EPOCH.to_owned(), snapshot.epoch.as_second().to_string())], env.clone());
    let labels = iter::chain(
        [(Label::Tree.to_string(), snapshot.tree.to_string()), (Label::Build.to_string(), rebuild.to_owned())],
        snapshot.revision.map(|revision| (ANNOTATION_REVISION.to_owned(), revision.to_string())),
    );
    let attributes = arguments.map(|(key, value)| (format!("build-arg:{key}"), value)).chain(labels.map(|(key, value)| (format!("label:{key}"), value)));
    Box::pin(solve(docker, text, bases.iter().copied(), builder, platform, attributes, name)).await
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
    let read = |os: Option<String>, arch: Option<String>| os.zip(arch).map(|(os, arch)| (Os::from(os.as_str()), Arch::from(arch.as_str())));
    let listed = docker.list_images(Some(ListImagesOptions { manifests: true, ..ListImagesOptions::default() })).await?;
    let stored = listed
        .into_iter()
        .filter_map(|image| {
            let available = image.manifests?.into_iter().filter(|manifest| manifest.available).filter_map(|manifest| manifest.image_data);
            Some((image.id, available.filter_map(|data| read(data.platform.os, data.platform.architecture)).collect::<Vec<_>>()))
        })
        .collect::<HashMap<_, _>>();
    let targets = bases.into_iter().cartesian_product([builder, platform].into_iter().dedup());
    stream::iter(targets.map(Ok))
        .try_for_each(async |(base, wanted)| {
            let held = gone(docker.inspect_image(base).await)?.map_or_default(|image| {
                let manifested = image.id.and_then(|id| stored.get(&id).cloned());
                manifested.unwrap_or_else(|| read(image.os, image.architecture).into_iter().collect())
            });
            if held.contains(&(wanted.os().clone(), wanted.architecture().clone())) { Ok(()) } else { pull(docker, base, Some(wanted), None).await }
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
        r#ref: reference.clone(),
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
    let (stream, mut ended) = opened(docker.reach()).await?;
    let mut carried = |source: hyper::Error| match ended.as_mut().map(oneshot::Receiver::try_recv) {
        Some(Ok(Some(failed))) => ImageError::from(failed),
        Some(Ok(None) | Err(Canceled)) | None => exchanged(source),
    };
    let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream)).await.map_err(&mut carried)?;
    let mut client = Grpc::with_origin(Connection(sender), origin);
    let answered = async {
        client.ready().await.map_err(exchanged)?;
        let answer = client.unary(tonic::Request::new(request), PathAndQuery::from_static("/moby.buildkit.v1.Control/Solve"), ProstCodec::default()).await;
        answer.map(tonic::Response::into_inner).map_err(|source| ImageError::Unsolved { name: name.to_owned(), source: Box::new(source) })
    };
    let SolveResponse { exporter_response } = match future::select(pin!(answered), pin!(connection)).await {
        Either::Left((answered, _)) => answered,
        Either::Right((Ok(()), answering)) => answering.await,
        Either::Right((Err(source), _)) => Err(carried(source)),
    }?;
    let digest = exporter_response.get("containerimage.digest").ok_or_else(|| ImageError::Unanswered { subject: name.to_owned() })?;
    digest.parse::<Digest>().map_err(|source| ImageError::Misdigested { call: call(), found: digest.clone(), source })
}

pub(crate) fn hash(bytes: &[u8]) -> Digest {
    #[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
    let digest = hex::encode(Hash::hash(bytes)).parse::<Sha256Digest>().expect("a SHA-256 digest");
    Digest::from(digest)
}
