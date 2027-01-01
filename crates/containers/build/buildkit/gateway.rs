use core::{iter, slice};

use base64::{Engine, prelude::BASE64_STANDARD};
use bollard_buildkit_proto::google::rpc;
use bollard_buildkit_proto::moby::buildkit::v1::frontend::llb_bridge_client::LlbBridgeClient;
use bollard_buildkit_proto::moby::buildkit::v1::frontend::{self, ResolveSourceMetaRequest, ResolveSourceMetaResponse, ReturnRequest, SolveRequest, result};
use bollard_buildkit_proto::pb::{self, SourceOp};
use futures::{FutureExt, future, future::BoxFuture};
use itertools::Itertools;
use oci_spec::image::Platform;
use prost::Message;
use serde_json::json;
use tonic::{Extensions, Request, Response, Status, metadata::MetadataMap, transport::Channel};
use zirbana_registry::{platforms, sha256};

use super::llb;
use crate::definition::{Context, Definition, Origin, nested};
use crate::dockerfile::{Files, identity};
use crate::variables::{Variable, arguments};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct Gateway {
    pub(super) client: LlbBridgeClient<Channel>,
    pub(super) metadata: MetadataMap,
    pub(super) session: String,
    pub(super) native: Platform,
    pub(super) cache: Vec<frontend::CacheOptionsEntry> = Vec::new(),
    pub(super) epoch: Option<&'static str> = None,
}

impl Gateway {
    // --- [EXCHANGES]

    pub(super) async fn solve(&self, request: SolveRequest) -> Result<frontend::Result, Status> {
        let request = self.request(SolveRequest { allow_result_return: true, allow_result_array_ref: true, ..request });
        self.client.clone().solve(request).await?.into_inner().result.ok_or_else(|| Status::internal("BuildKit solved a stage without a result"))
    }

    pub(super) async fn resolve(&self, source: SourceOp, platform: Option<pb::Platform>) -> Result<ResolveSourceMetaResponse, Status> {
        let request = self.request(ResolveSourceMetaRequest { source: Some(source), platform, ..ResolveSourceMetaRequest::default() });
        self.client.clone().resolve_source_meta(request).await.map(Response::into_inner)
    }

    pub(super) async fn finish(&self, outcome: Result<frontend::Result, Status>) -> Result<(), Status> {
        let error = outcome.as_ref().err().map(|status| {
            let details = rpc::Status::decode(status.details()).unwrap_or_default().details;
            rpc::Status { code: status.code().into(), message: status.message().to_owned(), details }
        });
        self.client.clone().r#return(self.request(ReturnRequest { result: outcome.ok(), error })).await.map(drop)
    }

    fn request<T>(&self, message: T) -> Request<T> { Request::from_parts(self.metadata.clone(), Extensions::default(), message) }

    // --- [FRONTENDS]

    pub(super) fn frontend<'solve>(&'solve self, definition: &'solve Definition, name: &'solve str, targets: &'solve [Platform]) -> BoxFuture<'solve, Result<SolveRequest, Status>> {
        async move {
            let apps = definition.contexts.iter().filter_map(|(context, source)| match source {
                Context::App(app) => Some((context, &**app)),
                Context::Folder | Context::Image(_) => None,
            });
            let running = iter::once(&self.native).chain(targets).unique_by(|platform| platforms::display(platform).to_string()).collect::<Vec<_>>();
            let solving = apps.cartesian_product(running).map(async |((context, app), platform)| {
                let app = self.frontend(app, &nested(name, context), slice::from_ref(platform)).await?;
                Ok::<_, Status>((context, platform, self.solve(app).await?))
            });
            let apps = future::join_all(solving).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            Ok(apps.into_iter().fold(self.dockerfile(definition, name, targets), |request, (context, platform, app)| with_app(request, context, platform, app)))
        }
        .boxed()
    }

    pub(super) async fn files(&self, request: SolveRequest, files: Files<'_>) -> Result<frontend::Result, Status> {
        match files {
            Files::Stage => self.solve(request).await,
            Files::Difference { from, to } => {
                let stage = |name: &str| SolveRequest { frontend_opt: request.frontend_opt.clone().into_iter().chain([option("target", name)]).collect(), ..request.clone() };
                let (from, to) = future::join(self.solve(stage(from)), self.solve(stage(to))).await;
                let definition = llb::difference(graph(from?), graph(to?)).map_err(|source| Status::internal(source.to_string()))?;
                self.solve(SolveRequest { definition: Some(definition), cache_imports: self.cache.clone(), ..SolveRequest::default() }).await
            }
        }
    }

