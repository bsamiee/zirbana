use core::iter;
use std::path::{Path, PathBuf};
use std::{collections::BTreeSet, fs::Metadata};

use itertools::Itertools;
use petgraph::algo::has_path_connecting;
use petgraph::graphmap::DiGraphMap;
use serde::{Deserialize, de::DeserializeOwned};
use tokio::task::spawn_blocking;
use toml::Value;
use zirbana_filesystem::existing;

use super::{Library, Reader, Target, Workspace, nearest};
use crate::errors::{ProjectError, inaccessible, refused};

// --- [VALUES] --------------------------------------------------------------------------

const MARKER: &str = "__init__.py";
const RESOURCES: &str = Target::Python.layout().folder;
const LIBRARY: &str = "zirbana";
const LOCKFILES: [&str; 2] = ["uv.lock", "poetry.lock"];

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

    fn packages(&self) -> Result<Vec<PathBuf>, ProjectError> {
        let configured = self.read::<Vec<PathBuf>>("tool.hatch.build.targets.wheel.packages")?.or(self.read("tool.hatch.build.packages")?).unwrap_or_default();
        let poetry = self.read::<Vec<Value>>("tool.poetry.packages")?.unwrap_or_default();
        let included = poetry.iter().filter_map(|item| {
            let format = item.get("format");
            let wheel = format.is_none_or(|value| value.as_str() == Some("wheel") || value.as_array().is_some_and(|formats| formats.iter().any(|name| name.as_str() == Some("wheel"))));
            let path = Path::new(item.get("from").and_then(Value::as_str).unwrap_or_default()).join(item.get("include")?.as_str()?);
            (wheel && !path.as_os_str().as_encoded_bytes().contains(&b'*')).then_some(path)
        });
        let module = self.read::<String>("project.name")?.or(self.read("tool.poetry.name")?).map(|name| distribution(&name).replace('-', "_"));
        let modules = match self.read::<Value>("tool.uv.build-backend.module-name")? {
            Some(Value::String(name)) => vec![name],
            Some(names) => names.try_into::<Vec<String>>().map_err(|error| refused(&self.file, format_args!("invalid `tool.uv.build-backend.module-name`: {error}")))?,
            None => module.into_iter().collect(),
        };
        let roots = self.read("tool.uv.build-backend.module-root")?.map_or_else(|| vec![PathBuf::from("src"), PathBuf::new()], |root| vec![root]);
        let named = modules.iter().cartesian_product(&roots).map(|(name, root)| root.join(name.split('.').collect::<PathBuf>()));
        Ok(configured.into_iter().chain(included).chain(named).collect())
    }

    fn library(&self, folder: &Path, root: &Path) -> Result<Library, ProjectError> {
        let requirements = folder.join("requirements.txt");
        let declared = self.read::<Vec<String>>("project.dependencies")?.map_or_else(
            || existing(fs_err::read_to_string(&requirements)).map_err(inaccessible(&requirements)).map(|text| text.map_or_default(|text| text.lines().map(str::to_owned).collect())),
            Ok,
        )?;
        let poetry = self.read::<Value>("tool.poetry.dependencies")?;
        let declared = declared.iter().filter_map(|requirement| certain_requirement(requirement)).chain(poetry.iter().flat_map(certain_dependencies));
        let lock = nearest(folder, root, &LOCKFILES)?.map(|(file, text)| toml::from_str::<Lock>(&text).map_err(|error| refused(&file, format_args!("holds no packages: {error}")))).transpose()?;
        let packages = lock.unwrap_or_default().package.into_iter().map(|Package { name, dependencies }| (distribution(&name), dependencies.as_ref().map_or_default(certain_dependencies)));
        let packages = packages.collect_vec();
        let edges = packages.iter().flat_map(|(package, dependencies)| dependencies.iter().map(move |dependency| (package.as_str(), dependency.as_str())));
        let graph: DiGraphMap<&str, ()> = DiGraphMap::from_edges(edges);
        let is_referenced = declared.collect_vec().iter().any(|name| has_path_connecting(&graph, name.as_str(), LIBRARY, None));
        Ok(if is_referenced { Library::Referenced } else { Library::Embedded })
    }

    fn resource_parent(&self, folder: &Path, installed: bool) -> Result<PathBuf, ProjectError> {
        let packages = self.packages()?.into_iter().map(|package| folder.join(package)).collect::<Vec<_>>();
        if let Some(package) = first_entry(&packages, "", Metadata::is_dir)? {
            return Ok(package.clone());
        }
        let source = folder.join("src");
        let (source_entries, project_entries) = (directory_entries(&source)?, directory_entries(folder)?);
        let [in_source, in_folder] = [&source_entries, &project_entries].map(|held| held.iter().any(|path| path.extension().is_some_and(|extension| extension == "py")));
        if !installed {
            return Ok(if in_source { source } else { folder.to_owned() });
        }
        let is_code = |path: &&PathBuf| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| !name.starts_with('.') && !matches!(name, "test" | "tests" | RESOURCES));
        let below = |held: &BTreeSet<PathBuf>| held.iter().filter(is_code).map(|child| directory_entries(child)).flatten_ok().collect::<Result<Vec<_>, _>>();
        let (inner, nested) = (below(&source_entries)?, below(&project_entries)?);
        let found = first_entry(iter::chain(&source_entries, &inner).chain(&project_entries).chain(&nested).filter(is_code), MARKER, Metadata::is_file)?;
        let planned = packages.first().filter(|_| !in_source && !in_folder);
        found.or(planned).cloned().ok_or_else(|| refused(&self.file, format_args!("installs no package for `{RESOURCES}`. Move its modules into one, or set `tool.uv.package = false`")))
    }
}

