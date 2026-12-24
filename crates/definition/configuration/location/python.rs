use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_with::{OneOrMany, serde_as};
use toml::{Table, Value};

use super::{GeneratedFile, Target, present};
use crate::errors::{ProjectError, refused, unread};

// --- [VALUES] --------------------------------------------------------------------------

const MARKER: &str = "__init__.py";
const RESOURCES: &str = "app_resources";
const UV: Layout = Layout { module: "tool.uv.build-backend.module-name", roots: "tool.uv.build-backend.module-root", .. };

// --- [TYPES] ---------------------------------------------------------------------------

struct Layout {
    packages: &'static [&'static str] = &[],
    module: &'static str = "",
    roots: &'static str = "",
    search: &'static [&'static str] = &["src", ""],
}

impl Layout {
    fn of(backend: Option<&str>) -> Option<Self> {
        Some(match backend {
            None => UV,
            Some("uv_build") => Self { search: &["src", "", "src"], ..UV },
            Some("hatchling.build") => Self { packages: &["tool.hatch.build.targets.wheel.packages", "tool.hatch.build.packages"], search: &["", "src"], .. },
            Some("maturin") => Self { module: "tool.maturin.module-name", roots: "tool.maturin.python-source", search: &[""], .. },
            Some("poetry.core.masonry.api") => Self { packages: &["tool.poetry.packages"], .. },
            Some("scikit_build_core.build") => Self { packages: &["tool.scikit-build.wheel.packages"], .. },
            Some("flit_core.buildapi") => Self { module: "tool.flit.module.name", search: &["", "src"], .. },
            Some("pdm.backend") => Self { roots: "tool.pdm.build.package-dir", .. },
            Some("setuptools.build_meta" | "setuptools.build_meta:__legacy__") => Self { roots: "tool.setuptools.packages.find.where", .. },
            Some("mesonpy") => Self { .. },
            Some(_) => return None,
        })
    }
}

struct Pyproject {
    file: PathBuf,
    settings: Table,
}

impl Pyproject {
    fn read<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>, ProjectError> {
        let mut keys = path.split('.');
        let first = keys.next().and_then(|key| self.settings.get(key));
        let found = keys.fold(first, |held, key| held.and_then(|held| held.get(key)));
        found.cloned().map(Value::try_into).transpose().map_err(|error| refused(&self.file, format_args!("holds another form of `{path}`: {error}")))
    }

    fn list<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, ProjectError> { Ok(self.read::<Listed<T>>(path)?.map_or_default(|Listed(items)| items)) }

    fn only<T: AsRef<Path>>(&self, mut names: Vec<T>) -> Result<Option<T>, ProjectError> {
        let several = || refused(&self.file, format_args!("declares several Python packages where the resources could go: {}", names.iter().map(|name| name.as_ref().display()).format(", ")));
        (names.len() < 2).ok_or_else(several)?;
        Ok(names.pop())
    }
}

