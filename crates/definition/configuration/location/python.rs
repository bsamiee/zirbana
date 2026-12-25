use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Metadata;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use itertools::Itertools;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_with::{OneOrMany, serde_as};
use toml::Value;

use super::{GeneratedFile, Target, present};
use crate::errors::{ProjectError, refused, unread};

// --- [VALUES] --------------------------------------------------------------------------

const MARKER: &str = "__init__.py";
const RESOURCES: &str = "app_resources";

// --- [TYPES] ---------------------------------------------------------------------------

struct Source {
    import: PathBuf,
    folder: PathBuf,
}

impl From<PathBuf> for Source {
    fn from(folder: PathBuf) -> Self {
        let folder = folder.with_extension("");
        Self { import: folder.file_name().unwrap_or_default().into(), folder }
    }
}

#[serde_as]
#[derive(Deserialize)]
#[serde(bound = "T: DeserializeOwned")]
struct Listed<T>(#[serde_as(as = "OneOrMany<_>")] Vec<T>);

#[derive(Deserialize)]
struct PoetryPackage {
    include: PathBuf,
    #[serde(default)]
    from: PathBuf,
    #[serde(default)]
    to: PathBuf,
    format: Option<Listed<String>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ScikitPackages {
    Listed(Vec<PathBuf>),
    Placed(BTreeMap<PathBuf, PathBuf>),
}

struct Layout {
    modules: Vec<PathBuf>,
    sources: Vec<Source>,
}

impl Layout {
    fn searched(modules: Vec<PathBuf>, roots: impl IntoIterator<Item: Into<PathBuf>>) -> Self {
        Self { modules, sources: roots.into_iter().map(|root| Source { import: PathBuf::new(), folder: root.into() }).collect() }
    }

    fn placed(packages: Vec<Source>, roots: impl IntoIterator<Item: Into<PathBuf>>) -> Self {
        let Self { modules, sources } = Self::searched(packages.iter().map(|package| package.import.clone()).collect(), roots);
        Self { modules, sources: iter::chain(sources, packages).collect() }
    }

    fn folders(&self, name: &Path) -> Vec<PathBuf> {
        let holding = self.sources.iter().filter_map(|Source { import, folder }| Some((import.components().count(), folder.join(name.strip_prefix(import).ok()?))));
        holding.max_set_by_key(|(depth, _)| *depth).into_iter().map(|(_, folder)| folder).collect()
    }
}

struct Pyproject {
    file: PathBuf,
    settings: Value,
}

impl Pyproject {
    fn get(&self, path: &str) -> Option<&Value> { path.split('.').try_fold(&self.settings, |held, key| held.get(key)) }

    fn read<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>, ProjectError> {
        self.get(path).cloned().map(Value::try_into).transpose().map_err(|error| refused(&self.file, format_args!("holds another form of `{path}`: {error}")))
    }

    fn list<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, ProjectError> { Ok(self.read(path)?.map_or_default(|Listed(items)| items)) }

    fn modules(&self, path: &str) -> Result<Vec<PathBuf>, ProjectError> { Ok(self.list::<String>(path)?.iter().map(|name| module(name)).collect()) }

    fn roots(&self, path: &str, conventional: &[&str]) -> Result<Vec<PathBuf>, ProjectError> {
        let stated = self.list(path)?;
        Ok(if stated.is_empty() { conventional.iter().map(PathBuf::from).collect() } else { stated })
    }

    fn backend(&self) -> Result<Option<String>, ProjectError> {
        let implied = |table: &str, backend: &str| self.get(table).map(|_| backend.to_owned());
        let stated = self.read("build-system.build-backend")?;
        Ok(stated.or_else(|| implied("build-system", "setuptools.build_meta")).or_else(|| implied("tool.uv.build-backend", "uv_build")))
    }

    fn published(&self) -> Result<Option<Vec<PathBuf>>, ProjectError> {
        let imports = |entries: Vec<String>| {
            let entries = entries.into_iter().map(|entry| {
                let (name, note) = entry.split_once(';').unwrap_or((entry.as_str(), ""));
                (name.trim().to_owned(), note.trim() == "private")
            });
            entries.filter(|(name, _)| !name.is_empty()).collect::<BTreeMap<_, _>>()
        };
        let (names, namespaces) = (self.read("project.import-names")?, self.list("project.import-namespaces")?);
        let stated = names.is_some() || !namespaces.is_empty();
        let (names, namespaces) = (imports(names.unwrap_or_default()), imports(namespaces));
        let shared = names.keys().filter(|name| namespaces.contains_key(*name)).collect::<Vec<_>>();
        shared.is_empty().ok_or_else(|| refused(&self.file, format_args!("names the same imports as packages and namespaces: {}", shared.iter().format(", "))))?;
        let ranked = iter::chain(names.iter().map(|(name, private)| ((private, false), name)), namespaces.iter().map(|(name, private)| ((private, true), name)));
        Ok(stated.then(|| outermost(ranked.min_set_by_key(|(rank, _)| *rank).into_iter().map(|(_, name)| module(name)))))
    }

    fn layout(&self, backend: Option<&str>, published: &[PathBuf]) -> Result<Layout, ProjectError> {
        const CONVENTIONAL: &[&str] = &["src", ""];
        Ok(match backend {
            Some("uv_build") => Layout::searched(self.modules("tool.uv.build-backend.module-name")?, self.roots("tool.uv.build-backend.module-root", &["src"])?),
            Some("hatchling.build") => {
                let packages = self.read::<Vec<PathBuf>>("tool.hatch.build.targets.wheel.packages")?.or(self.read("tool.hatch.build.packages")?);
                Layout::placed(packages.unwrap_or_default().into_iter().map(Source::from).collect(), ["", "src"])
            }
            Some("maturin") => {
                let extension = self.modules("tool.maturin.module-name")?;
                let around = extension.iter().filter_map(|module| module.parent()).filter(|package| !package.as_os_str().is_empty()).map(Path::to_owned).collect();
                let modules = [around, self.list("tool.maturin.python-packages")?, extension].into_iter().find(|modules| !modules.is_empty());
                Layout::searched(modules.unwrap_or_default(), self.roots("tool.maturin.python-source", CONVENTIONAL)?)
            }
            Some("poetry.core.masonry.api") => {
                let packages = self.list::<PoetryPackage>("tool.poetry.packages")?.into_iter();
                let built = packages.filter(|package| package.format.as_ref().is_none_or(|Listed(formats)| formats.iter().any(|format| format == "wheel")));
                let sources = built.map(|PoetryPackage { include, from, to, .. }| {
                    let package = include.iter().take_while(|part| !part.as_encoded_bytes().contains(&b'*')).collect::<PathBuf>().with_extension("");
                    Source { import: to.join(&package), folder: from.join(package) }
                });
                Layout::placed(sources.collect(), ["", "src"])
            }
            Some("scikit_build_core.build") => {
                let packages = self.read("tool.scikit-build.wheel.packages")?.map_or_default(|packages| match packages {
                    ScikitPackages::Listed(folders) => folders.into_iter().map(Source::from).collect(),
                    ScikitPackages::Placed(folders) => folders.into_iter().map(|(import, folder)| Source { import, folder }).collect(),
                });
                Layout::placed(packages, ["src", "python", ""])
            }
            Some("flit_core.buildapi") => Layout::searched(self.modules("tool.flit.module.name")?, ["", "src"]),
            Some("pdm.backend") => Layout::searched(Vec::new(), self.roots("tool.pdm.build.package-dir", CONVENTIONAL)?),
            Some("setuptools.build_meta" | "setuptools.build_meta:__legacy__") => {
                const PACKAGES: &str = "tool.setuptools.packages";
                let packages = self.get(PACKAGES);
                let modules = packages.filter(|packages| packages.is_array()).map(|_| self.modules(PACKAGES)).transpose()?.unwrap_or_default();
                let folders = self.read::<BTreeMap<String, PathBuf>>("tool.setuptools.package-dir")?.unwrap_or_default();
                let conventional: &[&str] = if packages.is_some() { &[""] } else { CONVENTIONAL };
                let roots = if folders.contains_key("") { Vec::new() } else { self.roots("tool.setuptools.packages.find.where", conventional)? };
                Layout { modules, ..Layout::placed(folders.into_iter().map(|(import, folder)| Source { import: module(&import), folder }).collect(), roots) }
            }
            Some(unknown) if unknown != "mesonpy" && published.len() != 1 =>
                return Err(refused(&self.file, format_args!("selects Python build backend `{unknown}`, for which package placement is unavailable"))),
            _ => Layout::searched(Vec::new(), CONVENTIONAL),
        })
    }

    fn packages(&self, backend: Option<&str>) -> Result<Vec<PathBuf>, ProjectError> {
        let unpackaged = self.read("tool.uv.package")? == Some(false) || self.read("tool.poetry.package-mode")? == Some(false);
        let published = self.published()?;
        let distribution = match self.read::<String>("project.name")?.or(self.read("tool.poetry.name")?) {
            _ if unpackaged || published.as_ref().is_some_and(Vec::is_empty) => return Ok(Vec::new()),
            Some(distribution) => distribution,
            None if backend.is_none() => return Ok(Vec::new()),
            None => return Err(refused(&self.file, "declares neither a project name nor a Poetry package name")),
        };
        let (published, spelled) = (published.unwrap_or_default(), spelled(&distribution));
        let layout = self.layout(backend, &published)?;
        let built = outermost(layout.modules.iter().cloned());
        let within = |names: &[PathBuf]| names.iter().filter(|name| built.iter().any(|package| name.starts_with(package))).cloned().collect::<Vec<_>>();
        let chosen = if built.is_empty() { published } else { [within(&published), within(&spelled)].into_iter().find(|names| !names.is_empty()).unwrap_or(built) };
        let several = || {
            let names = chosen.iter().map(|name| name.display()).format(", ");
            refused(&self.file, format_args!("declares several Python packages where the resources could go: {names}. List them in `project.import-names`, all but one marked `; private`"))
        };
        (chosen.len() < 2).ok_or_else(several)?;
        let names = if chosen.is_empty() { spelled } else { chosen };
        Ok(names.iter().flat_map(|name| layout.folders(name)).collect())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    Package,
    Module,
    Folder,
    Nothing,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(folder: &Path) -> Result<Option<GeneratedFile>, ProjectError> {
    let file = folder.join("pyproject.toml");
    let Some(text) = present(fs_err::tokio::read_to_string(&file).await).map_err(unread(&file))? else { return Ok(None) };
    let settings = toml::from_str(&text).map_err(|error| refused(&file, format_args!("holds no TOML: {error}")))?;
    let project = Pyproject { file, settings };
    let backend = project.backend()?;
    let packages = project.packages(backend.as_deref())?.into_iter().map(|package| folder.join(package)).collect::<Vec<_>>();
    let held = join_all(packages.iter().map(|package| held(package))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    let best = iter::zip(packages, held).min_set_by_key(|(_, held)| *held);
    let parent: &Path = match best.as_slice() {
        [] => folder,
        [(package, Held::Module), ..] if backend.is_none() => package.parent().unwrap_or(folder),
        [(package, Held::Module), ..] => return Err(taken(package.join(RESOURCES), &package.with_added_extension("py"))),
        [.., (package, Held::Nothing)] | [(package, _), ..] => package,
    };
    let (resources, module) = (parent.join(RESOURCES), parent.join(RESOURCES).with_extension("py"));
    match metadata(&module).await? {
        Some(found) if found.is_file() => Err(taken(resources, &module)),
        _ => Ok(Some(GeneratedFile { path: resources.join(MARKER), target: Target::Python })),
    }
}

async fn held(package: &Path) -> Result<Held, ProjectError> {
    let (marker, module) = (package.join(MARKER), package.with_added_extension("py"));
    let (marker, module, folder) = tokio::join!(metadata(&marker), metadata(&module), metadata(package));
    Ok(match (marker?, module?, folder?) {
        (Some(marker), ..) if marker.is_file() => Held::Package,
        (_, Some(module), _) if module.is_file() => Held::Module,
        (.., Some(folder)) if folder.is_dir() => Held::Folder,
        _ => Held::Nothing,
    })
}

async fn metadata(path: &Path) -> Result<Option<Metadata>, ProjectError> { present(fs_err::tokio::metadata(path).await).map_err(unread(path)) }

fn taken(target: PathBuf, module: &Path) -> ProjectError { ProjectError::Taken { target, holder: format!("the Python module `{}`", module.display()) } }

fn module(name: &str) -> PathBuf { name.split('.').collect() }

fn spelled(distribution: &str) -> Vec<PathBuf> {
    let normalized = distribution.to_lowercase();
    let spellings = [distribution.split('-').filter(|word| !word.is_empty()).join("_"), normalized.split(['-', '_', '.']).filter(|word| !word.is_empty()).join("_")];
    spellings.iter().unique().map(|name| module(name)).collect()
}

fn outermost(names: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let names = names.into_iter().collect::<BTreeSet<_>>();
    names.iter().filter(|name| !name.ancestors().skip(1).any(|parent| names.contains(parent))).cloned().collect()
}
