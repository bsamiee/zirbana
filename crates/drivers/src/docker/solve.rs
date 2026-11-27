use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::pin::pin;
use core::task::{Context, Poll};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use bollard_buildkit_proto::moby::buildkit::v1::{Exporter, SolveRequest, SolveResponse};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, WorkerConstraints, op};
use futures::future::{self, Either};
use hyper::body::Incoming;
use hyper::client::conn::http2;
use hyper::http::uri::PathAndQuery;
use hyper::{Request, Response, Uri};
use hyper_util::rt::{TokioExecutor, TokioIo};
use prost::Message as _;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tokio::time;
use tonic::body::Body;
use tonic::client::Grpc;
use tonic_prost::ProstCodec;
use tower_service::Service;

use super::{Docker, DriverError, Reach, daemon, gone, opened, pulled};
use crate::git::{SNAPSHOTS, Served, Snapshot};
use crate::ssh;

#[derive(Debug, Clone, Copy)]
pub struct App<'app> {
    pub dockerfile: &'app str,
    pub bases: &'app BTreeSet<&'app str>,
    pub platform: &'app str,
    pub snapshot: &'app Snapshot,
    pub served: &'app Served,
    pub env: &'app BTreeMap<String, String>,
    pub rebuild: &'app str,
    pub name: &'app str,
}

struct Connection(http2::SendRequest<Body>);

impl Service<Request<Body>> for Connection {
    type Response = Response<Incoming>;
    type Error = hyper::Error;
    type Future = impl Future<Output = Result<Response<Incoming>, hyper::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), hyper::Error>> { self.0.poll_ready(cx) }

    fn call(&mut self, req: Request<Body>) -> Self::Future { self.0.send_request(req) }
}

pub async fn built(docker: &Docker, app: &App<'_>) -> Result<String, DriverError> {
    let App { dockerfile, bases, platform, snapshot, served, env, rebuild, name } = *app;
    let host = match &docker.reach {
        Reach::Socket(_) => cfg_select! {
            target_os = "macos" => "host.lima.internal",
            _ => "127.0.0.1",
        },
        Reach::Machine(machine) => {
            ssh::forwarded(machine, served.port.into(), SocketAddr::from((Ipv4Addr::LOCALHOST, served.port))).await?;
            "127.0.0.1"
        }
    };
    let fetched = if snapshot.submodules { "" } else { "&submodules=false" };
    let url = format!("git://{host}:{}/{}?ref={SNAPSHOTS}{}&checksum={}{fetched}", served.port, served.path, snapshot.tree, snapshot.commit);
    let arguments = iter::chain([("SOURCE".to_owned(), url), ("SOURCE_DATE_EPOCH".to_owned(), snapshot.epoch.to_string())], env.clone());
    let labels =
        [("zirbana.tree", Some(snapshot.tree.to_string())), ("zirbana.build", Some(rebuild.to_owned())), ("org.opencontainers.image.revision", snapshot.revision.map(|revision| revision.to_string()))];
    let labels = labels.into_iter().filter_map(|(key, value)| value.map(|value| (format!("label:{key}"), value)));
    let attributes = arguments.map(|(key, value)| (format!("build-arg:{key}"), value)).chain(labels).chain([("platform".to_owned(), platform.to_owned())]);
    solved(docker, dockerfile, bases.iter().copied(), attributes, name).await
}

pub async fn solved(docker: &Docker, dockerfile: &str, bases: impl IntoIterator<Item = &str>, attributes: impl IntoIterator<Item = (String, String)>, name: &str) -> Result<String, DriverError> {
    const BUILD: Duration = Duration::from_mins(30);
    let attributes = attributes.into_iter().collect::<HashMap<_, _>>();
    let platforms = iter::chain(attributes.get("platform").cloned(), [daemon(docker).await?.platform]).collect::<BTreeSet<_>>();
    for (base, platform) in bases.into_iter().flat_map(|base| platforms.iter().map(move |platform| (base, platform))) {
        let held = gone(docker.inspect_image(base).await)?.is_some_and(|held| held.os.zip(held.architecture).is_some_and(|(os, architecture)| format!("{os}/{architecture}") == *platform));
        if !held {
            pulled(docker, base, Some(platform)).await?;
        }
    }
    let mkfile = FileActionMkFile { path: "/Dockerfile".to_owned(), mode: 0o644, data: dockerfile.as_bytes().to_vec(), owner: None, timestamp: -1 };
    let action = FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(mkfile)) };
    let file = Op { constraints: Some(WorkerConstraints::default()), op: Some(op::Op::File(FileOp { actions: vec![action] })), ..Op::default() }.encode_to_vec();
    let made = format!("sha256:{}", hex::encode(hmac_sha256::Hash::hash(&file)));
    let returned = Op { inputs: vec![Input { digest: made.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    let metadata = OpMetadata { caps: BTreeMap::from([("file.base".to_owned(), true)]), ..OpMetadata::default() };
    let definition = Definition { def: vec![file, returned], metadata: BTreeMap::from([(made, metadata)]), source: None };
    let attrs = [("rewrite-timestamp", "true"), ("oci-mediatypes", "true"), ("unpack", "false"), ("name", name)].map(|(key, value)| (key.to_owned(), value.to_owned()));
    let request = SolveRequest {
        r#ref: format!("{:032x}", UnwrapErr(SysRng).random::<u128>()),
        frontend: "dockerfile.v0".to_owned(),
        frontend_attrs: attributes,
        frontend_inputs: HashMap::from([("dockerfile".to_owned(), definition)]),
        exporters: vec![Exporter { r#type: "moby".to_owned(), attrs: attrs.into() }],
        ..SolveRequest::default()
    };
    let called = async {
        let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(opened(&docker.reach).await?)).await?;
        let mut client = Grpc::with_origin(Connection(sender), Uri::from_static("http://api.moby.localhost"));
        let answered = async {
            client.ready().await?;
            let answer = client.unary(tonic::Request::new(request), PathAndQuery::from_static("/moby.buildkit.v1.Control/Solve"), ProstCodec::default()).await;
            answer.map(tonic::Response::into_inner).map_err(|source| DriverError::Built { name: name.to_owned(), source: Box::new(source) })
        };
        match future::select(pin!(answered), pin!(connection)).await {
            Either::Left((answered, _)) => answered,
            Either::Right((ended, _)) => Err(ended.err().map_or_else(|| DriverError::Unanswered { subject: name.to_owned() }, DriverError::from)),
        }
    };
    let SolveResponse { exporter_response } = time::timeout(BUILD, called).await.map_err(io::Error::from)??;
    exporter_response.get("containerimage.digest").cloned().ok_or_else(|| DriverError::Unanswered { subject: name.to_owned() })
}