#[serde_as]
#[derive(Deserialize)]
#[serde(bound = "T: DeserializeOwned")]
struct Listed<T>(#[serde_as(as = "OneOrMany<_>")] Vec<T>);

#[derive(Deserialize)]
#[serde(untagged)]
enum Package {
    Folder(PathBuf),
    Included {
        format: Option<Listed<String>>,
        include: PathBuf,
        #[serde(default)]
        from: PathBuf,
    },
}

impl Package {
    fn folder(self) -> Option<PathBuf> {
        match self {
            Self::Folder(folder) => Some(folder),
            Self::Included { format: Some(Listed(formats)), .. } if formats.iter().all(|format| format != "wheel") => None,
            Self::Included { include, from, .. } => Some(from.join(include)),
        }
    }
}

struct Imports {
    distribution: String,
    names: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(folder: &Path) -> Result<Option<GeneratedFile>, ProjectError> {
    let file = folder.join("pyproject.toml");
    let Some(text) = present(fs_err::tokio::read_to_string(&file).await).map_err(unread(&file))? else { return Ok(None) };
    let settings = text.parse().map_err(|error| refused(&file, format_args!("holds no TOML: {error}")))?;
    let project = Pyproject { file, settings };
    let (named, namespaces) = (project.read::<Listed<String>>("project.import-names")?, project.list("project.import-namespaces")?);
    if project.read("tool.uv.package")? == Some(false) || namespaces.is_empty() && named.as_ref().is_some_and(|Listed(named)| named.is_empty()) {
        return generated(folder, false).await;
    }
    let distribution =
        project.read::<String>("project.name")?.or(project.read("tool.poetry.name")?).ok_or_else(|| refused(&project.file, "declares neither a project name nor a Poetry package name"))?;
    let (named, namespaces) = (exposures(named.map_or_default(|Listed(named)| named)), exposures(namespaces));
    let shared = named.keys().filter(|name| namespaces.contains_key(*name)).collect::<Vec<_>>();
    shared.is_empty().ok_or_else(|| refused(&project.file, format_args!("names the same imports as packages and namespaces: {}", shared.iter().format(", "))))?;
    let public = |names: &BTreeMap<String, bool>| names.values().any(|&private| !private);
    let scattered = if named.is_empty() { !namespaces.is_empty() } else { !public(&named) && public(&namespaces) };
    let published = if scattered { namespaces } else { named };
    let hides = public(&published);
    let imports = outermost(published.into_iter().filter(|&(_, private)| !(hides && private)).map(|(name, _)| name));
    let spread = scattered || project.read("tool.uv.build-backend.namespace")?.unwrap_or(false);

    let (candidates, otherwise) = candidates(&project, &Imports { distribution, names: imports })?;
    let candidates = candidates.into_iter().map(|package| folder.join(package)).collect::<Vec<_>>();
    if otherwise.extension().is_some_and(|extension| extension == "py") {
        return generated(folder, false).await;
    }
    for package in &candidates {
        let found = if spread { fs_err::tokio::metadata(package).await.is_ok_and(|found| found.is_dir()) } else { is_file(&package.join(MARKER)).await? };
        if found {
            return generated(package, true).await;
        }
    }
    for package in &candidates {
        let module = package.with_added_extension("py");
        (!is_file(&module).await?).ok_or_else(|| shadowed(package, &module))?;
    }
    generated(&folder.join(otherwise), true).await
}

fn candidates(project: &Pyproject, imports: &Imports) -> Result<(Vec<PathBuf>, PathBuf), ProjectError> {
    let configured = project.read::<Table>("tool.uv.build-backend")?.map(|_| "uv_build".to_owned());
    let backend = project.read::<String>("build-system.build-backend")?.or(configured);
    let setuptools = backend.as_deref().is_some_and(|backend| backend.starts_with("setuptools."));
    let unknown = || refused(&project.file, format_args!("selects Python build backend `{}`, for which package placement is unavailable", backend.as_deref().unwrap_or_default()));
    let layout = Layout::of(backend.as_deref()).or_else(|| (imports.names.len() == 1).then_some(UV)).ok_or_else(unknown)?;

    let spellings = spelled(imports);
    let packages = layout.packages.iter().map(|path| project.list::<Package>(path)).find(|found| found.as_ref().is_ok_and(|found| !found.is_empty()) || found.is_err()).transpose()?;
    let packages = packages.into_iter().flatten().filter_map(Package::folder);
    let (same, other): (Vec<_>, Vec<_>) = packages.partition(|package| imports.names.len() < 2 && spellings.iter().any(|name| package.ends_with(path(name))));
    if let Some(package) = project.only(if same.is_empty() { other } else { same })? {
        return Ok((Vec::new(), package));
    }

    let listed = project.read::<Value>("tool.setuptools.packages")?.filter(|_| setuptools);
    let modules = match listed.clone().and_then(|listed| listed.try_into::<Vec<String>>().ok()) {
        Some(listed) if imports.names.len() > 1 || imports.names.is_empty() && !listed.contains(&lowered(&imports.distribution)) => outermost(listed),
        _ => outermost(project.list(layout.module)?),
    };
    let module = project.only(modules)?.map(|module| if backend.as_deref() == Some("maturin") { module.rsplit_once('.').map_or(module.clone(), |(parent, _)| parent.to_owned()) } else { module });
    let names = match module {
        Some(module) => vec![module],
        None => project.only(imports.names.clone())?.map_or(spellings, |name| vec![name]),
    };
    let directories = project.read::<BTreeMap<String, PathBuf>>("tool.setuptools.package-dir")?.filter(|_| setuptools).unwrap_or_default();
    let mapped = |name: &String| {
        let below = directories.iter().filter_map(|(prefix, directory)| Some((prefix.len(), directory.join(path(within(name, prefix)?)))));
        below.max_by_key(|(length, _)| *length).map(|(_, package)| package)
    };
    if let Some(package) = names.last().and_then(mapped) {
        return Ok((Vec::new(), package));
    }
    let stated = project.list::<PathBuf>(layout.roots)?;
    let conventional = || if listed.is_some() { &[""] } else { layout.search }.iter().map(PathBuf::from).collect::<Vec<_>>();
    let (roots, created) = if stated.is_empty() { (conventional(), conventional().pop()) } else { (stated.clone(), stated.into_iter().next()) };
    let otherwise = created.unwrap_or_default().join(names.last().map_or_default(|name| path(name)));
    let candidates = names.iter().cartesian_product(&roots).map(|(name, root)| root.join(path(name))).collect::<Vec<_>>();
    Ok((if candidates.len() == 1 { Vec::new() } else { candidates }, otherwise))
}

fn within<'name>(name: &'name str, prefix: &str) -> Option<&'name str> {
    let rest = name.strip_prefix(prefix)?;
    if prefix.is_empty() || rest.is_empty() { Some(rest) } else { rest.strip_prefix('.') }
}

