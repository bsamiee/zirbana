use core::error::Error;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use globset::{GlobBuilder, GlobMatcher};
use itertools::Itertools;
use nodejs_semver::{Range, Version};
use nonempty_collections::NEVec;
use oci_spec::image::{Digest, Platform};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use zirbana_registry::{PinnedImage, sha256};

use self::recipe::{Inputs, PUBLIC, Purpose, Reaction, Recipe, from_build};
use crate::dockerfile::{Instruction, identity};
use crate::variables::{Variable, VariableError, VariableName};

// --- [MODULES] -------------------------------------------------------------------------

mod dotnet;
mod node;
mod python;
pub(crate) mod recipe;
mod rust;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [APPLICATIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ecosystem {
    Node { folder: PathBuf, include_workspace_root: bool = false },
    Python { folder: PathBuf },
    Rust { folder: PathBuf, binary: Option<String> = None },
    Dotnet { project: PathBuf },
}

impl Ecosystem {
    pub(crate) fn folder(&self) -> &Path { if let Self::Dotnet { project } = self { project.parent().unwrap_or(project) } else { self.project().1 } }
    pub(crate) fn subject(&self, purpose: Purpose) -> (String, Purpose) { (self.project().1.display().to_string(), purpose) }
    pub(crate) fn role(&self, path: &Path) -> Option<FileRole> { self.project().0.role(path) }

    fn project(&self) -> (&'static Language, &Path) {
        match self {
            Self::Node { folder, .. } => (&node::LANGUAGE, folder),
            Self::Python { folder } => (&python::LANGUAGE, folder),
            Self::Rust { folder, .. } => (&rust::LANGUAGE, folder),
            Self::Dotnet { project } => (&dotnet::LANGUAGE, project),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileRole {
    Dependency,
    Configuration,
    Source,
}

impl FileRole {
    pub fn of(path: &Path) -> Option<Self> { LANGUAGES.into_iter().filter_map(|language| language.role(path)).min() }

    pub fn is_manifest(self) -> bool { self != Self::Source }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub project: String,
    pub ecosystem: Ecosystem,
    pub command: Option<NEVec<String>> = None,
    pub static_files: Option<PathBuf> = None,
    pub inputs: Option<BTreeSet<PathBuf>> = None,
    pub cache: Vec<PathBuf> = Vec::new(),
    pub variables: BTreeMap<VariableName, Variable> = BTreeMap::new(),
    pub images: Option<Box<Stages<PinnedImage>>> = None,
    pub packages: Stages<BTreeSet<String>> = Stages { builder: BTreeSet::new(), runtime: BTreeSet::new() },
}

impl Application {
    pub async fn recipe<E: From<EcosystemError>>(&self, purpose: Purpose, files: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Recipe, E> {
        let recipe = match self.read(purpose, files)? {
            Reading::Recipe(recipe) => *recipe,
            Reading::Evaluation(evaluation, read) => read(&run(evaluation).await?)?,
        };
        let folder = in_repository(&join_within("", self.ecosystem.folder())?);
        Ok(match &self.static_files {
            Some(served) => {
                let served = from_build(&join(recipe.output.unwrap_or(&folder), &join_within("", served)?), PUBLIC);
                let packaging = if recipe.build.instructions.is_empty() { recipe.packaging } else { Vec::new() };
                Recipe { packaging, environment: Vec::new(), files: Some(vec![served]), ..recipe }
            }
            None => Recipe { environment: iter::chain(recipe.environment, [Instruction::folder(&folder)]).collect(), ..recipe },
        })
    }

    fn read<'files>(&'files self, purpose: Purpose, files: &'files BTreeMap<String, Vec<u8>>) -> Result<Reading<'files>, EcosystemError> {
        (self.ecosystem.project().0.read)(Project::new(self, purpose, files)?)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stages<T> {
    pub builder: T,
    pub runtime: T,
}

#[derive(Deserialize)]
struct Images {
    certificates: PinnedImage,
    debian: PinnedImage,
    dotnet_runtime: Vec<PinnedImage>,
    dotnet_sdk: Vec<PinnedImage>,
    dotnet_sdk_aot: Vec<PinnedImage>,
    node: Vec<PinnedImage>,
    rust: PinnedImage,
    static_web_server: PinnedImage,
    uv: PinnedImage,
}

// --- [READINGS]

#[derive(Debug)]
pub struct Evaluation<'files> {
    pub image: &'files PinnedImage,
    pub files: BTreeMap<&'files str, &'files [u8]>,
    pub folder: String,
    pub command: Vec<String>,
    pub secrets: BTreeSet<&'files VariableName> = BTreeSet::new(),
    pub packages: &'files BTreeSet<String> = &BTreeSet::new(),
    pub subject: (String, Purpose) = (String::new(), Purpose::Release),
}

impl Evaluation<'_> {
    pub fn key(&self, platform: &Platform) -> Digest {
        let Self { image, files, folder, command, secrets, packages, .. } = self;
        identity(&(image.reference.whole(), files.iter().map(|(path, bytes)| (path, sha256(bytes))).collect::<BTreeMap<_, _>>(), folder, command, platform, secrets, packages))
    }
}

pub(crate) struct Language {
    projects: &'static [&'static str],
    roles: LazyLock<Vec<(FileRole, GlobMatcher)>>,
    runnable: fn(&str, &BTreeMap<String, Vec<u8>>) -> Result<Option<(Application, Option<NEVec<String>>)>, EcosystemError>,
    read: for<'files> fn(Project<'files>) -> Result<Reading<'files>, EcosystemError>,
}

impl Language {
    pub(crate) fn of(name: &str) -> Option<(&'static Self, &'static [&'static str])> {
        let extension = Path::new(name).extension().and_then(OsStr::to_str);
        LANGUAGES.into_iter().find_map(|language| {
            let rank = language.projects.iter().position(|project| *project == name || Some(*project) == extension)?;
            Some((language, language.projects.get(..rank)?))
        })
    }

    pub(crate) fn discover(&self, path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<(Application, Option<NEVec<String>>)>, EcosystemError> {
        (self.runnable)(path, files)?.map(|found| found.0.read(Purpose::Release, files).map(drop).map(|()| found)).transpose()
    }

    fn role(&self, path: &Path) -> Option<FileRole> { self.roles.iter().find(|(_, names)| names.is_match(path)).map(|(role, _)| *role) }
}

enum Reading<'files> {
    Recipe(Box<Recipe>),
    Evaluation(Evaluation<'files>, Box<dyn FnOnce(&[u8]) -> Result<Recipe, EcosystemError> + Send + 'files>),
}

struct Project<'files> {
    application: &'files Application,
    purpose: Purpose,
    files: &'files BTreeMap<String, Vec<u8>>,
    path: String,
    root: String = String::new(),
    lockfile: &'files str = "",
}

impl<'files> Project<'files> {
    fn new(application: &'files Application, purpose: Purpose, files: &'files BTreeMap<String, Vec<u8>>) -> Result<Self, EcosystemError> {
        let purpose = match purpose {
            Purpose::Development(Reaction::Reload) if application.static_files.is_some() => Purpose::Development(Reaction::Restart),
            purpose => purpose,
        };
        Ok(Self { application, purpose, files, path: join_within("", application.ecosystem.project().1)?, .. })
    }

    fn locked<T: Copy>(self, ranks: &[&[(&'static str, T)]]) -> Result<(Self, T), EcosystemError> {
        let files = self.files;
        let marked = |at: &Path| {
            let present = |&(name, tool): &(&'static str, T)| Some((name, (tool, files.get_key_value(at.join(name).to_str()?)?.0)));
            ranks.iter().find_map(|rank| uncontested(at, rank.iter().filter_map(present)).transpose())
        };
        let nearest = Path::new(&self.path).ancestors().find_map(marked).transpose()?;
        let lockfiles = ranks.iter().flat_map(|rank| rank.iter().map(|&(lockfile, _)| lockfile));
        let (tool, lockfile) = nearest.ok_or_else(|| EcosystemError::Unlocked { folder: PathBuf::from(&self.path), lockfiles: lockfiles.collect() })?;
        Ok((Self { root: folder(lockfile).to_owned(), lockfile, ..self }, tool))
    }

    fn member(&self) -> Option<&str> { Path::new(&self.path).strip_prefix(&self.root).ok()?.to_str().filter(|member| !member.is_empty()) }
    fn quoted(&self) -> Result<Cow<'_, str>, shlex::QuoteError> { shlex::try_quote(self.member().unwrap_or(".")) }

    fn above(&self, from: &str, names: &[&str]) -> impl Iterator<Item = &'files str> {
        let files = self.files;
        let folders = Path::new(from).ancestors().filter_map(Path::to_str);
        folders.flat_map(move |folder| names.iter().filter_map(move |name| Some(files.get_key_value(&join(folder, name))?.0.as_str())))
    }

    fn images(&self, select: impl FnOnce() -> Result<[&'files PinnedImage; 2], EcosystemError>) -> Result<[&'files PinnedImage; 2], EcosystemError> {
        let Application { images, static_files, packages, .. } = self.application;
        match (images.as_deref(), static_files) {
            (Some(Stages { builder, runtime }), _) => Ok([builder, runtime]),
            (None, None) => select(),
            (None, Some(_)) if packages.runtime.is_empty() => select().map(|[builder, _]| [builder, &IMAGES.static_web_server]),
            (None, Some(_)) => Err(EcosystemError::StaticPackages),
        }
    }

    fn authorities(&self, bundle: &str) -> Option<Instruction> {
        self.application.images.is_none().then(|| Instruction::copy(Some(&IMAGES.certificates.reference.whole()), "/etc/ssl/certs/ca-certificates.crt", bundle))
    }

    fn command(&self) -> Option<Vec<String>> {
        let command = self.application.command.as_ref().filter(|_| self.purpose != Purpose::Development(Reaction::Reload))?;
        Some(command.iter().cloned().collect())
    }

    fn sources<'member>(&self, reached: &BTreeSet<String>, members: impl IntoIterator<Item = &'member str>) -> Result<Inputs, EcosystemError> {
        let Application { command, inputs, .. } = self.application;
        let whole = || command.as_ref().map(|_| BTreeSet::from([PathBuf::new()]));
        let named = inputs.clone().or_else(whole).unwrap_or_default().iter().map(|path| join_within("", path)).collect::<Result<BTreeSet<_>, _>>()?;
        let omitted = members.into_iter().filter(|at| !reached.contains(*at) && !named.iter().any(|folder| Path::new(at).starts_with(folder)));
        Ok(Inputs { paths: reached | &named, omitted: omitted.map(str::to_owned).collect(), .. })
    }

    fn unlisted(&self) -> EcosystemError { EcosystemError::Unlisted { folder: PathBuf::from(&self.path), root: PathBuf::from(&self.root) } }
}

// --- [FAILURES]

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EcosystemError {
    #[error(transparent)]
    Variable(#[from] VariableError),
    #[error(transparent)]
    Argument(#[from] shlex::QuoteError),
    #[error("the source holds no {} at or above `{}`. Write one with the package manager, and do not ignore it in version control", lockfiles.iter().format(" or "), named(folder))]
    Unlocked { folder: PathBuf, lockfiles: Vec<&'static str> },
    #[error("`{}` holds {}, each written by another package manager. Keep the one you install with", named(folder), lockfiles.iter().format(" and "))]
    Contested { folder: PathBuf, lockfiles: Vec<&'static str> },
    #[error("the workspace at `{}` has no `{}`. Correct the path, or add it to the members of the workspace", named(root), named(folder))]
    Unlisted { folder: PathBuf, root: PathBuf },
    #[error("`{}` is outside the repository", path.display())]
    Outside { path: PathBuf },
    #[error("`{}` is outside the Dockerfile context `{}`", path.display(), named(context))]
    OutsideContext { path: PathBuf, context: PathBuf },
    #[error("runtime system packages need a Debian-based static file server image. Set `images.runtime` or remove `packages.runtime`")]
    StaticPackages,
    #[error("could not read {input}")]
    Malformed { input: String, source: Box<dyn Error + Send + Sync> },
    #[error("`{}` states {tool} {range}, which none of {} satisfies", path.display(), offered.iter().format(", "))]
    Unsatisfied { path: PathBuf, tool: &'static str, range: Box<Range>, offered: Vec<Version> },
    #[error("`{}` pins no exact release of {manager} at `{field}`", path.display())]
    Unmanaged { path: PathBuf, manager: PackageManager, field: &'static str },
    #[error("uv installs the packages and does not read `{setting}`, which is for pip. State an index in `uv.toml`, and its login as `UV_INDEX_<NAME>_USERNAME` and `UV_INDEX_<NAME>_PASSWORD`")]
    PipSetting { setting: String },
}

impl EcosystemError {
    pub(crate) fn malformed<S: Into<Box<dyn Error + Send + Sync>>>(input: impl Into<String>) -> impl FnOnce(S) -> Self {
        let input = input.into();
        move |source| Self::Malformed { input, source: source.into() }
    }
}

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The bundled TOML names each image by digest")]
static IMAGES: LazyLock<Images> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("pinned base images"));

static LANGUAGES: [&Language; 4] = [&node::LANGUAGE, &python::LANGUAGE, &rust::LANGUAGE, &dotnet::LANGUAGE];

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PATHS]

pub(crate) fn within(path: &Path) -> Option<PathBuf> { path.strip_prefix(".").unwrap_or(path).normalize_lexically().ok().filter(|path| path.is_relative()) }
pub(crate) fn join(folder: &str, name: &str) -> String { Path::new(folder).join(name).display().to_string() }

pub(crate) fn join_within(from: &str, relative: impl AsRef<Path>) -> Result<String, EcosystemError> {
    let path = Path::new(from).join(relative);
    within(&path).map(|path| path.display().to_string()).ok_or(EcosystemError::Outside { path })
}

pub(crate) fn in_repository(path: &str) -> String {
    const REPOSITORY: &str = "/app";
    if path.is_empty() { REPOSITORY.to_owned() } else { format!("{REPOSITORY}/{path}") }
}

fn folder(path: &str) -> &str { Path::new(path).parent().and_then(Path::to_str).unwrap_or_default() }
fn named(path: &Path) -> impl fmt::Display { if path.as_os_str().is_empty() { Path::new(".") } else { path }.display() }

// --- [IMAGES]

pub(crate) fn install_packages(packages: &BTreeSet<String>) -> Result<Option<String>, EcosystemError> {
    let names = shlex::try_join(packages.iter().map(String::as_str))?;
    Ok((!names.is_empty()).then(|| format!("apt-get update && apt-get install -y --no-install-recommends -- {names} && rm -rf /var/lib/apt/lists/*")))
}

fn release<K: Ord>(pinned: &'static [PinnedImage], tool: &'static str, stated: Option<(String, Range)>, rank: impl Fn(&Version) -> K) -> Result<(Version, &'static PinnedImage), EcosystemError> {
    let version = |image: &PinnedImage| image.reference.tag()?.trim_end_matches("-trixie-slim").trim_end_matches("-aot").parse::<Version>().ok();
    let offered = pinned.iter().filter_map(|image| Some((version(image)?, image)));
    let admitted = offered.clone().filter(|(version, _)| stated.as_ref().is_none_or(|(_, range)| range.satisfies(version)));
    admitted.max_by_key(|(version, _)| rank(version)).ok_or_else(|| {
        let (path, range) = stated.unwrap_or_else(|| (String::new(), Range::any()));
        EcosystemError::Unsatisfied { path: PathBuf::from(path), tool, range: Box::new(range), offered: offered.map(|(version, _)| version).sorted().collect() }
    })
}

// --- [MANIFESTS]

pub(crate) fn closure<N: Ord, V, Next: IntoIterator<Item = N>>(start: impl IntoIterator<Item = N>, read: impl Fn(&N) -> V, next: impl Fn(&V) -> Next) -> BTreeMap<N, V> {
    let mut pending = start.into_iter().collect::<Vec<_>>();
    let mut reached = BTreeMap::new();
    while let Some(node) = pending.pop() {
        if let Entry::Vacant(place) = reached.entry(node) {
            let value = read(place.key());
            pending.extend(next(place.insert(value)));
        }
    }
    reached
}

#[expect(clippy::expect_used, reason = "Each language states fixed patterns")]
fn patterns<const ROLES: usize>(named: [(FileRole, Vec<&'static str>); ROLES]) -> Vec<(FileRole, GlobMatcher)> {
    let glob = |names: Vec<&str>| GlobBuilder::new(&format!("**/{{{}}}", names.iter().format(","))).case_insensitive(true).literal_separator(true).build();
    named.map(|(role, names)| (role, glob(names).expect("pattern of file names").compile_matcher())).into()
}

fn uncontested<T>(folder: &Path, found: impl IntoIterator<Item = (&'static str, T)>) -> Result<Option<T>, EcosystemError> {
    let only = found.into_iter().at_most_one();
    let only = only.map_err(|several| EcosystemError::Contested { folder: folder.to_owned(), lockfiles: several.map(|(lockfile, _)| lockfile).collect() })?;
    Ok(only.map(|(_, marker)| marker))
}

fn text<'files>(path: &str, files: &'files BTreeMap<String, Vec<u8>>) -> Result<&'files str, EcosystemError> {
    let bytes = files.get(path).map_or_default(Vec::as_slice);
    str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).map_err(EcosystemError::malformed(path))
}

fn parse<'files, T, E: Into<Box<dyn Error + Send + Sync>>>(path: &str, files: &'files BTreeMap<String, Vec<u8>>, read: impl FnOnce(&'files str) -> Result<T, E>) -> Result<T, EcosystemError> {
    read(text(path, files)?).map_err(EcosystemError::malformed(path))
}

fn table<T: DeserializeOwned>(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<T, EcosystemError> { parse(path, files, toml::from_str) }

fn json<'de, T: Deserialize<'de>>(bytes: &'de [u8]) -> Result<T, Box<dyn Error + Send + Sync>> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end()?;
    Ok(value)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::node::package_manager::PackageManager;
