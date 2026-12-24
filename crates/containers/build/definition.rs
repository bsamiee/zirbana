use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gix::ObjectId;
use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform, Sha256Digest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::{DisplayFromStr, serde_as};

use crate::ecosystems::{Application, BuildInputs, Ecosystem, EcosystemError, IMAGES, dotnet, in_repository, join_within, node, normalize, python, rust};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CONTEXT: &str = "build-input";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Application(Application),
    Files { folder: PathBuf, from: Option<Application> },
}

impl Content {
    pub(crate) const fn application(&self) -> Option<&Application> {
        match self {
            Self::Application(application) | Self::Files { from: Some(application), .. } => Some(application),
            Self::Files { from: None, .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub content: Content,
    pub platforms: NEVec<Platform>,
    pub generated: BTreeMap<String, String> = BTreeMap::new(),
    pub labels: BTreeMap<String, String> = BTreeMap::new(),
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ImageDefinition {
    #[serde_as(as = "DisplayFromStr")]
    pub tree: ObjectId,
    pub dockerfile: String,
    pub images: BTreeSet<String>,
    pub arguments: BTreeMap<String, String>,
    pub secrets: BTreeSet<String>,
    pub labels: BTreeMap<String, String>,
    pub cross: bool,
    pub platforms: NEVec<Platform>,
}

impl ImageDefinition {
    #[must_use]
    #[expect(clippy::expect_used, reason = "A definition holds text, maps of text and platform values alone")]
    pub fn digest(&self) -> Digest { hash(&serde_jcs::to_vec(self).expect("canonical JSON of a definition")) }

    #[must_use]
    pub fn published_in(&self, repository: &Reference) -> Reference { Reference::with_tag(repository.registry().to_owned(), repository.repository().to_owned(), self.digest().digest().to_owned()) }
}

pub(crate) struct Recipe {
    pub(crate) dockerfile: String,
    pub(crate) images: BTreeSet<String>,
    pub(crate) cross: bool,
    pub(crate) paths: BTreeSet<PathBuf>,
    pub(crate) written: BTreeMap<String, Vec<u8>>,
}

pub(crate) struct Steps {
    pub(crate) native: bool = false,
    pub(crate) lockfile_only: bool = false,
    pub(crate) prelude: Option<String> = None,
    pub(crate) install: Option<String> = None,
    pub(crate) prepare: Option<String> = None,
    pub(crate) stores: &'static [&'static str] = &[],
    pub(crate) outputs: &'static [&'static str] = &[],
    pub(crate) build: Option<String> = None,
    pub(crate) package: Option<String> = None,
    pub(crate) output: String,
    pub(crate) runtime: String,
}

#[derive(Clone, Copy)]
pub(crate) struct Workspace<'path> {
    pub(crate) folder: &'path str,
    pub(crate) member: &'path str,
    pub(crate) root: &'path str,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Recipe {
    pub(crate) fn new(content: &Content, inputs: Option<&BuildInputs>, generated: &BTreeMap<String, String>) -> Result<Self, EcosystemError> {
        const PUBLIC: &str = "/public";
        let outside = |path: &str| EcosystemError::Outside { path: PathBuf::from(path) };
        let mut written = BTreeMap::new();
        for (path, text) in generated {
            let within = join_within("", path)?;
            (!within.is_empty()).then_some(()).ok_or_else(|| outside(path))?;
            written.insert(within, text.as_bytes().to_vec());
        }
        let served = match content {
            Content::Files { folder, .. } => Some(join_within("", &normalize(folder))?),
            Content::Application(_) => None,
        };
        let Some((application, inputs)) = content.application().zip(inputs) else {
            let folder = served.unwrap_or_default();
            written.keys().find(|path| !Path::new(path).starts_with(&folder)).map_or(Ok(()), |path| Err(outside(path)))?;
            let dockerfile = assemble([], IMAGES.static_web_server, copy("src", &folder, PUBLIC));
            return Ok(Self { dockerfile, images: BTreeSet::from([IMAGES.static_web_server.to_owned()]), cross: true, paths: BTreeSet::from([PathBuf::from(folder)]), written });
        };
        let Application { project, ecosystem, command, cache, arguments, secrets, images: _ } = application;
        let normal = PathBuf::from(normalize(ecosystem.path()));
        let member = normal.strip_prefix(&inputs.root).map_err(|_| EcosystemError::Unlisted { folder: normal.clone(), root: PathBuf::from(&inputs.root) })?.display().to_string();
        let (folder, root) = (normalize(ecosystem.folder()), in_repository(&inputs.root));
        let workspace = Workspace { folder: &folder, member: &member, root: &root };
        let custom = command.is_some();
        let steps = match ecosystem {
            Ecosystem::Node { .. } => node::steps(workspace, inputs),
            Ecosystem::Python { .. } => python::steps(workspace, inputs, custom),
            Ecosystem::Dotnet { .. } => dotnet::steps(workspace, custom),
            Ecosystem::Rust { binary, .. } => rust::steps(workspace, inputs, binary.as_deref(), custom),
        }?;
        let held = |path: &str| custom || inputs.sources.iter().any(|source| Path::new(path).starts_with(source));
        let placeholders = inputs.placeholders.iter().filter(|path| !held(path)).cloned().collect::<BTreeSet<_>>();
        let paths = if custom { BTreeSet::from([PathBuf::new()]) } else { inputs.files.iter().chain(&inputs.manifests).chain(&inputs.sources).map(PathBuf::from).collect() };
        let staged = |entry: &String| copy("src", entry, &in_repository(entry));
        let sources = if custom { vec![copy("src", ".", &in_repository(""))] } else { inputs.sources.iter().chain(written.keys().filter(|path| !held(path))).map(staged).collect() };
        let manifests = inputs.manifests.iter().chain(&placeholders).map(staged);
        let (builder, runtime) = (inputs.images.builder.as_ref(), inputs.images.runtime.as_ref());
        let build = match (ecosystem, command) {
            (Ecosystem::Rust { .. }, command) => Some(rust::build_command(command.as_ref(), steps.build)),
            (_, Some(words)) => Some(exec_form(words)),
            (_, None) => steps.build,
        };
        let packages = inputs.images.package_manager.as_ref().map(ToString::to_string);
        let store = hash(serde_json::json!([builder, packages]).to_string().as_bytes());
        let output = hash(serde_json::json!([project, root, member, store, build, arguments]).to_string().as_bytes());
        let kept = steps.outputs.iter().copied().map(str::to_owned).chain(cache.iter().map(|kept| in_repository(&normalize(kept)))).unique();
        let stores = steps.stores.iter().map(|target| cache_mount(target, &store, false)).collect::<Vec<_>>();
        let outputs = kept.map(|target| cache_mount(&target, &output, true)).collect::<Vec<_>>();
        let secrets = secrets.iter().map(|name| format!("--mount=type=secret,id={name},env={name},required=true")).collect::<Vec<_>>();
        let run = |step: String, writes: bool| iter::once("RUN").chain(stores.iter().chain(&secrets).chain(outputs.iter().filter(|_| writes)).chain([&step]).map(String::as_str)).join(" ");
        let (runtime, last) = match &served {
            Some(relative) => (IMAGES.static_web_server, copy("build", &normalize(&Path::new(&steps.output).join(relative)), PUBLIC)),
            None => (runtime, steps.runtime),
        };
        let stage = iter::once(if steps.native { format!("FROM --platform=$BUILDPLATFORM {builder} AS build") } else { format!("FROM {builder} AS build") })
            .chain(["ARG BUILDPLATFORM\nARG TARGETPLATFORM\nARG TARGETARCH".to_owned()])
            .chain(steps.prelude)
            .chain([format!("WORKDIR {root}")])
            .chain(inputs.files.iter().map(staged))
            .chain(manifests.clone().filter(|_| !steps.lockfile_only))
            .chain(steps.install.map(|step| run(step, false)))
            .chain(sources)
            .chain(manifests.filter(|_| steps.lockfile_only))
            .chain(steps.prepare.map(|step| run(step, false)))
            .chain(arguments.keys().map(|name| format!("ARG {name}")))
            .chain(build.map(|step| run(step, true)))
            .chain(steps.package.filter(|_| served.is_none()).map(|step| run(step, false)));
        let dockerfile = assemble(stage, runtime, last);
        written.extend(placeholders.into_iter().map(|path| (path, Vec::new())));
        Ok(Self { dockerfile, images: [builder, runtime].map(str::to_owned).into(), cross: steps.native, paths, written })
    }
}

// --- [INSTRUCTIONS]

fn assemble(stage: impl IntoIterator<Item = String>, runtime: &str, last: String) -> String {
    let lines = iter::once(format!("FROM scratch AS src\nCOPY --from={CONTEXT} . /")).chain(stage).chain([format!("FROM {runtime}"), last]);
    format!("{}\n", lines.format("\n"))
}

pub(crate) fn packaged(from: &str) -> String { format!("WORKDIR /app\n{}", copy("build", from, ".")) }

pub(crate) fn copy(stage: &str, from: &str, to: &str) -> String { format!("COPY --from={stage} [{}, {}]", Value::from(if from.is_empty() { "." } else { from }), Value::from(to)) }

pub(crate) fn exec_form(words: &NEVec<String>) -> String { Value::from(words.iter().map(String::as_str).collect::<Vec<_>>()).to_string() }

pub(crate) fn cache_mount(target: &str, scope: &Digest, locked: bool) -> String {
    let path = if target.chars().any(|character| character.is_whitespace() || matches!(character, ',' | '"' | '\'' | '\\' | '$')) {
        let escaped = target.replace('\\', r"\\").replace('$', r"\$").replace('\'', r"\'").replace('"', r#"\"""#);
        format!(r#""target={escaped}""#)
    } else {
        format!("target={target}")
    };
    let id = hash([scope.digest(), target].join("\0").as_bytes());
    let sharing = if locked { ",sharing=locked" } else { "" };
    format!("--mount=type=cache,{path},id={}-$BUILDPLATFORM-$TARGETPLATFORM{sharing}", id.digest())
}

// --- [DIGESTS]

pub(crate) fn hash(bytes: &[u8]) -> Digest {
    #[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
    let digest = hex::encode(Hash::hash(bytes)).parse::<Sha256Digest>().expect("a SHA-256 digest");
    Digest::from(digest)
}