#[derive(Default, Deserialize)]
struct Lock {
    #[serde(default)]
    package: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    dependencies: Option<Value>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(workspace: &Workspace<'_>, folder: PathBuf) -> Result<Reader, ProjectError> {
    let (project, root) = (folder.clone(), workspace.root.clone());
    spawn_blocking(move || locate_in_folder(&project, &root)).await.map_err(|stopped| inaccessible(&folder)(stopped.into()))?
}

fn locate_in_folder(folder: &Path, root: &Path) -> Result<Reader, ProjectError> {
    let file = folder.join("pyproject.toml");
    let text = existing(fs_err::read_to_string(&file)).map_err(inaccessible(&file))?;
    let text = text.map_or_else(|| fs_err::read_dir(folder).map(|_| String::new()), Ok).map_err(inaccessible(folder))?;
    let settings = toml::from_str(&text).map_err(|error| refused(&file, format_args!("holds no TOML: {error}")))?;
    let project = Pyproject { file, settings };
    let installed = project.read("tool.uv.package")?.or(project.read("tool.poetry.package-mode")?).unwrap_or_else(|| project.settings.get("build-system").is_some());
    let parent = project.resource_parent(folder, installed)?;
    let listed = project.read::<Value>("tool.setuptools.packages")?.and_then(|held| held.try_into::<Vec<String>>().ok()).unwrap_or_default();
    let package = listed.iter().find(|name| parent.ends_with(name.replace('.', "/"))).or(listed.first());
    if let Some(package) = package.filter(|package| installed && !listed.contains(&format!("{package}.{RESOURCES}"))) {
        return Err(refused(&project.file, format_args!("lists the packages a build holds. Add `{package}.{RESOURCES}` to `tool.setuptools.packages`")));
    }
    let resources = parent.join(RESOURCES);
    let module = resources.with_extension("py");
    if exists_as(&module, Metadata::is_file)? {
        return Err(ProjectError::Taken { target: resources, holder: format!("the Python module `{}`", module.display()) });
    }
    Ok(Reader::within(&parent, Target::Python, project.library(folder, root)?))
}

fn distribution(name: &str) -> String { name.split(['-', '_', '.']).filter(|word| !word.is_empty()).join("-").to_lowercase() }

fn certain_requirement(requirement: &str) -> Option<String> {
    let name = requirement.trim_start().split(|character: char| !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))).next();
    name.filter(|name| !name.is_empty() && !requirement.contains(';')).map(distribution)
}

fn certain_dependencies(declared: &Value) -> Vec<String> {
    let is_certain = |terms: &Value| !terms.is_array() && ["marker", "markers", "optional", "platform", "python"].iter().all(|term| terms.get(*term).is_none());
    match declared {
        Value::Table(dependencies) => dependencies.iter().filter(|(_, terms)| is_certain(terms)).map(|(name, _)| distribution(name)).collect(),
        Value::Array(dependencies) => dependencies.iter().filter(|dependency| is_certain(dependency)).filter_map(|dependency| dependency.get("name")?.as_str().map(distribution)).collect(),
        Value::String(_) | Value::Integer(_) | Value::Float(_) | Value::Boolean(_) | Value::Datetime(_) => Vec::new(),
    }
}

fn exists_as(path: &Path, is: fn(&Metadata) -> bool) -> Result<bool, ProjectError> { Ok(existing(fs_err::metadata(path)).map_err(inaccessible(path))?.is_some_and(|held| is(&held))) }

fn first_entry<'path>(paths: impl IntoIterator<Item = &'path PathBuf>, name: &str, is: fn(&Metadata) -> bool) -> Result<Option<&'path PathBuf>, ProjectError> {
    paths.into_iter().map(|path| exists_as(&path.join(name), is).map(|held| held.then_some(path))).find_map(Result::transpose).transpose()
}

fn directory_entries(folder: &Path) -> Result<BTreeSet<PathBuf>, ProjectError> {
    let entries = existing(fs_err::read_dir(folder)).map_err(inaccessible(folder))?;
    entries.into_iter().flatten().map_ok(|entry| entry.path()).collect::<Result<_, _>>().map_err(inaccessible(folder))
}
