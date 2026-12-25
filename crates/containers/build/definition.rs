use core::cmp::Ordering;
use core::fmt::Display;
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

    pub(crate) fn each(&self) -> impl Iterator<Item = Self> { self.platforms.iter().map(|platform| self.clone().on(NEVec::new(platform.clone()))) }

    #[must_use]
    pub fn published_in(&self, repository: &Reference) -> Reference { tagged(repository, self.digest().digest()) }
}

pub(crate) struct Recipe {
    pub(crate) dockerfile: String,
    pub(crate) arguments: BTreeMap<VariableName, String> = BTreeMap::new(),
    pub(crate) secrets: BTreeSet<VariableName> = BTreeSet::new(),
    pub(crate) cross: bool,
    pub(crate) paths: BTreeSet<PathBuf>,
    pub(crate) placeholders: BTreeSet<String> = BTreeSet::new(),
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
    pub(crate) build: String,
    pub(crate) package: Option<String> = None,
    pub(crate) output: Option<&'static str> = None,
    pub(crate) runtime: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Recipe {
    pub(crate) fn files(folder: &Path) -> Result<Self, EcosystemError> {
        let folder = join_within("", folder)?;
        Ok(Self { dockerfile: format!("{}\n", served(CONTEXT, &format!("/{folder}"))), cross: true, paths: BTreeSet::from([PathBuf::from(folder)]), .. })
    }

    pub(crate) fn application(application: &Application, inputs: BuildInputs, folder: Option<&Path>) -> Result<Self, EcosystemError> {
        let BuildInputs { root, files, manifests, sources, placeholders, images: BaseImages { builder, runtime }, package_manager, steps } = inputs;
        let Application { project, ecosystem, command, cache, arguments, secrets, .. } = application;
        let toolchain = (builder.digest.to_string(), package_manager.as_ref().map(ToString::to_string));
        let stores = steps.stores.iter().map(|target| cache_mount(target, &identity(&(&toolchain, target)), false));
        let mounts = stores.chain(secrets.iter().map(|name| format!("--mount=type=secret,id={name},env={name},required=true"))).collect::<Vec<_>>();
        let run = |step: &str, kept: &[String]| format!("RUN {}", mounts.iter().chain(kept).map(String::as_str).chain([step]).format(" "));

        let stated = cache.iter().map(|path| Ok(in_repository(&join_within("", path)?)));
        let kept = stated.chain(steps.outputs.iter().map(|&target| Ok(target.to_owned()))).collect::<Result<BTreeSet<_>, EcosystemError>>()?;
        let numbered = kept.iter().enumerate().map(|(index, target)| {
            let scope = identity(&(project, &root, &toolchain, &steps.build, arguments, target));
            (format!("ARG {index}={}", escaped(target)), cache_mount(&format!("${index}"), &scope, true))
        });
        let (targets, outputs): (Vec<_>, Vec<_>) = numbered.unzip();

        let early = files.iter().chain(manifests.iter().filter(|_| !steps.lockfile_only)).collect::<BTreeSet<_>>();
        let (package, last) = match folder {
            Some(folder) => {
                let output = match steps.output {
                    Some(stated) => stated.to_owned(),
                    None => in_repository(&join_within("", ecosystem.folder())?),
                };
                (None, served("build", &join(&output, &join_within("", folder)?)))
            }
            None => (steps.package, format!("FROM {}\n{}", runtime.reference, steps.runtime)),
        };
        let native = if steps.native { "--platform=$BUILDPLATFORM " } else { "" };
        let instructions = iter::once(format!("FROM {native}{} AS build\nARG TARGETPLATFORM TARGETARCH\nENV SOURCE_DATE_EPOCH=315532800", builder.reference))
            .chain(steps.prelude)
            .chain([format!("WORKDIR {}", escaped(&in_repository(&root)))])
            .chain(steps.install.map(|step| format!("{}\n{}", gather(CONTEXT, "", early, &in_repository("")), run(&step, &[]))))
            .chain([copy(CONTEXT, "/", &in_repository(""))])
            .chain(steps.prepare.map(|step| run(&step, &[])))
            .chain(arguments.keys().map(|name| format!("ARG {name}")))
            .chain(targets)
            .chain([run(&steps.build, &outputs)])
            .chain(package.map(|step| run(&step, &[])))
            .chain([last]);
        let dockerfile = format!("{}\n", instructions.format("\n"));

        let (paths, placeholders) = match command {
            Some(_) => (BTreeSet::from([PathBuf::new()]), BTreeSet::new()),
            None => ([files, manifests, sources].into_iter().flatten().map(PathBuf::from).collect(), placeholders),
        };
        Ok(Self { dockerfile, arguments: arguments.clone(), secrets: secrets.clone(), cross: steps.native, paths, placeholders })
    }
}

#[expect(clippy::expect_used, reason = "Definitions, scopes and evaluations hold text, lists and maps of text, flags and platforms alone")]
pub(crate) fn identity(value: &impl Serialize) -> Digest { canonical_digest(value).expect("canonical JSON of text") }

pub(crate) fn part(whole: &Reference, part: impl Display) -> Reference { tagged(whole, &format!("{}-{part}", whole.tag().unwrap_or("cache")).replace(['/', ','], "-")) }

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
