use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_spec::image::{Digest, Platform, Sha256Digest};
use serde::Serialize;
use serde_json::Value;

use crate::ecosystems::static_site::{FILE_SERVER, PUBLIC};
use crate::ecosystems::{Application, BuildInputs, Ecosystem, EcosystemError, dotnet, in_repository, join_within, node, normalize, python, rust, static_site};
use crate::source::Snapshot;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CONTEXT: &str = "build-input";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum ImageContent<'build> {
    Application { application: &'build Application, inputs: &'build BuildInputs, generated: Option<(&'build str, &'build str)>, served: Option<&'build Path> },
    Files { folder: &'build Path, generated: Option<(&'build str, &'build str)> },
}

impl ImageContent<'_> {
    #[must_use]
    pub fn paths(&self) -> BTreeSet<PathBuf> {
        match self {
            Self::Files { folder, .. } => BTreeSet::from([PathBuf::from(normalize(folder))]),
            Self::Application { application, .. } if application.command.is_some() => BTreeSet::from([PathBuf::new()]),
            Self::Application { inputs, .. } => inputs.files.iter().chain(&inputs.manifests).chain(&inputs.sources).map(PathBuf::from).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageDefinition {
    dockerfile: String,
    builder_images: Vec<String>,
    target_images: Vec<String>,
    arguments: BTreeMap<String, String>,
}

impl ImageDefinition {
    pub(crate) const fn new(dockerfile: String, builder_images: Vec<String>, target_images: Vec<String>) -> Self { Self { dockerfile, builder_images, target_images, arguments: BTreeMap::new() } }

    #[must_use]
    pub fn dockerfile(&self) -> &str { &self.dockerfile }

    #[must_use]
    pub fn builder_images(&self) -> &[String] { &self.builder_images }

    #[must_use]
    pub fn target_images(&self) -> &[String] { &self.target_images }

    #[must_use]
    pub const fn arguments(&self) -> &BTreeMap<String, String> { &self.arguments }

    #[must_use]
    #[expect(clippy::expect_used, reason = "A build identity holds text, maps of text and platform values alone")]
    pub fn identity(&self, source: &Snapshot, builder: &Platform, target: &Platform) -> Digest {
        #[derive(Serialize)]
        struct Inputs<'build> {
            dockerfile: &'build str,
            builder_images: &'build [String],
            target_images: &'build [String],
            arguments: &'build BTreeMap<String, String>,
            tree: String,
            prefix: &'build [u8],
            builder: &'build Platform,
            target: &'build Platform,
        }
        let inputs = Inputs {
            dockerfile: &self.dockerfile,
            builder_images: &self.builder_images,
            target_images: &self.target_images,
            arguments: &self.arguments,
            tree: source.tree().to_string(),
            prefix: source.prefix().as_os_str().as_encoded_bytes(),
            builder,
            target,
        };
        hash(&serde_jcs::to_vec(&inputs).expect("canonical JSON of build inputs"))
    }
}

pub(crate) struct Steps {
    pub(crate) native: bool = false,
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

impl TryFrom<&ImageContent<'_>> for ImageDefinition {
    type Error = EcosystemError;

    fn try_from(content: &ImageContent<'_>) -> Result<Self, EcosystemError> {
        let (application, inputs, generated, served) = match *content {
            ImageContent::Files { folder, generated } => return static_site::definition(folder, generated),
            ImageContent::Application { application, inputs, generated, served } => (application, inputs, generated, served),
        };
        let Application { project, ecosystem, command, cache, arguments } = application;
        let normal = PathBuf::from(normalize(ecosystem.path()));
        let member = normal.strip_prefix(&inputs.root).map_err(|_| EcosystemError::Unlisted { folder: normal.clone(), root: PathBuf::from(&inputs.root) })?.display().to_string();
        let (folder, root) = (normalize(ecosystem.folder()), in_repository(&inputs.root));
        let workspace = Workspace { folder: &folder, member: &member, root: &root };
        let custom = command.is_some();
        let steps = match ecosystem {
            Ecosystem::Node { .. } => node::steps(workspace, inputs),
            Ecosystem::Python { .. } => python::steps(workspace, inputs, custom),
            Ecosystem::Dotnet { .. } => dotnet::steps(workspace, custom),
            Ecosystem::Rust { binary, .. } => rust::steps(workspace, binary.as_deref(), custom),
        };
        let staged = |entry: &String| copy("src", entry, &in_repository(entry));
        let write = |path: &str, text: &str| literal_file(text, |delimiter| format!("RUN install -D -m 0644 /dev/stdin {} <<'{delimiter}'", quote(path)));
        let (manifests, prepared) = (inputs.manifests.iter().map(staged), steps.prepare.is_some());
        let sources = if custom { Either::Left(iter::once(copy("src", ".", &in_repository("")))) } else { Either::Right(inputs.sources.iter().map(staged)) };
        let builder = inputs.images.builder;
        let written = steps.outputs.iter().copied().map(str::to_owned).chain(cache.iter().map(|kept| in_repository(&normalize(kept)))).unique();
        let mounts = steps.stores.iter().copied().map(cache_mount).chain(written.map(|output| {
            let id = hash([project, &root, builder, &output].join("\0").as_bytes());
            format!("{},id={}-$TARGETARCH,sharing=locked", cache_mount(&output), id.digest())
        }));
        let placeholders = inputs.placeholders.iter().filter(|_| !custom).map(|placeholder| write(&in_repository(placeholder), ""));
        let generated = generated
            .map(|(path, text)| {
                let within = join_within("", path)?;
                (!within.is_empty()).then_some((within, text)).ok_or_else(|| EcosystemError::Outside { path: PathBuf::from(path) })
            })
            .transpose()?;
        let build = match (ecosystem, command) {
            (Ecosystem::Rust { .. }, command) => Some(rust::build_command(command.as_ref(), steps.build)),
            (_, Some(words)) => Some(exec_form(words)),
            (_, None) => steps.build,
        };
        let (runtime, last) = match served {
            Some(relative) => (FILE_SERVER, copy("build", &normalize(&Path::new(&steps.output).join(join_within("", &normalize(relative))?)), PUBLIC)),
            None => (inputs.images.runtime, steps.runtime),
        };
        let stage = iter::once(if steps.native { format!("FROM --platform=$BUILDPLATFORM {builder} AS build") } else { format!("FROM {builder} AS build") })
            .chain(["ARG TARGETARCH".to_owned()])
            .chain(steps.prelude)
            .chain([format!("WORKDIR {root}")])
            .chain(inputs.files.iter().map(staged))
            .chain(manifests.clone().filter(|_| !prepared))
            .chain(placeholders)
            .chain(steps.install)
            .chain(sources)
            .chain(manifests.filter(|_| prepared))
            .chain(generated.map(|(path, text)| write(&in_repository(&path), text)))
            .chain(steps.prepare)
            .chain(arguments.keys().map(|name| format!("ARG {name}")))
            .chain(build.map(|build| iter::once("RUN".to_owned()).chain(mounts).chain([build]).join(" ")))
            .chain(steps.package.filter(|_| served.is_none()));
        let dockerfile = assemble(stage, runtime, last);
        let builder_images = steps.native.then(|| builder.to_owned()).into_iter().collect();
        let target_images = iter::chain((!steps.native).then_some(builder), [runtime]).unique().map(str::to_owned).collect();
        Ok(Self { dockerfile, builder_images, target_images, arguments: arguments.clone() })
    }
}

// --- [INSTRUCTIONS]

pub(crate) fn assemble(stage: impl IntoIterator<Item = String>, runtime: &str, last: String) -> String {
    let lines = iter::once(format!("FROM scratch AS src\nCOPY --from={CONTEXT} . /")).chain(stage).chain([format!("FROM {runtime}"), last]);
    format!("{}\n", lines.format("\n"))
}

pub(crate) fn cached(mounts: &[&str], command: &str) -> String { iter::once("RUN".to_owned()).chain(mounts.iter().copied().map(cache_mount)).chain([command.to_owned()]).join(" ") }

pub(crate) fn packaged(from: &str) -> String { format!("WORKDIR /app\n{}", copy("build", from, ".")) }

pub(crate) fn copy(stage: &str, from: &str, to: &str) -> String { format!("COPY --from={stage} [{}, {}]", Value::from(if from.is_empty() { "." } else { from }), Value::from(to)) }

pub(crate) fn exec_form(words: &NEVec<String>) -> String { Value::from(words.iter().map(String::as_str).collect::<Vec<_>>()).to_string() }

pub(crate) fn literal_file(text: &str, instruction: impl FnOnce(&str) -> String) -> String {
    const DELIMITER: &str = "FILE";
    let longest = text.lines().filter_map(|line| line.strip_prefix(DELIMITER)).filter(|rest| rest.bytes().all(|byte| byte == b'_')).map(|rest| rest.len() + 1).max();
    let delimiter = format!("{DELIMITER}{}", "_".repeat(longest.unwrap_or(0)));
    let ending = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
    format!("{}\n{text}{ending}{delimiter}", instruction(&delimiter))
}

#[expect(clippy::expect_used, reason = "A word holds no NUL: manifests naming a target with one are refused where read, and paths hold none")]
pub(crate) fn quote(word: &str) -> Cow<'_, str> { shlex::try_quote(word).expect("a word of a shell command holds no NUL") }

fn cache_mount(target: &str) -> String {
    if target.chars().any(|character| character.is_whitespace() || matches!(character, ',' | '"' | '\'' | '\\' | '$')) {
        let escaped = target.replace('\\', r"\\").replace('$', r"\$").replace('\'', r"\'").replace('"', r#"\"""#);
        format!(r#"--mount=type=cache,"target={escaped}""#)
    } else {
        format!("--mount=type=cache,target={target}")
    }
}

// --- [DIGESTS]

pub(crate) fn hash(bytes: &[u8]) -> Digest {
    #[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
    let digest = hex::encode(Hash::hash(bytes)).parse::<Sha256Digest>().expect("a SHA-256 digest");
    Digest::from(digest)
}
