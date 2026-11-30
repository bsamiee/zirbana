use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::pin::pin;
use core::task::{Context, Poll};
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};

use bollard::query_parameters::ListImagesOptions;
use bollard_buildkit_proto::moby::buildkit::v1::{Exporter, SolveRequest, SolveResponse, StatusRequest, StatusResponse};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, WorkerConstraints, op};
use futures::channel::oneshot::{self, Canceled};
use futures::future::{self, Either};
use hyper::body::Incoming;
use hyper::client::conn::http2;
use hyper::http::uri::{PathAndQuery, Scheme};
use hyper::{Request, Response, Uri};
use hyper_util::rt::{TokioExecutor, TokioIo};
use itertools::Itertools as _;
use oci_spec::image::{ANNOTATION_REVISION, Arch, Digest, Os, Platform};
use prost::Message as _;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::time;
use tokio::time::error::Elapsed;
use tonic::body::Body;
use tonic::client::Grpc;
use tonic_prost::ProstCodec;
use tower_service::Service;
use url::{Host, Url};
use zirbana_catalog::Dockerfile;
use zirbana_document::{SOURCE, SOURCE_DATE_EPOCH};
use zirbana_planner::docker::Label;

use super::{Docker, HOST_NAME, Reach, gone, hashed, opened, pulled, spelled};
use crate::git::{SNAPSHOTS, Served, Snapshot};
use crate::{Call, DriverError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const SILENCE: Duration = Duration::from_mins(30);

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct App<'app> {
    pub dockerfile: &'app Dockerfile,
    pub builder: &'app Platform,
    pub platform: &'app Platform,
    pub snapshot: &'app Snapshot,
    pub served: &'app Served,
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

pub async fn built(docker: &Docker, app: &App<'_>) -> Result<Digest, DriverError> {
    let App { dockerfile: Dockerfile { text, bases }, builder, platform, snapshot, served, env, rebuild, name } = *app;
    let host: Host<&str> = match &docker.reach {
        Reach::Guest(_) => Host::Domain("host.lima.internal"),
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
    Box::pin(solved(docker, text, bases.iter().copied(), builder, platform, attributes, name)).await
}

pub async fn solved(
    docker: &Docker,
    dockerfile: &str,
    bases: impl IntoIterator<Item = &str>,
    builder: &Platform,
    platform: &Platform,
    attributes: impl IntoIterator<Item = (String, String)>,
    name: &str,
) -> Result<Digest, DriverError> {
    let read = |os: Option<String>, arch: Option<String>| os.zip(arch).map(|(os, arch)| (Os::from(os.as_str()), Arch::from(arch.as_str())));
    let listed = docker.list_images(Some(ListImagesOptions { manifests: true, ..ListImagesOptions::default() })).await?;
    let stored = listed
        .into_iter()
        .filter_map(|image| {
            let available = image.manifests?.into_iter().filter(|manifest| manifest.available).filter_map(|manifest| manifest.image_data);
            Some((image.id, available.filter_map(|data| read(data.platform.os, data.platform.architecture)).collect::<Vec<_>>()))
        })
        .collect::<HashMap<_, _>>();
    for (base, wanted) in bases.into_iter().cartesian_product([builder, platform].into_iter().dedup()) {
        let held = gone(docker.inspect_image(base).await)?.map_or_default(|image| {
            let manifested = image.id.and_then(|id| stored.get(&id).cloned());
            manifested.unwrap_or_else(|| read(image.os, image.architecture).into_iter().collect())
        });
        if !held.contains(&(wanted.os().clone(), wanted.architecture().clone())) {
            pulled(docker, base, Some(wanted), None).await?;
        }
    }
    let mkfile = FileActionMkFile { path: "/Dockerfile".to_owned(), mode: 0o644, data: dockerfile.as_bytes().to_vec(), owner: None, timestamp: -1 };
    let action = FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(mkfile)) };
    let file = Op { constraints: Some(WorkerConstraints::default()), op: Some(op::Op::File(FileOp { actions: vec![action] })), ..Op::default() }.encode_to_vec();
    let made = hashed(&file).to_string();
    let returned = Op { inputs: vec![Input { digest: made.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    let metadata = OpMetadata { caps: BTreeMap::from([("file.base".to_owned(), true)]), ..OpMetadata::default() };
    let definition = Definition { def: vec![file, returned], metadata: BTreeMap::from([(made, metadata)]), source: None };
    let exported = [("rewrite-timestamp", "true"), ("oci-mediatypes", "true"), ("unpack", "false"), ("name", name)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let reference = format!("{:032x}", UnwrapErr(SysRng).random::<u128>());
    let request = SolveRequest {
        r#ref: reference.clone(),
        frontend: "dockerfile.v0".to_owned(),
        frontend_attrs: iter::chain(attributes, [("platform".to_owned(), spelled(platform))]).collect(),
        frontend_inputs: HashMap::from([("dockerfile".to_owned(), definition)]),
        exporters: vec![Exporter { r#type: "moby".to_owned(), attrs: exported.into() }],
        ..SolveRequest::default()
    };
    let call = || Call::Solve { name: name.to_owned() };
    let exchanged = |source| DriverError::Exchange { call: call(), source };
    let stalled = |Elapsed { .. }| DriverError::Stalled { call: call(), within: SILENCE };
    let origin = Uri::builder().scheme(Scheme::HTTP).authority(HOST_NAME).path_and_query("/").build().map_err(|source| DriverError::Request { call: call(), source })?;
    let (stream, mut ended) = opened(&docker.reach).await?;
    let mut carried = |source: hyper::Error| match ended.as_mut().map(oneshot::Receiver::try_recv) {
        Some(Ok(Some(failed))) => DriverError::from(failed),
        Some(Ok(None) | Err(Canceled)) | None => exchanged(source),
    };
    let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream)).await.map_err(&mut carried)?;
    let mut client = Grpc::with_origin(Connection(sender), origin);
    let watching = watched(client.clone(), reference, stalled);
    let answered = async {
        client.ready().await.map_err(exchanged)?;
        let answer = client.unary(tonic::Request::new(request), PathAndQuery::from_static("/moby.buildkit.v1.Control/Solve"), ProstCodec::default()).await;
        answer.map(tonic::Response::into_inner).map_err(|source| DriverError::Unsolved { name: name.to_owned(), source: Box::new(source) })
    };
    let bounded = async {
        match future::select(pin!(answered), pin!(watching)).await {
            Either::Left((answered, _)) => answered,
            Either::Right((Ok(()), answering)) => time::timeout(SILENCE, answering).await.map_err(stalled)?,
            Either::Right((Err(silent), _)) => Err(silent),
        }
    };
    let SolveResponse { exporter_response } = match future::select(pin!(bounded), pin!(connection)).await {
        Either::Left((bounded, _)) => bounded,
        Either::Right((Ok(()), bounding)) => bounding.await,
        Either::Right((Err(source), _)) => Err(carried(source)),
    }?;
    let digest = exporter_response.get("containerimage.digest").ok_or_else(|| DriverError::Unanswered { subject: name.to_owned() })?;
    digest.parse::<Digest>().map_err(|source| DriverError::Misdigested { call: call(), found: digest.clone(), source })
}

async fn watched(mut client: Grpc<Connection>, reference: String, stalled: impl Fn(Elapsed) -> DriverError) -> Result<(), DriverError> {
    let request = tonic::Request::new(StatusRequest { r#ref: reference });
    let opening = client.server_streaming(request, PathAndQuery::from_static("/moby.buildkit.v1.Control/Status"), ProstCodec::default());
    let mut statuses = match time::timeout(SILENCE, opening).await.map_err(&stalled)? {
        Ok(statuses) => statuses.into_inner(),
        Err(tonic::Status { .. }) => return Ok(()),
    };
    loop {
        match time::timeout(SILENCE, statuses.message()).await.map_err(&stalled)? {
            Ok(Some(StatusResponse { vertexes: _, statuses: _, logs: _, warnings: _ })) => (),
            Ok(None) | Err(tonic::Status { .. }) => break Ok(()),
        }
    }
}
