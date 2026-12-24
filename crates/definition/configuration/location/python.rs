use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_with::{OneOrMany, serde_as};
use toml::{Table, Value};

use crate::errors::{ProjectError, refused, unread};

// --- [VALUES] --------------------------------------------------------------------------

const MARKER: &str = "__init__.py";
const RESOURCES: &str = "app_resources";

// --- [TYPES] ---------------------------------------------------------------------------

struct Pyproject<'folder> {
    folder: &'folder Path,
    file: PathBuf,
    settings: Table,
}

impl Pyproject<'_> {
    fn read<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>, ProjectError> {
        let mut keys = path.split('.');
        let first = keys.next().and_then(|key| self.settings.get(key));
        let found = keys.fold(first, |held, key| held.and_then(|held| held.get(key)));
        found.cloned().map(Value::try_into).transpose().map_err(|error| refused(&self.file, format_args!("holds another form of `{path}`: {error}")))
    }

    fn names(&self, path: &str) -> Result<Option<Vec<String>>, ProjectError> { Ok(self.read::<Names>(path)?.map(|Names(names)| names)) }

    fn only<T: AsRef<Path>>(&self, mut names: Vec<T>) -> Result<Option<T>, ProjectError> {
        let several = || refused(&self.file, format_args!("declares several Python packages where the resources could go: {}", names.iter().map(|name| name.as_ref().display()).format(", ")));
        (names.len() < 2).ok_or_else(several)?;
        Ok(names.pop())
    }
}

