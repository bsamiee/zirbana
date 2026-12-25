use core::iter;
use std::collections::BTreeSet;
use std::fs::Metadata;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::de::DeserializeOwned;
use tokio::task::spawn_blocking;
use toml::Value;
use zirbana_filesystem::existing;

use super::{GeneratedFile, Target};
use crate::errors::{ProjectError, refused, unread};

// --- [VALUES] --------------------------------------------------------------------------

const MARKER: &str = "__init__.py";
const RESOURCES: &str = "app_resources";

// --- [TYPES] ---------------------------------------------------------------------------

struct Pyproject {
    file: PathBuf,
    settings: Value,
}

impl Pyproject {
    fn read<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>, ProjectError> {
        let held = path.split('.').try_fold(&self.settings, |held, key| held.get(key));
        held.cloned().map(Value::try_into).transpose().map_err(|error| refused(&self.file, format_args!("holds another form of `{path}`: {error}")))
    }

    fn is_installed(&self) -> Result<bool, ProjectError> { Ok(self.read("tool.uv.package")?.unwrap_or(self.read::<Value>("build-system")?.is_some())) }

    fn packages(&self) -> Result<Vec<PathBuf>, ProjectError> {
        let shipped = self.read::<Vec<PathBuf>>("tool.hatch.build.targets.wheel.packages")?.unwrap_or_default();
        let distribution = self.read::<String>("project.name")?.map(|name| name.split(['-', '_', '.']).filter(|word| !word.is_empty()).join("_").to_lowercase());
        let module = self.read::<Value>("tool.uv.build-backend.module-name")?.and_then(|name| name.as_str().map(str::to_owned)).or(distribution);
        let roots = self.read("tool.uv.build-backend.module-root")?.map_or_else(|| vec![PathBuf::from("src"), PathBuf::new()], |root| vec![root]);
        let named = module.iter().cartesian_product(&roots).map(|(name, root)| root.join(name.split('.').collect::<PathBuf>()));
        Ok(shipped.into_iter().chain(named).collect())
    }

    fn parent(&self, folder: &Path) -> Result<PathBuf, ProjectError> {
        let packages = self.packages()?.into_iter().map(|package| folder.join(package)).collect::<Vec<_>>();
        if let Some(package) = first(&packages, "", Metadata::is_dir)? {
            return Ok(package.clone());
        }
        let source = folder.join("src");
        let (sources, around) = (entries(&source)?, entries(folder)?);
        let [in_source, in_folder] = [&sources, &around].map(|held| held.iter().any(|path| path.extension().is_some_and(|extension| extension == "py")));
        if !self.is_installed()? {
            return Ok(if in_source { source } else { folder.to_owned() });
        }
        let is_code = |path: &&PathBuf| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| !name.starts_with('.') && !matches!(name, "test" | "tests" | RESOURCES));
        let below = |held: &BTreeSet<PathBuf>| held.iter().filter(is_code).map(|child| entries(child)).flatten_ok().collect::<Result<Vec<_>, _>>();
        let (inner, nested) = (below(&sources)?, below(&around)?);
        let found = first(iter::chain(&sources, &inner).chain(&around).chain(&nested).filter(is_code), MARKER, Metadata::is_file)?;
        let planned = packages.first().filter(|_| !in_source && !in_folder);
        found.or(planned).cloned().ok_or_else(|| refused(&self.file, format_args!("installs no package for `{RESOURCES}`. Move its modules into one, or set `tool.uv.package = false`")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(folder: PathBuf) -> Result<Option<GeneratedFile>, ProjectError> {
    let project = folder.clone();
    spawn_blocking(move || place(&project)).await.map_err(|stopped| unread(&folder)(stopped.into()))?
}

fn place(folder: &Path) -> Result<Option<GeneratedFile>, ProjectError> {
    let file = folder.join("pyproject.toml");
    let text = existing(fs_err::read_to_string(&file)).map_err(unread(&file))?;
    if text.is_none() && !holds(folder, Metadata::is_dir)? {
        return Ok(None);
    }
    let settings = toml::from_str(&text.unwrap_or_default()).map_err(|error| refused(&file, format_args!("holds no TOML: {error}")))?;
    let project = Pyproject { file, settings };
    let parent = project.parent(folder)?;
    let listed = project.read::<Value>("tool.setuptools.packages")?.and_then(|held| held.try_into::<Vec<String>>().ok()).unwrap_or_default();
    let package = listed.iter().find(|name| parent.ends_with(name.replace('.', "/"))).or(listed.first());
    let is_shipped = !project.is_installed()? || listed.iter().any(|name| name.ends_with(RESOURCES));
    if let Some(package) = package.filter(|_| !is_shipped) {
        return Err(refused(&project.file, format_args!("lists the packages a build holds. Add `{package}.{RESOURCES}` to `tool.setuptools.packages`")));
    }
    let resources = parent.join(RESOURCES);
    let module = resources.with_extension("py");
    if holds(&module, Metadata::is_file)? {
        return Err(ProjectError::Taken { target: resources, holder: format!("the Python module `{}`", module.display()) });
    }
    Ok(Some(GeneratedFile { path: resources.join(MARKER), target: Target::Python }))
}

fn holds(path: &Path, is: fn(&Metadata) -> bool) -> Result<bool, ProjectError> { Ok(existing(fs_err::metadata(path)).map_err(unread(path))?.is_some_and(|held| is(&held))) }

fn first<'path>(paths: impl IntoIterator<Item = &'path PathBuf>, name: &str, is: fn(&Metadata) -> bool) -> Result<Option<&'path PathBuf>, ProjectError> {
    paths.into_iter().map(|path| holds(&path.join(name), is).map(|held| held.then_some(path))).find_map(Result::transpose).transpose()
}

fn entries(folder: &Path) -> Result<BTreeSet<PathBuf>, ProjectError> {
    let entries = existing(fs_err::read_dir(folder)).map_err(unread(folder))?;
    entries.into_iter().flatten().map_ok(|entry| entry.path()).collect::<Result<_, _>>().map_err(unread(folder))
}