    fn dockerfile(&self, definition: &Definition, name: &str, targets: &[Platform]) -> SolveRequest {
        let Definition { dockerfile, origin, target, contexts, variables, labels } = definition;
        let (filename, epoch, shared_key) = match origin {
            Origin::Declared { filename, context } => (filename.as_str(), self.epoch, identity(&(context, filename))),
            Origin::Generated { .. } => ("Dockerfile", None, sha256(dockerfile.as_bytes())),
        };
        let folder = |name: &str| llb::local(name, &self.session, shared_key.digest());
        let contexts = contexts.iter().filter_map(|(context, source)| {
            let named = |value: String| option(&format!("context:{context}"), &value);
            match source {
                Context::App(_) => None,
                Context::Folder => Some((named(format!("input:{context}")), Some((context.clone(), folder(&nested(name, context)))))),
                Context::Image(image) => Some((named(format!("docker-image://{image}")), None)),
            }
        });
        let (contexts, folders): (Vec<_>, Vec<_>) = contexts.unzip();
        let imports = self.cache.iter().map(|entry| json!({ "Type": entry.r#type, "Attrs": entry.attrs })).collect::<Vec<_>>();
        let choices = [
            target.as_ref().map(|target| option("target", target)),
            epoch.map(|epoch| argument("SOURCE_DATE_EPOCH", epoch)),
            (!imports.is_empty()).then(|| option("cache-imports", &json!(imports).to_string())),
        ];
        let arguments = arguments(variables).map(|(name, value)| argument(name.as_ref(), value));
        let labels = labels.iter().map(|(label, value)| option(&format!("label:{label}"), value));
        let platforms = option("platform", &targets.iter().map(platforms::display).join(","));
        let options = arguments.chain(labels).chain(contexts).chain(choices.into_iter().flatten()).chain([option("filename", filename), platforms]);
        let inputs = [("context".to_owned(), folder(name)), ("dockerfile".to_owned(), llb::file(format!("/{filename}"), dockerfile.as_bytes().to_vec()))];
        let inputs = inputs.into_iter().chain(folders.into_iter().flatten()).collect();
        SolveRequest { frontend: "dockerfile.v0".to_owned(), frontend_opt: options.collect(), frontend_inputs: inputs, ..SolveRequest::default() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ANSWERS]

fn with_app(request: SolveRequest, context: &str, platform: &Platform, app: frontend::Result) -> SolveRequest {
    const CONFIGURATION: &str = "containerimage.config";
    let input = format!("{context}::{}", platforms::display(platform));
    let configuration = app.metadata.get(CONFIGURATION).map(|configuration| option(&format!("input-metadata:{input}"), &json!({ CONFIGURATION: BASE64_STANDARD.encode(configuration) }).to_string()));
    let contexts = [context, &input].map(|name| option(&format!("context:{name}"), &format!("input:{input}")));
    let options = request.frontend_opt.into_iter().chain(contexts).chain(configuration).collect();
    let inputs = request.frontend_inputs.into_iter().chain([(input, graph(app))]).collect();
    SolveRequest { frontend_opt: options, frontend_inputs: inputs, ..request }
}

pub(super) fn graph(answer: frontend::Result) -> pb::Definition {
    let stages = match answer.result {
        Some(result::Result::Ref(reference)) => vec![reference],
        Some(result::Result::Refs(references)) => references.refs.into_values().collect(),
        Some(result::Result::RefDeprecated(_) | result::Result::RefsDeprecated(_)) | None => Vec::new(),
    };
    llb::joined(stages.into_iter().filter_map(|stage| stage.def))
}

// --- [OPTIONS]

pub(super) fn option(key: &str, value: &str) -> (String, String) { (key.to_owned(), value.to_owned()) }

pub(super) fn syntax(Definition { dockerfile, variables, .. }: &Definition) -> Option<&str> {
    const ARGUMENT: &str = "BUILDKIT_SYNTAX";
    const DIRECTIVE: &str = "syntax";
    const DIRECTIVES: [&str; 3] = [DIRECTIVE, "escape", "check"];
    let text = dockerfile.trim_start_matches('\u{feff}');
    let stated = |comment: &str| {
        let lines = text.lines().skip(usize::from(text.starts_with("#!")));
        let directives = lines.map_while(|line| line.strip_prefix(comment)?.split_once('=')).map(|(key, value)| (key.trim(), value));
        let known = directives.map_while(|(key, value)| Some((DIRECTIVES.into_iter().find(|directive| key.eq_ignore_ascii_case(directive))?, value)));
        known.filter(|(key, _)| *key == DIRECTIVE).map(|(_, value)| value).next()
    };
    variables.get(ARGUMENT).and_then(Variable::argument).or_else(|| ["#", "//"].into_iter().find_map(stated))?.split_whitespace().next()
}

fn argument(name: &str, value: &str) -> (String, String) { option(&format!("build-arg:{name}"), value) }