#[serde_as]
#[derive(Deserialize)]
struct Names(#[serde_as(as = "OneOrMany<_>")] Vec<String>);

#[derive(Deserialize)]
struct PoetryPackage {
    format: Option<Names>,
    include: PathBuf,
    #[serde(default)]
    from: PathBuf,
}

struct Imports {
    distribution: String,
    names: Vec<String>,
    lowered: String,
}

impl Imports {
    fn name(&self) -> &str { self.names.first().unwrap_or(&self.lowered) }
}

struct Places {
    tried: Vec<PathBuf>,
    otherwise: PathBuf,
}

impl From<PathBuf> for Places {
    fn from(otherwise: PathBuf) -> Self { Self { tried: Vec::new(), otherwise } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(folder: &Path) -> Result<Option<PathBuf>, ProjectError> {
    let file = folder.join("pyproject.toml");
    let text = match fs_err::tokio::read_to_string(&file).await {
        Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(None),
        text => text.map_err(unread(&file))?,
    };
    let settings = text.parse().map_err(|error| refused(&file, format_args!("holds no TOML: {error}")))?;
    let project = Pyproject { folder, file, settings };
    let (named, namespaces) = (project.names("project.import-names")?, project.names("project.import-namespaces")?);
    if project.read("tool.uv.package")? == Some(false) || named.as_ref().is_some_and(Vec::is_empty) && namespaces.as_ref().is_none_or(Vec::is_empty) {
        return generated(folder, false).await.map(Some);
    }
    let distribution =
        project.read::<String>("project.name")?.or(project.read("tool.poetry.name")?).ok_or_else(|| refused(&project.file, "declares neither a project name nor a Poetry package name"))?;
    let (named, namespaces) = (exposures(named), exposures(namespaces));
    let shared = named.keys().filter(|name| namespaces.contains_key(*name)).collect::<Vec<_>>();
    shared.is_empty().ok_or_else(|| refused(&project.file, format_args!("names the same imports as packages and namespaces: {}", shared.iter().format(", "))))?;
    let public = |names: &BTreeMap<String, bool>| names.values().any(|&private| !private);
    let spread = if named.is_empty() { !namespaces.is_empty() } else { !public(&named) && public(&namespaces) };
    let published = if spread { namespaces } else { named };
    let hides = public(&published);
    let imports = Imports {
        distribution: distribution.clone(),
        names: outermost(published.into_iter().filter(|&(_, private)| !(hides && private)).map(|(name, _)| name)),
        lowered: joined(&joined(&distribution.to_lowercase(), |character| matches!(character, '-' | '_' | '.')), separates),
    };
    let spread = spread || project.read("tool.uv.build-backend.namespace")?.unwrap_or(false);
    let backend = project.read::<String>("build-system.build-backend")?;
    let Some(Places { tried, otherwise }) = places(&project, backend.as_deref().unwrap_or("uv_build"), &imports)? else { return generated(folder, false).await.map(Some) };

    let marked = |package: &Path| if spread { package.to_owned() } else { package.join(MARKER) };
    let candidates = tried.iter().chain(tried.first().map(|_| &otherwise));
    for package in candidates {
        if fs_err::tokio::metadata(marked(package)).await.is_ok_and(|found| if spread { found.is_dir() } else { found.is_file() }) {
            return generated(package, true).await.map(Some);
        }
    }
    for package in &tried {
        let module = package.with_added_extension("py");
        (!is_file(&module).await?).ok_or_else(|| shadowed(package, &module))?;
    }
    generated(&otherwise, true).await.map(Some)
}

fn places(project: &Pyproject<'_>, backend: &str, imports: &Imports) -> Result<Option<Places>, ProjectError> {
    let (folder, source) = (project.folder, project.folder.join("src"));
    let path = |name: &str| name.split('.').collect::<PathBuf>();
    let single = || project.only(imports.names.iter().collect());
    let conventional = || single().map(|_| Places { tried: vec![source.join(path(imports.name()))], otherwise: folder.join(path(imports.name())) });
    let stated = |packages: Option<Vec<PathBuf>>| project.only(packages.unwrap_or_default()).map(|package| package.map(|package| Places::from(folder.join(package))));
    let found = match backend {
        "hatchling.build" => {
            let listed = project.read::<Vec<PathBuf>>("tool.hatch.build.targets.wheel.packages")?.or(project.read("tool.hatch.build.packages")?).unwrap_or_default();
            let (same, other): (Vec<_>, Vec<_>) = listed.into_iter().partition(|package| imports.names.len() < 2 && package.ends_with(path(imports.name())));
            match stated(Some(if same.is_empty() { other } else { same }))? {
                Some(package) => package,
                None => {
                    let spelled = joined(&imports.distribution, separates);
                    let names = single()?.map_or_else(|| vec![spelled, imports.lowered.clone()], |import| vec![import.clone()]);
                    let mut tried = names.iter().flat_map(|name| [folder.join(path(name)), source.join(path(name))]).collect::<Vec<_>>();
                    let otherwise = tried.pop().unwrap_or(source);
                    Places { tried, otherwise }
                }
            }
        }
        "maturin" => {
            let module = project.read::<String>("tool.maturin.module-name")?;
            let import = match module.as_deref() {
                Some(module) => module.rsplit_once('.').map_or(module, |(parent, _)| parent).to_owned(),
                None => single()?.cloned().unwrap_or_else(|| imports.distribution.replace('-', "_")),
            };
            folder.join(project.read::<PathBuf>("tool.maturin.python-source")?.unwrap_or_default()).join(path(&import)).into()
        }
        "poetry.core.masonry.api" => {
            let packages = project.read::<Vec<PoetryPackage>>("tool.poetry.packages")?.unwrap_or_default();
            let wheels = packages.into_iter().filter(|package| package.format.as_ref().is_none_or(|Names(formats)| formats.iter().any(|format| format == "wheel")));
            match project.only(wheels.map(|package| package.from.join(package.include)).collect())? {
                Some(module) if module.extension().is_some_and(|extension| extension == "py") => return Ok(None),
                Some(package) => folder.join(package).into(),
                None => conventional()?,
            }
        }
        "scikit_build_core.build" => match stated(project.read("tool.scikit-build.wheel.packages")?)? {
            Some(package) => package,
            None => conventional()?,
        },
        "mesonpy" => conventional()?,
        "flit_core.buildapi" => {
            let module = project.read::<String>("tool.flit.module.name")?;
            module.is_none().then(single).transpose()?;
            let module = path(module.as_deref().unwrap_or_else(|| imports.name()));
            Places { tried: vec![folder.join(&module)], otherwise: source.join(module) }
        }
        "pdm.backend" => match project.read::<PathBuf>("tool.pdm.build.package-dir")? {
            Some(root) => single().map(|_| folder.join(root).join(path(imports.name())))?.into(),
            None => conventional()?,
        },
        "setuptools.build_meta" | "setuptools.build_meta:__legacy__" => setuptools(project, imports, conventional)?,
        unknown if unknown != "uv_build" && imports.names.len() != 1 =>
            return Err(refused(&project.file, format_args!("selects Python build backend `{unknown}`, for which package placement is unavailable"))),
        _ => {
            let (names, root) = (project.names("tool.uv.build-backend.module-name")?, project.read::<PathBuf>("tool.uv.build-backend.module-root")?);
            match (names, root, project.read("tool.uv.build-backend.namespace")?.unwrap_or(false)) {
                (None, None, false) => conventional()?,
                (names, root, _) => {
                    let module = project.only(outermost(names.unwrap_or_default()))?;
                    module.is_none().then(single).transpose()?;
                    folder.join(root.unwrap_or_else(|| "src".into())).join(path(module.as_deref().unwrap_or_else(|| imports.name()))).into()
                }
            }
        }
    };
    Ok(Some(found))
}

fn setuptools(project: &Pyproject<'_>, imports: &Imports, conventional: impl FnOnce() -> Result<Places, ProjectError>) -> Result<Places, ProjectError> {
    let folder = project.folder;
    let path = |name: &str| name.split('.').collect::<PathBuf>();
    let directories = project.read::<BTreeMap<String, PathBuf>>("tool.setuptools.package-dir")?.unwrap_or_default();
    let roots = project.read::<Vec<PathBuf>>("tool.setuptools.packages.find.where")?;
    let packages = if roots.is_some() { None } else { project.read::<Value>("tool.setuptools.packages")?.and_then(|packages| packages.try_into::<Vec<String>>().ok()) };
    let stated = match (&packages, imports.names.as_slice()) {
        (Some(packages), names) if names.len() > 1 || names.is_empty() && !packages.contains(&imports.lowered) => project.only(outermost(packages.iter().cloned()))?,
        _ => None,
    };
    stated.is_none().then(|| project.only(imports.names.iter().collect())).transpose()?;
    let name = stated.as_deref().unwrap_or_else(|| imports.name());
    let directory = directories.iter().filter_map(|(prefix, directory)| {
        let rest = if prefix.is_empty() { name } else { name.strip_prefix(prefix.as_str()).filter(|rest| rest.is_empty() || rest.starts_with('.'))?.trim_start_matches('.') };
        Some((prefix.len(), folder.join(directory).join(path(rest))))
    });
    let mut found = roots.into_iter().flatten().map(|root| folder.join(root).join(path(name))).collect::<Vec<_>>();
    match (directory.max_by_key(|(length, _)| *length), found.first().cloned()) {
        (Some((_, directory)), _) => Ok(directory.into()),
        (None, Some(first)) => {
            found.truncate(if found.len() == 1 { 0 } else { found.len() });
            Ok(Places { tried: found, otherwise: first })
        }
        (None, None) if packages.is_some() || project.read::<Value>("tool.setuptools.packages.find")?.is_some() => Ok(folder.join(path(name)).into()),
        (None, None) => conventional(),
    }
}

fn separates(character: char) -> bool { !(character.is_alphanumeric() || matches!(character, '_' | '.')) }

fn joined(words: &str, separates: fn(char) -> bool) -> String { words.split(separates).filter(|part| !part.is_empty()).join("_") }

fn exposures(names: Option<Vec<String>>) -> BTreeMap<String, bool> {
    let entries = names.into_iter().flatten().map(|entry| {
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

async fn generated(package: &Path, nested: bool) -> Result<PathBuf, ProjectError> {
    let resources = package.join(RESOURCES);
    let (module, sibling) = (package.with_added_extension("py"), resources.with_extension("py"));
    let hidden = nested && is_file(&module).await? && !is_file(&package.join(MARKER)).await?;
    match (hidden, is_file(&sibling).await?) {
        (true, _) => Err(shadowed(package, &module)),
        (false, true) => Err(shadowed(package, &sibling)),
        (false, false) => Ok(resources.join(MARKER)),
    }
}

async fn is_file(path: &Path) -> Result<bool, ProjectError> {
    match fs_err::tokio::metadata(path).await {
        Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(false),
        found => found.map(|found| found.is_file()).map_err(unread(path)),
    }
}
