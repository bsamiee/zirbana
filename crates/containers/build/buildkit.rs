// --- [MODULES] -------------------------------------------------------------------------

pub(super) mod file_sync;
mod session;

use core::cmp::Ordering;
use core::future::{pending, ready};
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::v1::control_client::ControlClient;
use bollard_buildkit_proto::moby::buildkit::v1::{CacheOptions, CacheOptionsEntry, Exporter, ListWorkersRequest, SolveRequest, SolveResponse, StatusRequest, StatusResponse, VertexLog};
use bollard_buildkit_proto::pb::file_action::Action;
use bollard_buildkit_proto::pb::{Definition, FileAction, FileActionMkFile, FileOp, Input, Op, OpMetadata, SourceOp, op};
use futures::{TryFutureExt, TryStreamExt, future};
use hyper_util::rt::TokioIo;
use itertools::Itertools;
use oci_spec::image::{Arch, Digest, Os, Platform};
use prost::Message;
use secrecy::{ExposeSecret, SecretString};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::timeout;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Response, Status};
use tower::service_fn;
use uuid::Uuid;
use zirbana_docker::Docker;
use zirbana_registry::{platforms, sha256, tagged};

use self::file_sync::FileTree;
use self::session::Session;
use crate::capture::{Build, Destination};
use crate::errors::{BuildError, Redaction};
use crate::image::dockerfile::BUILD_CONTEXT;
use crate::image::{ImageDefinition, tag_with_suffix};

// --- [VALUES] --------------------------------------------------------------------------

const STATUS_INACTIVITY: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

pub type Observer = Arc<dyn Fn(&str, &StatusResponse) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct Builder {
    platforms: Vec<Platform>,
    client: ControlClient<Channel>,
}

struct FailedStep {
    digest: String,
    name: String,
    error: SecretString,
}

struct Progress<'build> {
    name: &'build str,
    observer: Option<&'build Observer>,
    redaction: &'build Redaction<'build>,
    pending: BTreeMap<i64, BTreeMap<String, VertexLog>> = BTreeMap::new(),
    failed: Vec<FailedStep> = Vec::new(),
    output: BTreeMap<String, VecDeque<u8>> = BTreeMap::new(),
}

