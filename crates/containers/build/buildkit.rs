// --- [MODULES] -------------------------------------------------------------------------

pub(super) mod file_sync;
mod session;

use core::cmp::Ordering;
use core::future::ready;
use core::pin::pin;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{CacheOptions, CacheOptionsEntry, Exporter, ListWorkersRequest, SolveRequest, SolveResponse, StatusRequest, StatusResponse, Vertex, VertexLog};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, SourceOp, op};
use futures::future::{self, Either};
use futures::{TryFutureExt, TryStreamExt};
use hyper_util::rt::TokioIo;
use itertools::Itertools;
use oci_spec::image::{Arch, Digest, Os, Platform};
use prost::Message;
use tokio::io::{AsyncRead, AsyncWrite};
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Response, Status};
use tower::service_fn;
use uuid::Uuid;
use zirbana_docker::Docker;
use zirbana_registry::{platforms, sha256, tagged};

use self::file_sync::FileTree;
use self::session::Session;
use crate::capture::{Build, Destination};
use crate::errors::BuildError;
use crate::image::dockerfile::BUILD_CONTEXT;
use crate::image::{ImageDefinition, tag_with_suffix};

// --- [TYPES] ---------------------------------------------------------------------------

pub type Observer = Arc<dyn Fn(&str, &StatusResponse) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct Builder {
    platforms: Vec<Platform>,
    client: ControlClient<Channel>,
}

struct Progress<'build> {
    name: &'build str,
    observer: Option<&'build Observer>,
    failed: Vec<Vertex> = Vec::new(),
    output: BTreeMap<String, Vec<u8>> = BTreeMap::new(),
}

impl Progress<'_> {
    fn record(&mut self, report: StatusResponse) {
        self.observer.iter().for_each(|observer| observer(self.name, &report));
        self.failed.extend(report.vertexes.into_iter().filter(|step| !step.error.is_empty()));
        for VertexLog { vertex, stream, msg, .. } in report.logs {
            tracing::info!(build = self.name, stream, "{}", String::from_utf8_lossy(&msg).trim_end());
            self.output.entry(vertex).or_default().extend(msg);
        }
    }

    fn finish(mut self, answer: Result<Response<SolveResponse>, Status>) -> Result<SolveResponse, BuildError> {
        const SHOWN: usize = 64 * 1024;
        match answer {
            Ok(answer) => {
                self.failed.iter().for_each(|step| tracing::warn!(build = self.name, step = %step.name, error = %step.error, "BuildKit finished the build without this step"));
                Ok(answer.into_inner())
            }
            Err(status) => {
                let failed = self.failed.into_iter().rev().find(|step| status.message().contains(&step.error));
                let printed = failed.as_ref().and_then(|step| self.output.remove(&step.digest)).unwrap_or_default();
                let (name, output) = (self.name.to_owned(), String::from_utf8_lossy(printed.get(printed.len().saturating_sub(SHOWN)..).unwrap_or_default()).trim().into());
                Err(match failed {
                    Some(step) if let Some(code) = step.error.rsplit_once("exit code: ").and_then(|(_, code)| code.trim().parse().ok()) => BuildError::Command { name, step: step.name, code, output },
                    failed => BuildError::Solve { name, step: failed.map(|step| step.name), output, status: Box::new(status) },
                })
            }
        }
    }
}

impl Builder {
    pub async fn docker(docker: &Docker) -> Result<Self, BuildError> {
        let (daemon, socket) = future::join(docker.daemon(), docker.open_stream()).await;
        daemon?;
        Self::connect(socket?).await
    }

