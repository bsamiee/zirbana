use core::slice;
use std::collections::HashMap;

use base64::{Engine, prelude::BASE64_STANDARD};
use bollard_buildkit_proto::moby::buildkit::v1::frontend::{self, SolveRequest, result};
use bollard_buildkit_proto::pb::Definition;
use futures::{FutureExt, future, future::BoxFuture};
use itertools::Itertools;
use oci_spec::image::Platform;
use serde_json::json;
use tonic::Status;
use zirbana_registry::{platforms, sha256};

use super::{gateway::Gateway, llb};
use crate::definition::{BuildDefinition, ContextDefinition, DeclaredDockerfile, DockerfileOrigin, context_name};
use crate::dockerfile::{BUILD_CONTEXT, Files, identity};

// --- [VALUES] --------------------------------------------------------------------------

const SYNTAX: &str = "BUILDKIT_SYNTAX";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct Frontend {
    options: HashMap<String, String>,
    inputs: HashMap<String, Definition>,
}

impl Frontend {
    pub(super) fn with_options(self, options: HashMap<String, String>) -> Self { Self { options: self.options.into_iter().chain(options).collect(), ..self } }

    pub(super) fn request(&self, stage: Option<&str>) -> SolveRequest {
        let options = self.options.clone().into_iter().chain(stage.map(|stage| option("target", stage)));
        SolveRequest { frontend: "dockerfile.v0".to_owned(), frontend_opt: options.collect(), frontend_inputs: self.inputs.clone(), ..SolveRequest::default() }
    }

