use core::cmp::Ordering;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gix::ObjectId;
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::{DisplayFromStr, serde_as};
use zirbana_registry::{canonical_digest, platforms, tagged};

use crate::ecosystems::{Application, BaseImages, BuildInputs, EcosystemError, IMAGES, in_repository, join, join_within};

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
    pub fn digest(&self) -> Digest { identity(self) }

    pub(crate) fn on(self, platforms: NEVec<Platform>) -> Self {
        let distinguished = |platform: Platform| {
            let stated = |variant| platforms::new(platform.os().clone(), platform.architecture().clone(), variant);
            match stated(None) {
                general if platforms::compare(&general, &platform) == Some(Ordering::Equal) => general,
                _ => stated(platform.variant().clone()),
            }
        };
        let mut platforms = platforms.into_nonempty_iter().map(distinguished).sorted_by_key(|platform| platforms::display(platform).to_string()).collect::<NEVec<_>>();
        platforms.dedup();
        Self { platforms, ..self }
    }

    #[must_use]
    pub fn published_in(&self, repository: &Reference) -> Reference { tagged(repository, self.digest().digest()) }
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
        let written = generated.iter().map(|(path, text)| Ok((join_within("", path)?, text.as_bytes().to_vec()))).collect::<Result<BTreeMap<_, _>, EcosystemError>>()?;
        let served = match content {
            Content::Files { folder, .. } => Some(join_within("", folder)?),
            Content::Application(_) => None,
        };
        let serve = |stage: &str, folder: &str| format!("FROM {}\n{}", IMAGES.static_web_server.reference, copy(stage, folder, "/public"));
        match content.application().zip(inputs) {
            None => {
                let folder = served.unwrap_or_default();
                let outside = written.keys().find(|path| !Path::new(path).starts_with(&folder));
                outside.map_or(Ok(()), |path| Err(EcosystemError::Outside { path: PathBuf::from(path) }))?;
                Ok(Self { dockerfile: format!("{}\n", serve(CONTEXT, &format!("/{folder}"))), cross: true, paths: BTreeSet::from([PathBuf::from(folder)]), written })
            }
            Some((application, BuildInputs { root, files, manifests, sources, placeholders, installed: _, images: BaseImages { builder, runtime }, package_manager, steps })) => {
                let (package, last) = match &served {
                    Some(folder) => (None, serve("build", &join(&steps.output, folder))),
                    None => (steps.package, format!("FROM {}\n{}", runtime.reference, steps.runtime)),
                };
                let toolchain = (builder.digest.to_string(), package_manager.as_ref().map(ToString::to_string));
                let stores = steps.stores.iter().map(|target| cache_mount(target, &identity(&(&toolchain, target)), false));
                let secrets = application.secrets.iter().map(|name| format!("--mount=type=secret,id={name},env={name},required=true"));
                let mounts = stores.chain(secrets).collect::<Vec<_>>();
                let run = |step: &str, kept: &[String]| iter::once("RUN").chain(mounts.iter().chain(kept).map(String::as_str)).chain([step]).join(" ");
                let folders = application.cache.iter().map(|folder| Ok(in_repository(&join_within("", folder)?)));
                let kept = folders.chain(steps.outputs.iter().map(|&target| Ok(target.to_owned()))).collect::<Result<BTreeSet<_>, EcosystemError>>()?;
                let output = |(index, target): (usize, &String)| {
                    let scope = (&application.project, &root, &toolchain, &steps.build, &application.arguments, target);
                    (format!("ARG KEPT_{index}={}", quoted(target)), cache_mount(&format!("$KEPT_{index}"), &identity(&scope), true))
                };
                let (targets, outputs): (Vec<_>, Vec<_>) = kept.iter().enumerate().map(output).unzip();
                let early = files.iter().chain(manifests.iter().filter(|_| !steps.lockfile_only)).collect::<BTreeSet<_>>();
                let instructions = [
                    Some(format!("FROM {}{} AS build", if steps.native { "--platform=$BUILDPLATFORM " } else { "" }, builder.reference)),
                    Some("ARG TARGETPLATFORM TARGETARCH\nENV SOURCE_DATE_EPOCH=315532800".to_owned()),
                    steps.prelude,
                    Some(format!("WORKDIR {}", quoted(&in_repository(&root)))),
                    steps.install.map(|step| iter::chain(gather(&early), [run(&step, &[])]).join("\n")),
                    Some(copy(CONTEXT, "/", &in_repository(""))),
                    steps.prepare.map(|step| run(&step, &[])),
                    (!application.arguments.is_empty()).then(|| format!("ARG {}", application.arguments.keys().format(" "))),
                    steps.build.as_ref().or(package.as_ref()).map(|step| targets.into_iter().chain([run(step, &outputs)]).join("\n")),
                    steps.build.as_ref().and(package).map(|step| run(&step, &[])),
                    Some(last),
                ];
                let dockerfile = format!("{}\n", instructions.into_iter().flatten().format("\n"));
                let (paths, placeholders) = match &application.command {
                    Some(_) => (BTreeSet::from([PathBuf::new()]), BTreeSet::new()),
                    None => (files.iter().chain(&manifests).chain(&sources).map(PathBuf::from).collect(), placeholders),
                };
                Ok(Self { dockerfile, cross: steps.native, paths, written: written.into_iter().chain(placeholders.into_iter().map(|path| (path, Vec::new()))).collect() })
            }
        }
    }
}

#[expect(clippy::expect_used, reason = "Definitions and scopes hold text, lists and maps of text, flags and platforms alone")]
fn identity(value: &impl Serialize) -> Digest { canonical_digest(value).expect("canonical JSON of text") }

pub(crate) fn part(whole: &Reference, part: &str) -> Reference { tagged(whole, &[whole.tag().unwrap_or("cache"), part].join("-").replace(['/', ','], "-")) }

fn gather(paths: &BTreeSet<&String>) -> Option<String> {
    let sources = |path: &&String| Value::from(pattern(&format!("/{path}")));
    (!paths.is_empty()).then(|| format!("COPY --parents --from={CONTEXT} [{}, \"/repo/\"]", paths.iter().map(sources).format(", \\\n  ")))
}

pub(crate) fn packaged(from: &str) -> String { format!("WORKDIR /app\n{}", copy("build", from, ".")) }

pub(crate) fn copy(stage: &str, from: &str, to: &str) -> String { format!("COPY --from={stage} {}", exec_form([pattern(from).as_str(), &escaped(to, &['\\', '$', '"', '\''])])) }

pub(crate) fn exec_form<'word>(words: impl IntoIterator<Item = &'word str>) -> String { words.into_iter().collect::<Value>().to_string() }

pub(crate) fn quoted(text: &str) -> String { format!("\"{}\"", escaped(text, &['\\', '$', '"'])) }

fn escaped(text: &str, special: &[char]) -> String { text.chars().flat_map(|character| special.contains(&character).then_some('\\').into_iter().chain([character])).collect() }

fn pattern(path: &str) -> String {
    let literal = |character: char| match character {
        '*' | '?' | '\\' | '^' | '"' | '\'' => "?".to_owned(),
        '[' | '!' | '$' => format!("[{character}]"),
        space if space.is_whitespace() => format!("[{space}]"),
        ordinary => ordinary.to_string(),
    };
    path.chars().map(literal).collect()
}

pub(crate) fn cache_mount(target: &str, scope: &Digest, locked: bool) -> String {
    let sharing = if locked { ",sharing=locked" } else { "" };
    format!("--mount=type=cache,target={target},id={}-$TARGETPLATFORM{sharing}", scope.digest())
}
