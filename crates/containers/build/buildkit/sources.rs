use core::future::ready;
use core::pin::pin;
use core::slice;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use bollard_buildkit_proto::moby::buildkit::v1::frontend::{self, ResolveSourceMetaResponse, result};
use bollard_buildkit_proto::moby::buildkit::v1::sourcepolicy::{MatchType, Policy, PolicyAction, Rule, Selector, Update};
use bollard_buildkit_proto::pb::{self, SourceOp};
use futures::{StreamExt, future, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use serde::{Deserialize, Serialize};
use serde_json::{Deserializer, json};
use tonic::Status;
use zirbana_docker::Docker;
use zirbana_registry::{Client, PinnedImage, RegistryError};

use super::frontend::{option, syntax};
use super::{Build, Builder, Request, distinct, gateway::Gateway, llb};
use crate::definition::{BUILD_CONTEXT, Capture, Definition};
use crate::errors::BuildError;
use crate::secrets::Secrets;
use crate::stages;

// --- [VALUES] --------------------------------------------------------------------------

const IMAGE: &str = "docker-image://";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Pin {
    Commit(String),
    File(Digest),
    Image(Digest),
}

impl Pin {
    fn update(&self, identifier: &str) -> Update {
        let (name, attributes) = match self {
            Self::Commit(commit) => {
                let (repository, reference) = identifier.split_once('#').unwrap_or((identifier, ""));
                (format!("{repository}#{commit}{}", reference.split_once(':').map_or_default(|(_, folder)| format!(":{folder}"))), None)
            }
            Self::File(digest) => (identifier.to_owned(), Some(option("http.checksum", digest.as_ref()))),
            Self::Image(digest) => (format!("{}@{digest}", identifier.split('@').next().unwrap_or(identifier)), None),
        };
        Update { identifier: name, attrs: attributes.into_iter().collect() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Sources(BTreeMap<String, Pin>);

impl Sources {
    const KEY: &str = "x.image-definition.sources";

    pub async fn recorded(registry: &Client, image: &PinnedImage) -> Result<Self, BuildError> { Ok(Self::read(&registry.resolve(&image.reference).await?.annotations)?) }

    pub(crate) fn read(annotations: &BTreeMap<String, String>) -> io::Result<Self> {
        let recorded = annotations.get(Self::KEY).map(|record| serde_path_to_error::deserialize(&mut Deserializer::from_str(record)));
        Ok(recorded.transpose().map_err(|source| io::Error::new(ErrorKind::InvalidData, source))?.unwrap_or_default())
    }

    pub(super) fn record(&self) -> Option<(String, String)> { (!self.is_empty()).then(|| (Self::KEY.to_owned(), json!(self).to_string())) }

    async fn named(registry: &Client, definition: &Definition) -> Result<Self, BuildError> {
        let is_foreign = |syntax: &&str| syntax.parse::<Reference>().is_ok_and(|reference| !reference.repository().starts_with("docker/dockerfile"));
        let declared = definition.apps().into_iter().filter(|app| !app.is_generated());
        let images = declared.map(|app| match syntax(app).filter(is_foreign) {
            Some(syntax) => Err(BuildError::Unresolved { input: syntax.to_owned() }),
            None => Ok(stages::images(app)?.into_iter().chain(syntax(app).map(str::to_owned)).collect::<Vec<_>>()),
        });
        let images = images.collect::<Result<Vec<_>, _>>()?.into_iter().flatten().unique().map(async |image| {
            let reference = image.parse::<Reference>().map_err(|source| RegistryError::Reference { image, source })?;
            match reference.digest() {
                Some(_) => Ok(None),
                None => registry.resolve(&reference).await.map(|resolved| Some((format!("{IMAGE}{reference}"), Pin::Image(resolved.image.digest)))),
            }
        });
        Ok(Self(future::join_all(images).await.into_iter().filter_map(Result::transpose).collect::<Result<_, RegistryError>>()?))
    }

    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Pin)> { self.0.iter().map(|(input, pin)| (input.as_str(), pin)) }

    // --- [POLICY]

    pub(super) fn policy(&self) -> Policy {
        let rule = |action: PolicyAction, matching: MatchType, identifier: &str, updates| {
            let selector = Selector { identifier: identifier.to_owned(), match_type: matching.into(), constraints: Vec::new() };
            Rule { action: action.into(), selector: Some(selector), updates }
        };
        let immutable = [(PolicyAction::Deny, "*"), (PolicyAction::Allow, "local://*"), (PolicyAction::Allow, "docker-image*://*@sha256:*")];
        let recorded = self.0.iter().flat_map(|(identifier, pin)| {
            let update = pin.update(identifier);
            let allowed = rule(PolicyAction::Allow, MatchType::Exact, &update.identifier, None);
            [rule(PolicyAction::Convert, MatchType::Exact, identifier, Some(update)), allowed]
        });
        Policy { version: 1, rules: immutable.map(|(action, pattern)| rule(action, MatchType::Wildcard, pattern, None)).into_iter().chain(recorded).collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Capture {
    pub async fn sources(&self, platforms: &NEVec<Platform>, build: &Build<'_>) -> Result<Sources, BuildError> {
        if self.definition.apps().into_iter().all(Definition::is_generated) {
            return Ok(Sources::default());
        }
        let (platforms, request) = (distinct(platforms), Request::new(self, build, Secrets::default()).await?);
        let asking = stream::iter(build.builders).then(async |builder| builder.ask(&request, async |gateway: Gateway| gateway.sources(&self.definition, &platforms).await).await);
        let mut answers = pin!(asking.filter(|answer| ready(!matches!(answer, Err(BuildError::Connection { .. })))));
        match answers.next().await {
            Some(answer) => answer,
            None => Sources::named(build.registry, &self.definition).await,
        }
    }

    pub(crate) async fn paths(&self, docker: &Docker, platform: &Platform, registry: &Client) -> Result<BTreeSet<String>, BuildError> {
        let build = Build { builders: &[], registry, .. };
        let request = Request::new(self, &build, Secrets::default()).await?;
        Builder::docker(docker).await?.ask(&request, async |gateway: Gateway| gateway.paths(&self.definition, platform).await).await
    }
}

impl Gateway {
    async fn sources(self, definition: &Definition, targets: &[Platform]) -> Result<Sources, Status> {
        let frontends = definition.apps().into_iter().filter_map(syntax).unique().map(async |syntax| {
            let reference = syntax.parse::<Reference>().map_err(|error| Status::invalid_argument(format!("`{syntax}` names no frontend: {error}")))?;
            Ok::<_, Status>((syntax.to_owned(), pinned(self.resolve(image(&reference), None).await?)?))
        });
        let frontends = future::join_all(frontends).await.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
        let syntaxes = frontends.iter().map(|(syntax, (identifier, pin))| (syntax.clone(), pin.update(identifier).identifier.trim_start_matches(IMAGE).to_owned())).collect();
        let gateway = Self { syntaxes, ..self };

        let graphs = graphs(gateway.solve(gateway.frontend(definition, BUILD_CONTEXT, targets).await?).await?);
        let steps = graphs.iter().map(llb::sources).collect::<Result<Vec<_>, _>>().map_err(|source| Status::internal(source.to_string()))?;
        let read = steps.into_iter().flatten().unique_by(|(source, _)| source.identifier.clone()).filter_map(|(source, platform)| match source.identifier.split_once("://")? {
            ("docker-image", name) => tagged(name).map(|(reference, digest)| Either::Left((reference, (digest, platform)))),
            ("local" | "docker-image+blob", _) => None,
            _ => Some(Either::Right((source, platform))),
        });
        let (images, files): (Vec<_>, Vec<_>) = read.partition_map(|source| source);
        let (settled, ambiguous): (Vec<_>, Vec<_>) = images.into_iter().into_group_map().into_iter().partition_map(|(reference, uses)| match uses.iter().map(|(digest, _)| digest).all_equal_value() {
            Ok(digest) => Either::Left((format!("{IMAGE}{reference}"), Pin::Image(digest.clone()))),
            Err(_) => Either::Right((image(&reference), uses.into_iter().find_map(|(_, platform)| platform))),
        });
        let resolving = files.into_iter().chain(ambiguous).map(async |(source, platform)| pinned(gateway.resolve(source, platform).await?));
        let resolved = future::join_all(resolving).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(Sources(frontends.into_values().chain(settled).chain(resolved).collect()))
    }

    async fn paths(self, definition: &Definition, platform: &Platform) -> Result<BTreeSet<String>, Status> {
        let graphs = graphs(self.solve(self.frontend(definition, BUILD_CONTEXT, slice::from_ref(platform)).await?).await?);
        let read = graphs.iter().map(|graph| llb::paths(graph, BUILD_CONTEXT)).collect::<Result<Vec<_>, _>>();
        Ok(read.map_err(|source| Status::internal(source.to_string()))?.into_iter().flatten().collect())
    }
}

fn graphs(answer: frontend::Result) -> Vec<pb::Definition> {
    match answer.result {
        Some(result::Result::Ref(reference)) => reference.def.into_iter().collect(),
        Some(result::Result::Refs(references)) => references.refs.into_values().filter_map(|reference| reference.def).collect(),
        Some(result::Result::RefDeprecated(_) | result::Result::RefsDeprecated(_)) | None => Vec::new(),
    }
}

// --- [IDENTIFIERS]

fn image(reference: &Reference) -> SourceOp { SourceOp { identifier: format!("{IMAGE}{reference}"), ..SourceOp::default() } }

fn tagged(name: &str) -> Option<(Reference, Digest)> {
    let reference = name.parse::<Reference>().ok()?;
    let digest = reference.digest()?.parse().ok()?;
    Some((zirbana_registry::tagged(&reference, reference.tag()?), digest))
}

fn pinned(answer: ResolveSourceMetaResponse) -> Result<(String, Pin), Status> {
    let digest = |text: &str| text.parse::<Digest>().map_err(|error| Status::internal(format!("BuildKit answered with the digest `{text}`: {error}")));
    let identifier = answer.source.map_or_default(|source| source.identifier);
    let pin = match (answer.image, answer.git, answer.http) {
        (Some(image), ..) => Pin::Image(digest(&image.digest)?),
        (None, Some(git), _) => Pin::Commit(Some(git.commit_checksum).filter(|commit| !commit.is_empty()).unwrap_or(git.checksum)),
        (None, None, Some(file)) => Pin::File(digest(&file.checksum)?),
        (None, None, None) => return Err(Status::unimplemented(format!("BuildKit names no pin of `{identifier}`"))),
    };
    Ok((identifier, pin))
}
