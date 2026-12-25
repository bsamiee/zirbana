use std::collections::{BTreeMap, BTreeSet};
use std::fs::Metadata;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_with::{OneOrMany, serde_as};
use tokio::task::spawn_blocking;
use toml::Value;
use zirbana_filesystem::existing;

use super::{GeneratedFile, Target};
use crate::errors::{ProjectError, refused, unread};

// --- [VALUES] --------------------------------------------------------------------------

const LISTED: &str = "tool.setuptools.packages";
const MARKER: &str = "__init__.py";
const RESOURCES: &str = "app_resources";

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Deserialize)]
struct Names(#[serde_as(as = "OneOrMany<_>")] Vec<String>);

#[derive(Deserialize)]
struct PoetryPackage {
    include: PathBuf,
    #[serde(default)]
    from: PathBuf,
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

    fn names(&self, path: &str) -> Result<Vec<String>, ProjectError> {
        match self.get(path) {
            None | Some(Value::Table(_)) => Ok(Vec::new()),
            Some(_) => Ok(self.read(path)?.map_or_default(|Names(names)| names)),
        }
    }

    fn is_installed(&self) -> Result<bool, ProjectError> {
        let built = self.read("tool.uv.package")?.unwrap_or_else(|| self.get("build-system").is_some());
        Ok(built && self.read("tool.poetry.package-mode")? != Some(false))
    }

    fn packages(&self) -> Result<Vec<PathBuf>, ProjectError> {
        let mapped = self.read::<BTreeMap<String, PathBuf>>("tool.setuptools.package-dir")?.unwrap_or_default();
        let mapped = mapped.into_iter().filter(|(name, _)| !name.is_empty()).map(|(_, folder)| folder);
        let shipped = self.read::<Vec<PathBuf>>("tool.hatch.build.targets.wheel.packages")?.or(self.read("tool.hatch.build.packages")?);
        let included = self.read::<Vec<PoetryPackage>>("tool.poetry.packages")?.unwrap_or_default().into_iter();
        let included = included.map(|PoetryPackage { include, from }| from.join(include.iter().take_while(|part| !part.as_encoded_bytes().contains(&b'*')).collect::<PathBuf>()));

        let public = self.names("project.import-names")?.into_iter().filter(|name| !name.contains(';')).collect();
        let found = self.names("tool.setuptools.packages.find.include")?.iter().map(|name| name.trim_end_matches(['*', '.']).to_owned()).filter(|name| !name.is_empty()).collect();
        let stated = [public, self.names("tool.uv.build-backend.module-name")?, self.names(LISTED)?, found, self.names("tool.flit.module.name")?].concat();
        let distribution = self.read::<String>("project.name")?.or(self.read("tool.poetry.name")?);
        let spelled = distribution.map(|name| name.split(['-', '_', '.']).filter(|word| !word.is_empty()).join("_").to_lowercase());
        let names = if stated.is_empty() { spelled.into_iter().collect() } else { stated };
        let roots = self.read("tool.uv.build-backend.module-root")?.map_or_else(|| vec![PathBuf::from("src"), PathBuf::new()], |root| vec![root]);
        let conventional = names.iter().filter(|name| !name.ends_with(RESOURCES)).cartesian_product(&roots).map(|(name, root)| root.join(name.split('.').collect::<PathBuf>()));
        Ok(mapped.chain(shipped.unwrap_or_default()).chain(included).chain(conventional).collect())
    }

    fn parent(&self, folder: &Path) -> Result<PathBuf, ProjectError> {
        let (installed, listed) = (self.is_installed()?, self.names(LISTED)?);
        let unlisted = listed.first().filter(|_| installed && !listed.iter().any(|name| name.ends_with(RESOURCES)));
        unlisted.map_or(Ok(()), |package| Err(refused(&self.file, format_args!("lists the packages a build holds. Add `{package}.{RESOURCES}` to `{LISTED}`"))))?;

        let source = folder.join("src");
        let packages = self.packages()?.into_iter().map(|package| Folder::read(folder.join(package))).collect::<Result<Vec<_>, _>>()?;
        let held = packages.iter().find(|package| package.is_package).or_else(|| packages.iter().find(|package| package.is_present));
        match (held, holds_modules(&source)?, holds_modules(folder)?) {
            (Some(package), ..) => Ok(package.path.clone()),
            (None, in_source, in_folder) if installed => {
                let planned = packages.into_iter().next().filter(|_| !in_source && !in_folder).map(|package| package.path);
                let found = [&source, folder].into_iter().map(|root| package_below(root, 1)).find_map(Result::transpose).transpose()?.or(planned);
                found.ok_or_else(|| refused(&self.file, format_args!("installs no package for `{RESOURCES}`. Move its modules into one, or set `tool.uv.package = false`")))
            }
            (None, true, _) => Ok(source),
            (None, false, _) => Ok(folder.to_owned()),
        }
    }
}

struct Folder {
    path: PathBuf,
    is_present: bool,
    is_package: bool,
}

impl Folder {
    fn read(path: PathBuf) -> Result<Self, ProjectError> {
        let (folder, marker) = (metadata(&path)?, metadata(&path.join(MARKER))?);
        Ok(Self { path, is_present: folder.is_some_and(|held| held.is_dir()), is_package: marker.is_some_and(|held| held.is_file()) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(folder: PathBuf) -> Result<Option<GeneratedFile>, ProjectError> {
    let project = folder.clone();
    spawn_blocking(move || place(&project)).await.map_err(|stopped| unread(&folder)(stopped.into()))?
}

fn place(folder: &Path) -> Result<Option<GeneratedFile>, ProjectError> {
    let file = folder.join("pyproject.toml");
    let text = match existing(fs_err::read_to_string(&file)).map_err(unread(&file))? {
        Some(text) => text,
        None if metadata(folder)?.is_some_and(|held| held.is_dir()) => String::new(),
        None => return Ok(None),
    };
    let settings = toml::from_str(&text).map_err(|error| refused(&file, format_args!("holds no TOML: {error}")))?;
    let resources = Pyproject { file, settings }.parent(folder)?.join(RESOURCES);
    let module = resources.with_extension("py");
    let taken = metadata(&module)?.is_some_and(|held| held.is_file()).then(|| ProjectError::Taken { target: resources.clone(), holder: format!("the Python module `{}`", module.display()) });
    taken.map_or(Ok(Some(GeneratedFile { path: resources.join(MARKER), target: Target::Python })), Err)
}

fn package_below(folder: &Path, depth: usize) -> Result<Option<PathBuf>, ProjectError> {
    let is_code = |path: &PathBuf| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| !name.starts_with('.') && !matches!(name, "test" | "tests" | RESOURCES));
    let folders = entries(folder)?.into_iter().filter(is_code).map(Folder::read).filter_ok(|child| child.is_present).collect::<Result<Vec<_>, _>>()?;
    match (folders.iter().find(|child| child.is_package), depth.checked_sub(1)) {
        (None, Some(depth)) => folders.iter().map(|child| package_below(&child.path, depth)).find_map(Result::transpose).transpose(),
        (package, _) => Ok(package.map(|package| package.path.clone())),
    }
}

fn holds_modules(folder: &Path) -> Result<bool, ProjectError> { Ok(entries(folder)?.iter().any(|path| path.extension().is_some_and(|extension| extension == "py"))) }

fn metadata(path: &Path) -> Result<Option<Metadata>, ProjectError> { existing(fs_err::metadata(path)).map_err(unread(path)) }

fn entries(folder: &Path) -> Result<BTreeSet<PathBuf>, ProjectError> {
    let entries = existing(fs_err::read_dir(folder)).map_err(unread(folder))?;
    entries.into_iter().flatten().map_ok(|entry| entry.path()).collect::<Result<_, _>>().map_err(unread(folder))
}