impl Progress<'_> {
    // --- [REPORTS]

    fn record(&mut self, mut report: StatusResponse) {
        let hide = |text: &mut String| *text = self.redaction.text(core::mem::take(text).into()).into_owned();
        if !self.redaction.is_empty() {
            report.vertexes.iter_mut().map(|step| &mut step.name).for_each(hide);
            report.statuses.iter_mut().flat_map(|status| [&mut status.name, &mut status.id]).for_each(hide);
            let warnings = report.warnings.iter_mut().flat_map(|warning| {
                hide(&mut warning.url);
                core::iter::once(&mut warning.short).chain(&mut warning.detail)
            });
            warnings.for_each(|bytes| self.redaction.bytes(bytes));
            report.logs.retain_mut(|log| {
                let pending = self.pending.entry(log.stream).or_default();
                if let Some(mut previous) = pending.remove(&log.vertex) {
                    previous.msg.append(&mut log.msg);
                    log.msg = previous.msg;
                }
                let trailing = self.redaction.chunk(&mut log.msg);
                if !trailing.is_empty() {
                    pending.insert(log.vertex.clone(), VertexLog { msg: trailing, vertex: log.vertex.clone(), stream: log.stream, timestamp: log.timestamp });
                }
                !log.msg.is_empty()
            });
        }
        self.failed.extend(report.vertexes.iter_mut().filter(|step| !step.error.is_empty()).map(|step| {
            let error = core::mem::take(&mut step.error);
            step.error = self.redaction.text(error.as_str().into()).into_owned();
            FailedStep { digest: step.digest.clone(), name: step.name.clone(), error: error.into() }
        }));
        self.emit(report);
    }

    fn emit(&mut self, report: StatusResponse) {
        const SHOWN: usize = 64 * 1024;
        self.observer.iter().for_each(|observer| observer(self.name, &report));
        for VertexLog { vertex, stream, msg, .. } in report.logs {
            tracing::info!(build = self.name, stream, "{}", String::from_utf8_lossy(&msg).trim_end());
            let output = self.output.entry(vertex).or_default();
            let (_, tail) = msg.split_at(msg.len().saturating_sub(SHOWN));
            output.retain_back(SHOWN - tail.len());
            output.extend(tail);
        }
    }

    // --- [COMPLETION]

    fn finish(mut self, answer: Result<Response<SolveResponse>, Status>) -> Result<SolveResponse, BuildError> {
        let logs = core::mem::take(&mut self.pending)
            .into_values()
            .flat_map(BTreeMap::into_values)
            .map(|mut log| {
                self.redaction.bytes(&mut log.msg);
                log
            })
            .collect::<Vec<_>>();
        if !logs.is_empty() {
            self.emit(StatusResponse { logs, ..StatusResponse::default() });
        }
        match answer {
            Ok(answer) => {
                for step in self.failed {
                    let error = self.redaction.text(step.error.expose_secret().into());
                    tracing::warn!(build = self.name, step = %step.name, %error, "BuildKit finished the build without this step");
                }
                Ok(answer.into_inner())
            }
            Err(status) => {
                let failed = self.failed.into_iter().filter(|step| status.message().contains(step.error.expose_secret())).max_by_key(|step| {
                    let error = step.error.expose_secret();
                    (status.message().ends_with(error), error.len())
                });
                let mut printed = failed.as_ref().and_then(|step| self.output.remove(&step.digest)).unwrap_or_default();
                let text = self.redaction.text(String::from_utf8_lossy(printed.make_contiguous()));
                let (name, output) = (self.name.to_owned(), text.trim().into());
                let code = failed.as_ref().and_then(|step| step.error.expose_secret().rsplit_once("exit code: ")?.1.trim().parse().ok());
                Err(match (failed.map(|step| step.name), code) {
                    (Some(step), Some(code)) => BuildError::Command { name, step, code, output },
                    (step, _) => BuildError::Solve { name, step, output, status: Box::new(self.redaction.status(status)) },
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
        self.solve_request(request, Progress { name, observer, redaction: &Redaction::default(), .. }, pending()).await
    }

    async fn solve_request(&self, request: SolveRequest, mut progress: Progress<'_>, session: impl Future<Output = Status>) -> Result<SolveResponse, BuildError> {
        let request = if request.r#ref.is_empty() { SolveRequest { r#ref: request_id(), ..request } } else { request };
        let status = StatusRequest { r#ref: request.r#ref.clone() };
        let (mut watching, mut client) = (self.client.clone(), self.client.clone());
        let redaction = progress.redaction;
        let mut reports = pin!(watching.status(status).map_ok(Response::into_inner).try_flatten_stream());
        let mut solve = pin!(async {
            let mut solving = pin!(client.solve(request));
            tokio::select! {
                biased;
                answer = &mut solving => Ok(answer),
                ended = session => timeout(STATUS_INACTIVITY, solving).await.map_err(|_| BuildError::Connection(Box::new(redaction.status(ended)))),
            }
        });
        let answer = loop {
            tokio::select! {
                answer = &mut solve => {
                    let answer = answer?;
                    while let Ok(Ok(Some(report))) = timeout(STATUS_INACTIVITY, reports.try_next()).await {
                        progress.record(report);
                    }
                    break answer;
                }
                report = reports.try_next() => match report {
                    Ok(Some(report)) => progress.record(report),
                    Ok(None) | Err(_) => break solve.await?,
                },
            }
        };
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
            Destination::Registry(_) => (output("image", &[("push", "true"), ("push-by-digest", "true"), ("store", "false")]), Some(("attest:provenance".to_owned(), "mode=min".to_owned()))),
            Destination::Engines(_) => (output("moby", &[("compression", "zstd")]), None),
        };
        let cache = build.cache.map(|cache| tag_with_suffix(cache, &platform).to_string());
        let cache_exports = cache.iter().map(|located| CacheOptionsEntry { r#type: "registry".to_owned(), attrs: owned_attributes([("ref", &**located), ("mode", "max"), ("ignore-error", "true")]) });
        let arguments = definition.arguments.iter().map(|(argument, value)| (format!("build-arg:{argument}"), value.clone()));
        let labels = definition.labels.iter().map(|(label, value)| (format!("label:{label}"), value.clone()));
        let (context_key, filename, options) = match &definition.frontend {
            Some(frontend) => ("context", frontend.filename.as_str(), [Some(("filename".to_owned(), frontend.filename.clone())), frontend.target.clone().map(|target| ("target".to_owned(), target))]),
            None => (BUILD_CONTEXT, "Dockerfile", [Some((format!("context:{BUILD_CONTEXT}"), format!("input:{BUILD_CONTEXT}"))), None]),
        };
        let frontend = [("build-arg:SOURCE_DATE_EPOCH".to_owned(), "0".to_owned()), ("platform".to_owned(), platform)];
        let dockerfile = FileActionMkFile { path: format!("/{filename}"), mode: 0o644, data: definition.dockerfile.as_bytes().to_vec(), ..FileActionMkFile::default() };
        let dockerfile = op::Op::File(FileOp { actions: vec![FileAction { input: -1, secondary_input: -1, output: 0, action: Some(Action::Mkfile(dockerfile)) }] });
        let context =
            op::Op::Source(SourceOp { identifier: format!("local://{BUILD_CONTEXT}"), attrs: owned_attributes([("local.session", &*session), ("local.sharedkeyhint", &*shared_context_key)]) });
        let request = SolveRequest {
            session: session.clone(),
            frontend: "dockerfile.v0".to_owned(),
            cache: Some(CacheOptions { exports: cache_exports.collect(), ..CacheOptions::default() }),
            frontend_attrs: frontend
                .into_iter()
                .chain(options.into_iter().flatten())
                .chain(provenance)
                .chain(cache.map(|located| ("cache-from".to_owned(), located)))
                .chain(arguments)
                .chain(labels)
                .collect(),
            frontend_inputs: HashMap::from([("dockerfile".to_owned(), input(dockerfile)), (context_key.to_owned(), input(context))]),
            exporters: vec![exporting],
            ..SolveRequest::default()
        };
        let serving = Session { credentials: build.registry.credentials().clone(), secrets: Arc::clone(&secrets) }.serve(&session, files, self.client.clone()).await?;
        let redaction = Redaction::new(secrets.iter().map(|(secret, value)| (secret.as_str(), value.expose_secret())));
        let progress = Progress { name, observer: build.observer.as_ref(), redaction: &redaction, .. };
        let answer = Box::pin(self.solve_request(request, progress, serving)).await?;
        let digest = answer.exporter_response.get("containerimage.digest").and_then(|digest| digest.parse().ok());
        digest.ok_or_else(|| BuildError::Solve { name: name.to_owned(), step: None, output: "".into(), status: Box::new(Status::internal("BuildKit reported no image digest")) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