fn path(name: &str) -> PathBuf { name.split('.').filter(|part| !part.is_empty()).collect() }

fn spelled(imports: &Imports) -> Vec<String> {
    let own = || [joined(&imports.distribution, |character| !(character.is_alphanumeric() || matches!(character, '_' | '.'))), lowered(&imports.distribution)];
    if imports.names.is_empty() { own().into_iter().unique().collect() } else { imports.names.clone() }
}

fn lowered(distribution: &str) -> String { joined(&distribution.to_lowercase(), |character| !character.is_alphanumeric()) }

fn joined(words: &str, separates: fn(char) -> bool) -> String { words.split(separates).filter(|part| !part.is_empty()).join("_") }

fn exposures(names: Vec<String>) -> BTreeMap<String, bool> {
    let entries = names.into_iter().map(|entry| {
        let (name, marker) = entry.split_once(';').unwrap_or((entry.as_str(), ""));
        (name.trim().to_owned(), marker.trim() == "private")
    });
    entries.filter(|(name, _)| !name.is_empty()).collect()
}

fn outermost(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let names = names.into_iter().collect::<BTreeSet<_>>();
    names.iter().filter(|name| !name.match_indices('.').any(|(index, _)| name.get(..index).is_some_and(|parent| names.contains(parent)))).cloned().collect()
}

fn shadowed(package: &Path, module: &Path) -> ProjectError { ProjectError::Taken { target: package.join(RESOURCES), holder: format!("the Python module `{}`", module.display()) } }

async fn generated(package: &Path, nested: bool) -> Result<Option<GeneratedFile>, ProjectError> {
    let resources = package.join(RESOURCES);
    let (module, sibling) = (package.with_added_extension("py"), resources.with_extension("py"));
    let hidden = nested && is_file(&module).await? && !is_file(&package.join(MARKER)).await?;
    match (hidden, is_file(&sibling).await?) {
        (true, _) => Err(shadowed(package, &module)),
        (false, true) => Err(shadowed(package, &sibling)),
        (false, false) => Ok(Some(GeneratedFile { path: resources.join(MARKER), target: Target::Python })),
    }
}

async fn is_file(path: &Path) -> Result<bool, ProjectError> { Ok(present(fs_err::tokio::metadata(path).await).map_err(unread(path))?.is_some_and(|found| found.is_file())) }