    pub async fn connect(socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static) -> Result<Self, BuildError> {
        const ERROR_LIMIT: u32 = 16 * 1024 * 1024;
        let mut socket = Some(TokioIo::new(socket));
        let connector = service_fn(move |_: Uri| ready(socket.take().ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))));
        let mut client = ControlClient::new(Endpoint::from_static("http://localhost").http2_max_header_list_size(ERROR_LIMIT).connect_with_connector_lazy(connector));
        let workers = client.list_workers(ListWorkersRequest::default()).await.map_err(|refused| BuildError::Connection(Box::new(refused)))?.into_inner().record;
        let offered = workers.into_iter().flat_map(|worker| worker.platforms);
        let platforms = offered.map(|offered| platforms::new(Os::from(&*offered.os), Arch::from(&*offered.architecture), Some(offered.variant))).collect();
        Ok(Self { platforms, client })
    }

    #[must_use]
    pub fn platforms(&self) -> &[Platform] { &self.platforms }

    pub(crate) fn select<'held, T>(builders: impl Iterator<Item = (T, &'held Self)>, definition: &ImageDefinition) -> Result<(T, &'held Self), BuildError> {
        let platform = definition.platforms.first();
        let rank = |builder: &Self| builder.platforms.iter().position(|offered| platforms::compare(offered, platform).is_some_and(Ordering::is_ge));
        let ranked = builders.filter_map(|(owner, builder)| Some((rank(builder).or(definition.cross.then_some(usize::MAX))?, (owner, builder))));
        ranked.min_by_key(|(position, _)| *position).map(|(_, selected)| selected).ok_or_else(|| BuildError::Unoffered { platform: platforms::display(platform).to_string() })
    }

    pub async fn solve(&self, name: &str, request: SolveRequest, observer: Option<&Observer>) -> Result<SolveResponse, BuildError> {
        let request = if request.r#ref.is_empty() { SolveRequest { r#ref: request_id(), ..request } } else { request };
        let status = StatusRequest { r#ref: request.r#ref.clone() };
        let (mut watching, mut client, mut progress) = (self.client.clone(), self.client.clone(), Progress { name, observer, .. });
        let recording = watching.status(status).map_ok(Response::into_inner).try_flatten_stream().try_for_each(|report| {
            progress.record(report);
            ready(Ok(()))
        });
        let answer = drive(recording, client.solve(request)).await;
        progress.finish(answer)
    }

    pub(crate) async fn image(&self, name: &str, exported: &str, definition: &ImageDefinition, files: FileTree, build: &Build<'_>) -> Result<Digest, BuildError> {
        let build_secrets = definition.secrets.iter().map(|secret| {
            let value = build.secrets.get::<str>(secret.as_ref()).ok_or_else(|| BuildError::Secret { name: secret.clone() })?;
            Ok((secret.to_string(), value.clone()))
        });
        let secrets = Arc::new(build_secrets.collect::<Result<_, BuildError>>()?);
        let (session, platform) = (request_id(), definition.platforms.iter().map(platforms::display).join(","));
        let shared_context_key = tagged(build.repository, sha256(definition.dockerfile.as_bytes()).digest()).whole();
        let output = |kind: &str, attributes: &[(&'static str, &str)]| Exporter {
            r#type: kind.to_owned(),
            attrs: owned_attributes(attributes.iter().copied().chain([("name", exported), ("rewrite-timestamp", "true")])),
        };
        let (exporting, provenance) = match build.destination {
            Destination::Registry(_) => (output("image", &[("push", "true"), ("push-by-digest", "true"), ("store", "false")]), Some(("attest:provenance".to_owned(), String::new()))),
            Destination::Engines(_) => (output("moby", &[("compression", "zstd")]), None),
        };
        let cache = build.cache.map(|cache| tag_with_suffix(cache, &platform).to_string());
        let cache_exports = cache.iter().map(|located| CacheOptionsEntry { r#type: "registry".to_owned(), attrs: owned_attributes([("ref", &**located), ("mode", "max"), ("ignore-error", "true")]) });
        let arguments = definition.arguments.iter().map(|(argument, value)| (format!("build-arg:{argument}"), value.clone()));
        let labels = definition.labels.iter().map(|(label, value)| (format!("label:{label}"), value.clone()));
        let frontend = [(format!("context:{BUILD_CONTEXT}"), format!("input:{BUILD_CONTEXT}")), ("build-arg:SOURCE_DATE_EPOCH".to_owned(), "0".to_owned()), ("platform".to_owned(), platform)];
        let dockerfile = FileActionMkFile { path: "/Dockerfile".to_owned(), mode: 0o644, data: definition.dockerfile.as_bytes().to_vec(), ..FileActionMkFile::default() };
        let dockerfile = op::Op::File(FileOp { actions: vec![FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(dockerfile)) }] });
        let context =
            op::Op::Source(SourceOp { identifier: format!("local://{BUILD_CONTEXT}"), attrs: owned_attributes([("local.session", &*session), ("local.sharedkeyhint", &*shared_context_key)]) });
        let request = SolveRequest {
            session: session.clone(),
            frontend: "dockerfile.v0".to_owned(),
            cache: Some(CacheOptions { exports: cache_exports.collect(), ..CacheOptions::default() }),
            frontend_attrs: frontend.into_iter().chain(provenance).chain(cache.map(|located| ("cache-from".to_owned(), located))).chain(arguments).chain(labels).collect(),
            frontend_inputs: HashMap::from([("dockerfile".to_owned(), input(dockerfile)), (BUILD_CONTEXT.to_owned(), input(context))]),
            exporters: vec![exporting],
            ..SolveRequest::default()
        };
        let serving = Session { credentials: build.registry.credentials().clone(), secrets }.serve(&session, files, self.client.clone()).await?;
        let answer = Box::pin(drive(serving, self.solve(name, request, build.observer.as_ref()))).await?;
        let digest = answer.exporter_response.get("containerimage.digest").and_then(|digest| digest.parse().ok());
        digest.ok_or_else(|| BuildError::Solve { name: name.to_owned(), step: None, output: "".into(), status: Box::new(Status::internal("BuildKit reported no image digest")) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn drive<T>(service: impl Future, work: impl Future<Output = T>) -> T {
    match future::select(pin!(service), pin!(work)).await {
        Either::Left((_, working)) => working.await,
        Either::Right((answer, _)) => answer,
    }
}

fn request_id() -> String { Uuid::new_v4().simple().to_string() }

fn owned_attributes<'value, C: FromIterator<(String, String)>>(attributes: impl IntoIterator<Item = (&'static str, &'value str)>) -> C {
    attributes.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect()
}

fn input(operation: op::Op) -> Definition {
    let encoded = Op { op: Some(operation), ..Op::default() }.encode_to_vec();
    let digest = sha256(&encoded).to_string();
    let result = Op { inputs: vec![Input { digest: digest.clone(), index: 0 }], ..Op::default() }.encode_to_vec();
    Definition { def: vec![encoded, result], metadata: BTreeMap::from([(digest, OpMetadata::default())]), source: None }
}
