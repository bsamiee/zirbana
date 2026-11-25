//! An app's image built by one `Control.Solve` of `BuildKit` over gRPC on the building daemon's own socket.
//!
//! The call is h2c with prior knowledge through the stream Docker's transport opens, its generated Dockerfile sent as a frontend input, its
//! snapshot fetched by Git by ref and checksum, and the `moby` exporter, with no session (drafted decision new-3 of
//! `docs/research/phase-07-plan.md` section 09, open row 120).
//!
//! Docker serves `BuildKit`'s controller to each HTTP/2 request whose content type is gRPC's on the socket of its REST API, from release 29.2
//! (`moby@docker-v29.10.1 daemon/command/httphandler.go:38-47`), so a build needs no route, session, or helper program of its own.

use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::pin::pin;
use core::task::{Context, Poll};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::Path;

use bollard::query_parameters::CreateImageOptions;
use bollard_buildkit_proto::moby::buildkit::v1::{Exporter, SolveRequest, SolveResponse};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, WorkerConstraints, op};
use futures::TryStreamExt as _;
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
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tonic::body::Body;
use tonic::client::Grpc;
use tonic_prost::ProstCodec;
use tower_service::Service;

use super::{DriverError, EXPORTED, daemon, dialed, gone, reached};
use crate::git::{SNAPSHOTS, Served, Snapshot};
use crate::ssh::{self, Machine};

/// The daemon a build runs on: this computer's at its socket, or a machine's over its one connection.
#[derive(Debug, Clone, Copy)]
pub enum Reach<'reach> {
    Socket(&'reach Path),
    Machine(&'reach Machine),
}

/// An app's image as one solve builds it.
#[derive(Debug, Clone, Copy)]
pub struct App<'app> {
    /// Its generated Dockerfile, which the engine holds in memory alone (`docs/DESIGN.md` section 09.1).
    pub dockerfile: &'app str,
    /// Each image its stages run on, by digest, as the catalog's `bases` states them.
    pub bases: &'app BTreeSet<&'app str>,
    /// The platform its image runs on, the machine's as its Docker writes one, which each stage builds for but one whose `FROM` names
    /// `$BUILDPLATFORM`, whose output is portable (`docs/DESIGN.md` section 09.2).
    pub platform: &'app str,
    /// The snapshot its `src` stage fetches, from the repository `served` holds.
    pub snapshot: &'app Snapshot,
    pub served: &'app Served,
    /// Each variable its build reads, with its value (`env` of `docs/DESIGN.md` section 09.1).
    pub env: &'app BTreeMap<String, String>,
    /// Its rebuild hash, which `plan` compares with the label of the image an app runs (`docs/DESIGN.md` section 09.2).
    pub rebuild: &'app str,
    /// The name the building daemon's store gives the image, which keeps it from a prune of dangling images.
    pub name: &'app str,
}

/// One HTTP/2 connection to Docker as the service `tonic`'s client sends its calls through, since `hyper` 1 implements no `tower` service.
struct Connection(http2::SendRequest<Body>);

impl Service<Request<Body>> for Connection {
    type Response = Response<Incoming>;
    type Error = hyper::Error;
    type Future = impl Future<Output = Result<Response<Incoming>, hyper::Error>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), hyper::Error>> { self.0.poll_ready(cx) }

    fn call(&mut self, req: Request<Body>) -> Self::Future { self.0.send_request(req) }
}