    fn with_app(self, context: &str, platform: &Platform, app: frontend::Result) -> Result<Self, Status> {
        const CONFIGURATION: &str = "containerimage.config";
        let input = format!("{context}::{}", platforms::display(platform));
        let configuration =
            app.metadata.get(CONFIGURATION).map(|configuration| option(&format!("input-metadata:{input}"), &json!({ CONFIGURATION: BASE64_STANDARD.encode(configuration) }).to_string()));
        let contexts = [context, &input].map(|name| option(&format!("context:{name}"), &format!("input:{input}")));
        let options = self.options.into_iter().chain(contexts).chain(configuration).collect();
        Ok(Self { options, inputs: self.inputs.into_iter().chain([(input, graph(app)?)]).collect() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Gateway {
    pub(super) fn frontend<'solve>(&'solve self, definition: &'solve BuildDefinition, name: &'solve str, targets: &'solve [Platform]) -> BoxFuture<'solve, Result<Frontend, Status>> {
        async move {
            let apps = definition.contexts().filter_map(|(context, source)| match source {
                ContextDefinition::App(app) => Some((context, &**app)),
                ContextDefinition::Folder(_) | ContextDefinition::Image(_) => None,
            });
            let running = self.native.iter().chain(targets).unique_by(|platform| platforms::display(platform).to_string()).collect::<Vec<_>>();
            let solving = apps.cartesian_product(running).map(async |((context, app), platform)| {
                let app = self.frontend(app, &context_name(name, context), slice::from_ref(platform)).await?;
                Ok::<_, Status>((context, platform, self.solve(app.request(None)).await?))
            });
            let apps = future::join_all(solving).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            apps.into_iter().try_fold(self.dockerfile(definition, name, targets), |frontend, (context, platform, app)| frontend.with_app(context, platform, app))
        }
        .boxed()
    }

    fn dockerfile(&self, definition: &BuildDefinition, name: &str, targets: &[Platform]) -> Frontend {
        let BuildDefinition { dockerfile, origin, variables, .. } = definition;
        let (filename, inputs, selection, shared_key): (_, &[&str], _, _) = match origin {
            DockerfileOrigin::Declared(DeclaredDockerfile { filename, context, target, .. }) => {
                let epoch = self.epoch.map(|epoch| argument("SOURCE_DATE_EPOCH", epoch));
                let syntax = syntax(definition).and_then(|syntax| self.syntaxes.get(syntax)).map(|pinned| argument(SYNTAX, pinned));
                let target = target.as_ref().map(|target| option("target", target));
                (filename.as_str(), &["context"], [Some(option("filename", filename)), target, epoch, syntax], identity(&(context, filename)))
            }
            DockerfileOrigin::Generated { .. } =>
                ("Dockerfile", &["context", BUILD_CONTEXT], [Some(option(&format!("context:{BUILD_CONTEXT}"), &format!("input:{BUILD_CONTEXT}"))), None, None, None], sha256(dockerfile.as_bytes())),
        };
        let folder = |name: &str| llb::local(name, &self.session, shared_key.digest());
        let contexts = definition.contexts().filter_map(|(context, source)| {
            let named = |value: String| option(&format!("context:{context}"), &value);
            match source {
                ContextDefinition::App(_) => None,
                ContextDefinition::Folder(_) => Some((named(format!("input:{context}")), Some((context.to_owned(), folder(&context_name(name, context)))))),
                ContextDefinition::Image(image) => Some((named(format!("docker-image://{image}")), None)),
            }
        });
        let (contexts, folders): (Vec<_>, Vec<_>) = contexts.unzip();
        let cache = (!self.cache.is_empty()).then(|| option("cache-imports", &json!(self.cache).to_string()));
        let arguments = variables.arguments.iter().map(|(name, value)| argument(name.as_ref(), value));
        let platforms = option("platform", &targets.iter().map(platforms::display).join(","));
        let options = arguments.chain(selection.into_iter().flatten()).chain(contexts).chain(cache).chain([platforms]);
        let recipe = ("dockerfile".to_owned(), llb::file(format!("/{filename}"), dockerfile.as_bytes().to_vec()));
        let files = inputs.iter().map(|&input| (input.to_owned(), folder(name)));
        Frontend { options: options.collect(), inputs: files.chain([recipe]).chain(folders.into_iter().flatten()).collect() }
    }

    pub(super) async fn files(&self, frontend: &Frontend, files: Files<'_>) -> Result<frontend::Result, Status> {
        match files {
            Files::Stage => self.solve(frontend.request(None)).await,
            Files::Difference { from, to } => {
                let (from, to) = future::join(self.solve(frontend.request(Some(from))), self.solve(frontend.request(Some(to)))).await;
                let definition = llb::difference(graph(from?)?, graph(to?)?).map_err(|source| Status::internal(source.to_string()))?;
                self.solve(SolveRequest { definition: Some(definition), cache_imports: self.cache.iter().cloned().map_into().collect(), ..SolveRequest::default() }).await
            }
        }
    }
}

fn graph(answer: frontend::Result) -> Result<Definition, Status> {
    match answer.result {
        Some(result::Result::Ref(reference)) => Ok(reference.def.unwrap_or_default()),
        _ => Err(Status::failed_precondition("BuildKit answered for more than one platform")),
    }
}

// --- [OPTIONS]

pub(super) fn option(key: &str, value: &str) -> (String, String) { (key.to_owned(), value.to_owned()) }

fn argument(name: &str, value: &str) -> (String, String) { option(&format!("build-arg:{name}"), value) }

pub(super) fn syntax(BuildDefinition { dockerfile, variables, .. }: &BuildDefinition) -> Option<&str> {
    const DIRECTIVE: &str = "syntax";
    const DIRECTIVES: [&str; 3] = [DIRECTIVE, "escape", "check"];
    let text = dockerfile.trim_start_matches('\u{feff}');
    let stated = |comment: &str| {
        let lines = text.lines().skip(usize::from(text.starts_with("#!")));
        let directives = lines.map_while(|line| line.strip_prefix(comment)?.split_once('=')).map(|(key, value)| (key.trim(), value));
        let known = directives.map_while(|(key, value)| Some((DIRECTIVES.into_iter().find(|directive| key.eq_ignore_ascii_case(directive))?, value)));
        known.filter(|(key, _)| *key == DIRECTIVE).map(|(_, value)| value).next()
    };
    variables.arguments.get(SYNTAX).map(String::as_str).or_else(|| ["#", "//"].into_iter().find_map(stated))?.split_whitespace().next()
}
