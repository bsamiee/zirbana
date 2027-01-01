use core::slice;

use base64::{Engine, prelude::BASE64_STANDARD};
use bollard_buildkit_proto::moby::buildkit::v1::frontend::{self, SolveRequest, result};
use bollard_buildkit_proto::pb;
use futures::{FutureExt, future, future::BoxFuture};
use itertools::Itertools;
use oci_spec::image::Platform;
use serde_json::json;
use tonic::Status;
use zirbana_registry::{platforms, sha256};

use super::{gateway::Gateway, llb};
use crate::definition::{Context, Definition, Origin, nested};
use crate::dockerfile::{Files, identity};
use crate::variables::{Variable, arguments};

// --- [VALUES] --------------------------------------------------------------------------

const SYNTAX: &str = "BUILDKIT_SYNTAX";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

impl Gateway {
    pub(super) fn frontend<'solve>(&'solve self, definition: &'solve Definition, name: &'solve str, targets: &'solve [Platform]) -> BoxFuture<'solve, Result<SolveRequest, Status>> {
        async move {
            let apps = definition.contexts.iter().filter_map(|(context, source)| match source {
                Context::App(app) => Some((context, &**app)),
                Context::Folder | Context::Image(_) => None,
            });
            let running = self.native.iter().chain(targets).unique_by(|platform| platforms::display(platform).to_string()).collect::<Vec<_>>();
            let solving = apps.cartesian_product(running).map(async |((context, app), platform)| {
                let app = self.frontend(app, &nested(name, context), slice::from_ref(platform)).await?;
                Ok::<_, Status>((context, platform, self.solve(app).await?))
            });
            let apps = future::join_all(solving).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            apps.into_iter().try_fold(self.dockerfile(definition, name, targets), |request, (context, platform, app)| with_app(request, context, platform, app))
        }
        .boxed()
    }

    pub(super) async fn files(&self, request: SolveRequest, files: Files<'_>) -> Result<frontend::Result, Status> {
        match files {
            Files::Stage => self.solve(request).await,
            Files::Difference { from, to } => {
                let stage = |name: &str| SolveRequest { frontend_opt: request.frontend_opt.clone().into_iter().chain([option("target", name)]).collect(), ..request.clone() };
                let (from, to) = future::join(self.solve(stage(from)), self.solve(stage(to))).await;
                let definition = llb::difference(graph(from?)?, graph(to?)?).map_err(|source| Status::internal(source.to_string()))?;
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
            syntax(definition).and_then(|syntax| self.syntaxes.get(syntax)).map(|pinned| argument(SYNTAX, pinned)),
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

fn with_app(request: SolveRequest, context: &str, platform: &Platform, app: frontend::Result) -> Result<SolveRequest, Status> {
    const CONFIGURATION: &str = "containerimage.config";
    let input = format!("{context}::{}", platforms::display(platform));
    let configuration = app.metadata.get(CONFIGURATION).map(|configuration| option(&format!("input-metadata:{input}"), &json!({ CONFIGURATION: BASE64_STANDARD.encode(configuration) }).to_string()));
    let contexts = [context, &input].map(|name| option(&format!("context:{name}"), &format!("input:{input}")));
    let options = request.frontend_opt.into_iter().chain(contexts).chain(configuration).collect();
    let inputs = request.frontend_inputs.into_iter().chain([(input, graph(app)?)]).collect();
    Ok(SolveRequest { frontend_opt: options, frontend_inputs: inputs, ..request })
}

fn graph(answer: frontend::Result) -> Result<pb::Definition, Status> {
    match answer.result {
        Some(result::Result::Ref(reference)) => Ok(reference.def.unwrap_or_default()),
        _ => Err(Status::failed_precondition("BuildKit answered for more than one platform")),
    }
}

// --- [OPTIONS]

pub(super) fn option(key: &str, value: &str) -> (String, String) { (key.to_owned(), value.to_owned()) }

pub(super) fn syntax(Definition { dockerfile, variables, .. }: &Definition) -> Option<&str> {
    const DIRECTIVE: &str = "syntax";
    const DIRECTIVES: [&str; 3] = [DIRECTIVE, "escape", "check"];
    let text = dockerfile.trim_start_matches('\u{feff}');
    let stated = |comment: &str| {
        let lines = text.lines().skip(usize::from(text.starts_with("#!")));
        let directives = lines.map_while(|line| line.strip_prefix(comment)?.split_once('=')).map(|(key, value)| (key.trim(), value));
        let known = directives.map_while(|(key, value)| Some((DIRECTIVES.into_iter().find(|directive| key.eq_ignore_ascii_case(directive))?, value)));
        known.filter(|(key, _)| *key == DIRECTIVE).map(|(_, value)| value).next()
    };
    variables.get(SYNTAX).and_then(Variable::argument).or_else(|| ["#", "//"].into_iter().find_map(stated))?.split_whitespace().next()
}

fn argument(name: &str, value: &str) -> (String, String) { option(&format!("build-arg:{name}"), value) }