/// Builds `app` on the daemon `reach` names, labelled with its revision, its tree, and its rebuild hash (gap 04.9 row 06), and answers the
/// image's id in that daemon's store.
///
/// The builder fetches the snapshot from `git daemon` on this computer's loopback: a machine's through a remote forward of the repository's
/// own port on its connection (decision 578), a Mac's guest at `host.lima.internal`, which Lima's network maps to the Mac's loopback, and a
/// Linux computer's on its own loopback. Each of its bases that the daemon holds no image of for the app's platform, or for the daemon's own
/// where a `$BUILDPLATFORM` stage runs it there, is pulled by digest for that platform first, since a solve with no session asks the session
/// for a registry's token and refuses an unheld base with `no active sessions`, on ECR Public as on Docker Hub (`image_builds_over_grpc`,
/// 2026-11-25). A base's inspection answers the platform of the image Docker holds, the daemon's own where it holds several.
///
/// The frontend takes the app's platform as `platform`, which an image built on a Mac for a machine of amd64 needs, since the daemon's own
/// platform built an arm64 image that machine could not start (`registry_reaches_a_machine`, 2026-11-25).
///
/// The solve sends the Dockerfile frontend `SOURCE`, the snapshot's URL by ref and checksum (gap 04.7 row 06), `SOURCE_DATE_EPOCH`, the
/// snapshot's epoch, to which the `moby` exporter rewrites each layer's times, and the labels, under a reference of its own. The Dockerfile is
/// its input `dockerfile` (`buildkit@v0.35.1 frontend/dockerui/context.go:150-165`): a definition of one file operation and the operation that
/// returns its output, each named by the SHA-256 of its bytes, as `llb.State.Marshal` writes them, with metadata for the file operation, since
/// `BuildKit` reads a definition with none as nil (`solver/pb/ops.go:5-7`). Each call takes one HTTP/2 connection of its own, run beside it
/// until the call answers, so no task outlives it.
///
/// `containerimage.digest` names the image's id under either image store: the manifest digest under containerd, and the config digest the
/// graph driver's store gives it (`moby daemon/internal/builder-next/exporter/mobyexporter/export.go:217-218`, `wrapper.go:90`). Docker sends
/// no answer until the build ends, so one bound of 30 minutes holds the whole build, as `built`'s does.
pub async fn solved(reach: Reach<'_>, app: &App<'_>) -> Result<String, DriverError> {
    const BUILD: Duration = Duration::from_mins(30);
    async fn called<S>(stream: S, request: SolveRequest, name: &str) -> Result<SolveResponse, DriverError>
    where S: AsyncRead + AsyncWrite + Unpin + Send + 'static {
        let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream)).await?;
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
    }
    let App { dockerfile, bases, platform, snapshot, served, env, rebuild, name } = *app;
    let (host, docker) = match reach {
        Reach::Socket(socket) => (
            cfg_select! {
                target_os = "macos" => "host.lima.internal",
                _ => "127.0.0.1",
            },
            reached(socket)?,
        ),
        Reach::Machine(machine) => {
            ssh::forwarded(machine, served.port.into(), SocketAddr::from((Ipv4Addr::LOCALHOST, served.port))).await?;
            ("127.0.0.1", dialed(machine)?)
        }
    };
    let platforms = BTreeSet::from([platform.to_owned(), daemon(&docker).await?.platform]);
    for (base, target) in bases.iter().flat_map(|&base| platforms.iter().map(move |target| (base, target))) {
        let held = gone(docker.inspect_image(base).await)?.is_some_and(|held| held.os.zip(held.architecture).is_some_and(|(os, architecture)| format!("{os}/{architecture}") == *target));
        if !held {
            let options = CreateImageOptions { from_image: Some(base.to_owned()), platform: target.clone(), ..CreateImageOptions::default() };
            docker.create_image(Some(options), None, None).try_for_each(async |_| Ok(())).await.map_err(|source| DriverError::Registry { image: base.to_owned(), source })?;
        }
    }
    let fetched = if snapshot.submodules { "" } else { "&submodules=false" };
    let url = format!("git://{host}:{}/{}?ref={SNAPSHOTS}{}&checksum={}{fetched}", served.port, served.path, snapshot.tree, snapshot.commit);
    let arguments = iter::chain([("SOURCE".to_owned(), url), ("SOURCE_DATE_EPOCH".to_owned(), snapshot.epoch.to_string())], env.clone());
    let labels =
        [("zirbana.tree", Some(snapshot.tree.to_string())), ("zirbana.build", Some(rebuild.to_owned())), ("org.opencontainers.image.revision", snapshot.revision.map(|revision| revision.to_string()))];
    let labels = labels.into_iter().filter_map(|(key, value)| value.map(|value| (format!("label:{key}"), value)));
    let attrs = EXPORTED.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).chain([("name".to_owned(), name.to_owned())]).collect();
    let mkfile = FileActionMkFile { path: "/Dockerfile".to_owned(), mode: 0o644, data: dockerfile.as_bytes().to_vec(), owner: None, timestamp: -1 };
    let action = FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(mkfile)) };
    let file = Op { constraints: Some(WorkerConstraints::default()), op: Some(op::Op::File(FileOp { actions: vec![action] })), ..Op::default() }.encode_to_vec();
    let made = format!("sha256:{}", hex::encode(hmac_sha256::Hash::hash(&file)));
    let returned = Op { inputs: vec![Input { digest: made.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    let metadata = OpMetadata { caps: BTreeMap::from([("file.base".to_owned(), true)]), ..OpMetadata::default() };
    let definition = Definition { def: vec![file, returned], metadata: BTreeMap::from([(made, metadata)]), source: None };
    let request = SolveRequest {
        r#ref: format!("{:032x}", UnwrapErr(SysRng).random::<u128>()),
        frontend: "dockerfile.v0".to_owned(),
        frontend_attrs: arguments.map(|(key, value)| (format!("build-arg:{key}"), value)).chain(labels).chain([("platform".to_owned(), platform.to_owned())]).collect(),
        frontend_inputs: HashMap::from([("dockerfile".to_owned(), definition)]),
        exporters: vec![Exporter { r#type: "moby".to_owned(), attrs }],
        ..SolveRequest::default()
    };
    let solving = async {
        match reach {
            Reach::Socket(socket) => called(UnixStream::connect(socket).await.map_err(|source| DriverError::Unreached { socket: socket.to_owned(), source })?, request, name).await,
            Reach::Machine(machine) => called(ssh::dial_stdio(machine).await.map_err(ssh::MachineError::from)?, request, name).await,
        }
    };
    let SolveResponse { exporter_response } = tokio::time::timeout(BUILD, solving).await.map_err(io::Error::from)??;
    exporter_response.get("containerimage.digest").cloned().ok_or_else(|| DriverError::Unanswered { subject: name.to_owned() })
}
