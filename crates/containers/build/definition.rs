use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gix::ObjectId;
use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{DisplayFromStr, serde_as};
use zirbana_registry::{PinnedImage, platforms, sha256};

use crate::ecosystems::{Application, BaseImages, BuildInputs, EcosystemError, in_repository, join_within, normalize, pinned};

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

    pub(crate) fn on(self, mut platforms: NEVec<Platform>) -> Self {
        platforms.sort_by_key(|platform| platforms::display(platform).to_string());
        Self { platforms, ..self }
    }

    #[must_use]
    pub fn published_in(&self, repository: &Reference) -> Reference { tagged(repository, self.digest().digest().to_owned()) }
}

pub(crate) struct Recipe {
    pub(crate) dockerfile: String,
    pub(crate) cross: bool,
    pub(crate) paths: BTreeSet<PathBuf>,
    pub(crate) written: BTreeMap<String, Vec<u8>>,
}

#[derive(Debug, PartialEq, Eq)]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Recipe {
    pub(crate) fn new(content: &Content, inputs: Option<BuildInputs>, generated: &BTreeMap<String, String>) -> Result<Self, EcosystemError> {
        const PUBLIC: &str = "/public";
        let mut written = generated.iter().map(|(path, text)| Ok((join_within("", path)?, text.as_bytes().to_vec()))).collect::<Result<BTreeMap<_, _>, EcosystemError>>()?;
        let served = match content {
            Content::Files { folder, .. } => Some(join_within("", &normalize(folder))?),
            Content::Application(_) => None,
        };
        let Some((application, inputs)) = content.application().zip(inputs) else {
            let folder = served.unwrap_or_default();
            let outside = written.keys().find(|path| !Path::new(path).starts_with(&folder));
            outside.map_or(Ok(()), |path| Err(EcosystemError::Outside { path: PathBuf::from(path) }))?;
            let dockerfile = assemble([], pinned("static_web_server"), copy("src", &folder, PUBLIC));
            return Ok(Self { dockerfile, cross: true, paths: BTreeSet::from([PathBuf::from(folder)]), written });
        };
        let BuildInputs { root, files, manifests, sources, placeholders, installed: _, images: BaseImages { builder, runtime }, package_manager, steps } = inputs;
        let custom = application.command.is_some();
        let paths = if custom { BTreeSet::from([PathBuf::new()]) } else { files.iter().chain(&manifests).chain(&sources).map(PathBuf::from).collect() };
        let packages = package_manager.as_ref().map(ToString::to_string);
        let store = hash(json!([builder.reference, packages]).to_string().as_bytes());
        let output = hash(json!([application.project, normalize(application.ecosystem.folder()), store.digest(), steps.build, application.arguments]).to_string().as_bytes());
        let kept = steps.outputs.iter().copied().map(str::to_owned).chain(application.cache.iter().map(|kept| in_repository(&normalize(kept)))).unique();
        let stores = steps.stores.iter().map(|target| cache_mount(target, &store, false)).collect::<Vec<_>>();
        let outputs = kept.map(|target| cache_mount(&target, &output, true)).collect::<Vec<_>>();
        let secrets = application.secrets.iter().map(|name| format!("--mount=type=secret,id={name},env={name},required=true")).collect::<Vec<_>>();
        let run = |step: String, writes: bool| iter::once("RUN").chain(stores.iter().chain(&secrets).chain(outputs.iter().filter(|_| writes)).chain([&step]).map(String::as_str)).join(" ");
        let held = |path: &String| custom || sources.iter().any(|source| Path::new(path).starts_with(source));
        let placeholders = if custom { BTreeSet::new() } else { placeholders };
        let early = gather(iter::chain(&manifests, &placeholders));
        let sources = if custom { gather([&String::new()]) } else { gather(iter::chain(&sources, written.keys().filter(|path| !held(path)))) };
        let (runtime, last) = match &served {
            Some(relative) => (pinned("static_web_server"), copy("build", &normalize(&Path::new(&steps.output).join(relative)), PUBLIC)),
            None => (&runtime, steps.runtime),
        };
        let stage = iter::once(format!("FROM {}{} AS build", if steps.native { "--platform=$BUILDPLATFORM " } else { "" }, builder.reference))
            .chain(["ARG BUILDPLATFORM\nARG TARGETPLATFORM\nARG TARGETARCH".to_owned()])
            .chain(steps.prelude)
            .chain([format!("WORKDIR {}", in_repository(&root))])
            .chain(gather(&files))
            .chain(early.clone().filter(|_| !steps.lockfile_only))
            .chain(steps.install.map(|step| run(step, false)))
            .chain(sources)
            .chain(early.filter(|_| steps.lockfile_only))
            .chain(steps.prepare.map(|step| run(step, false)))
            .chain(application.arguments.keys().map(|name| format!("ARG {name}")))
            .chain(steps.build.map(|step| run(step, true)))
            .chain(steps.package.filter(|_| served.is_none()).map(|step| run(step, false)));
        let dockerfile = assemble(stage, runtime, last);
        written.extend(placeholders.into_iter().map(|path| (path, Vec::new())));
        Ok(Self { dockerfile, cross: steps.native, paths, written })
    }
}

pub(crate) fn tagged(repository: &Reference, tag: String) -> Reference { Reference::with_tag(repository.registry().to_owned(), repository.repository().to_owned(), tag) }

pub(crate) fn part(whole: &Reference, part: &str) -> Reference { tagged(whole, [whole.tag().unwrap_or("cache"), part].join("-").replace(['/', ','], "-")) }

fn assemble(stage: impl IntoIterator<Item = String>, runtime: &PinnedImage, last: String) -> String {
    let lines = iter::once(format!("FROM scratch AS src\nCOPY --from={CONTEXT} . /")).chain(stage).chain([format!("FROM {}", runtime.reference), last]);
    format!("{}\n", lines.format("\n"))
}

fn gather<'path>(paths: impl IntoIterator<Item = &'path String>) -> Option<String> {
    let paths = paths.into_iter().map(String::as_str).collect::<Vec<_>>();
    match paths.as_slice() {
        [] => None,
        whole if whole.contains(&"") => Some(copy("src", "", &in_repository(""))),
        paths => Some(format!("COPY --parents --from=src {}", exec_form(paths.iter().copied().chain(["/repo/"])))),
    }
}

pub(crate) fn packaged(from: &str) -> String { format!("WORKDIR /app\n{}", copy("build", from, ".")) }

pub(crate) fn copy(stage: &str, from: &str, to: &str) -> String { format!("COPY --from={stage} {}", exec_form([if from.is_empty() { "." } else { from }, to])) }

pub(crate) fn exec_form<'word>(words: impl IntoIterator<Item = &'word str>) -> String { words.into_iter().collect::<Value>().to_string() }

pub(crate) fn cache_mount(target: &str, scope: &Digest, locked: bool) -> String {
    let escaped = target.replace('\\', r"\\").replace('$', r"\$").replace('\'', r"\'").replace('"', r#"\"""#);
    let id = hash([scope.digest(), target].join("\0").as_bytes());
    let sharing = if locked { ",sharing=locked" } else { "" };
    format!(r#"--mount=type=cache,"target={escaped}",id={}-$BUILDPLATFORM-$TARGETPLATFORM{sharing}"#, id.digest())
}

pub(crate) fn hash(bytes: &[u8]) -> Digest { sha256(Hash::hash(bytes)) }
