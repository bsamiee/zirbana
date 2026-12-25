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

use crate::ecosystems::{Application, BaseImages, BuildInputs, EcosystemError, IMAGES, VariableName, in_repository, join, join_within};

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
    pub arguments: BTreeMap<VariableName, String>,
    pub secrets: BTreeSet<VariableName>,
    pub labels: BTreeMap<String, String>,
    pub cross: bool,
    pub platforms: NEVec<Platform>,
}

impl ImageDefinition {
    #[must_use]
    pub fn digest(&self) -> Digest { identity(self) }

    pub(crate) fn on(self, platforms: NEVec<Platform>) -> Self {
        let spelled = |platform: Platform| match platforms::new(platform.os().clone(), platform.architecture().clone(), None) {
            general if platforms::compare(&general, &platform) == Some(Ordering::Equal) => general,
            _ => platform,
        };
        let mut platforms = platforms.into_nonempty_iter().map(spelled).sorted_by_key(|platform| platforms::display(platform).to_string()).collect::<NEVec<_>>();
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
    pub(crate) fn files(folder: &Path, generated: &BTreeMap<String, String>) -> Result<Self, EcosystemError> {
        let folder = join_within("", folder)?;
        Ok(Self { dockerfile: format!("{}\n", served(CONTEXT, &format!("/{folder}"))), cross: true, paths: BTreeSet::from([PathBuf::from(folder)]), written: written(generated)? })
    }

    pub(crate) fn application(application: &Application, inputs: BuildInputs, folder: Option<&Path>, generated: &BTreeMap<String, String>) -> Result<Self, EcosystemError> {
        let BuildInputs { root, files, manifests, sources, placeholders, images: BaseImages { builder, runtime }, package_manager, steps } = inputs;
        let toolchain = (builder.digest.to_string(), package_manager.as_ref().map(ToString::to_string));
        let stores = steps.stores.iter().map(|target| cache_mount(target, &identity(&(&toolchain, target)), false));
        let secrets = application.secrets.iter().map(|name| format!("--mount=type=secret,id={name},env={name},required=true"));
        let mounts = stores.chain(secrets).collect::<Vec<_>>();
        let run = |step: &str, kept: &[String]| iter::once("RUN").chain(mounts.iter().chain(kept).map(String::as_str)).chain([step]).join(" ");

        let stated = application.cache.iter().map(|path| Ok(in_repository(&join_within("", path)?)));
        let kept = stated.chain(steps.outputs.iter().map(|&target| Ok(target.to_owned()))).collect::<Result<BTreeSet<_>, EcosystemError>>()?;
        let scope = |target: &String| identity(&(&application.project, &root, &toolchain, &steps.build, &application.arguments, target));
        let targets = kept.iter().enumerate().map(|(index, target)| format!("ARG KEPT_{index}={}", escaped(target)));
        let outputs = kept.iter().enumerate().map(|(index, target)| cache_mount(&format!("$KEPT_{index}"), &scope(target), true)).collect::<Vec<_>>();

        let early = files.iter().chain(manifests.iter().filter(|_| !steps.lockfile_only)).collect::<BTreeSet<_>>();
        let (package, last) = match folder {
            Some(folder) => (None, served("build", &join(&steps.output, &join_within("", folder)?))),
            None => (steps.package, format!("FROM {}\n{}", runtime.reference, steps.runtime)),
        };
        let instructions = iter::once(format!("FROM {}{} AS build", if steps.native { "--platform=$BUILDPLATFORM " } else { "" }, builder.reference))
            .chain(["ARG TARGETPLATFORM TARGETARCH\nENV SOURCE_DATE_EPOCH=315532800".to_owned()])
            .chain(steps.prelude)
            .chain([format!("WORKDIR {}", escaped(&in_repository(&root)))])
            .chain(steps.install.map(|step| [gather(CONTEXT, "", early, &in_repository("")), run(&step, &[])]).into_iter().flatten())
            .chain([copy(CONTEXT, "/", &in_repository(""))])
            .chain(steps.prepare.map(|step| run(&step, &[])))
            .chain(application.arguments.keys().map(|name| format!("ARG {name}")))
            .chain(targets)
            .chain(steps.build.as_ref().map(|step| run(step, &outputs)))
            .chain(package.map(|step| run(&step, &[])))
            .chain([last]);
        let dockerfile = format!("{}\n", instructions.format("\n"));

        let (paths, placeholders) = match &application.command {
            Some(_) => (BTreeSet::from([PathBuf::new()]), BTreeSet::new()),
            None => ([files, manifests, sources].into_iter().flatten().map(PathBuf::from).collect(), placeholders),
        };
        let written = placeholders.into_iter().map(|path| (path, vec![0xFF])).chain(written(generated)?).collect();
        Ok(Self { dockerfile, cross: steps.native, paths, written })
    }
}

fn written(generated: &BTreeMap<String, String>) -> Result<BTreeMap<String, Vec<u8>>, EcosystemError> {
    generated.iter().map(|(path, text)| Ok((join_within("", path)?, text.as_bytes().to_vec()))).collect()
}

#[expect(clippy::expect_used, reason = "Definitions, scopes and evaluations hold text, lists and maps of text, flags and platforms alone")]
pub(crate) fn identity(value: &impl Serialize) -> Digest { canonical_digest(value).expect("canonical JSON of text") }

pub(crate) fn part(whole: &Reference, part: &str) -> Reference { tagged(whole, &[whole.tag().unwrap_or("cache"), part].join("-").replace(['/', ','], "-")) }

pub(crate) fn gather<'path>(stage: &str, from: &str, paths: impl IntoIterator<Item = &'path String>, to: &str) -> String {
    let words = paths.into_iter().map(|path| pattern(&format!("{from}/./{path}"))).chain([escaped(&format!("{to}/"))]).map(Value::from);
    format!("COPY --parents --from={stage} [{}]", words.format(", \\\n  "))
}

fn served(stage: &str, folder: &str) -> String { format!("FROM {}\n{}", IMAGES.static_web_server.reference, copy(stage, folder, "/public")) }

pub(crate) fn packaged(from: &str) -> String { format!("WORKDIR /app\n{}", copy("build", from, ".")) }

pub(crate) fn copy(stage: &str, from: &str, to: &str) -> String { format!("COPY --from={stage} {}", exec_form([&*pattern(from), &*escaped(to)])) }

pub(crate) fn exec_form<'word>(words: impl IntoIterator<Item = &'word str>) -> String { words.into_iter().collect::<Value>().to_string() }

pub(crate) fn escaped(text: &str) -> String { text.chars().flat_map(|character| r#"\$"' "#.contains(character).then_some('\\').into_iter().chain([character])).collect() }

fn pattern(path: &str) -> String { escaped(&path.chars().map(|character| if r"*?\^[!".contains(character) { format!(r"[\{character}]") } else { character.to_string() }).collect::<String>()) }

pub(crate) fn cache_mount(target: &str, scope: &Digest, locked: bool) -> String {
    let sharing = if locked { ",sharing=locked" } else { "" };
    format!("--mount=type=cache,target={target},id={}-$TARGETPLATFORM{sharing}", scope.digest())
}
