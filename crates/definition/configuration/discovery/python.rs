use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use petgraph::graphmap::DiGraphMap;
use petgraph::visit::{Dfs, Walker};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::task::spawn_blocking;
use toml::Value;
use zirbana_filesystem::existing;

use super::{Workspace, nearest};
use crate::access::Library;
use crate::errors::{ProjectError, inaccessible, refused};
use crate::python::LAYOUT;
use crate::reader::{Language, Reader};

// --- [VALUES] --------------------------------------------------------------------------

const LIBRARY: &str = "zirbana";
const MARKER: &str = "__init__.py";
const REQUIREMENTS: &str = "requirements.txt";
const LOCKFILES: [&str; 4] = ["uv.lock", "poetry.lock", "pylock.toml", REQUIREMENTS];

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! tables {
    ($($name:ident { $($(#[$attribute:meta])* $field:ident: $type:ty),+ })+) => {$(
        #[derive(Default, Deserialize)]
        #[serde(default, rename_all = "kebab-case")]
        struct $name {
            $($(#[$attribute])* $field: $type,)+
        }
    )+};
}

tables! {
    Pyproject { build_system: Option<IgnoredAny>, project: Metadata, tool: Tool }
    Metadata { name: Option<String>, dependencies: Vec<String> }
    Tool { hatch: Hatch, poetry: Option<Poetry>, setuptools: Setuptools, uv: Uv }
    Hatch { build: HatchBuild }
    HatchBuild { packages: Option<Vec<PathBuf>>, targets: BTreeMap<String, HatchBuild> }
    Poetry { name: Option<String>, package_mode: Option<bool>, packages: Vec<PoetryPackage>, dependencies: Dependencies }
    PoetryPackage { include: PathBuf, from: PathBuf, format: Option<Value> }
    Setuptools { packages: Option<Value> }
    Uv { package: Option<bool>, build_backend: UvBuildBackend }
    UvBuildBackend { #[serde(rename = "module-name")] name: Option<Value>, #[serde(rename = "module-root")] root: Option<PathBuf> }
    Lock { package: Vec<Package>, packages: Dependencies }
    Package { name: String, dependencies: Dependencies }
}

impl Pyproject {
    fn package_setting(&self) -> Option<&'static str> {
        let (is_package, setting) = match (self.tool.uv.package, &self.tool.poetry) {
            (None, Some(poetry)) => (poetry.package_mode.unwrap_or(true), "tool.poetry.package-mode"),
            (stated, _) => (stated.unwrap_or(self.build_system.is_some()), "tool.uv.package"),
        };
        is_package.then_some(setting)
    }

    fn packages(&self) -> Vec<PathBuf> {
        let Tool { hatch, poetry, uv, .. } = &self.tool;
        let wheel = hatch.build.targets.get("wheel").and_then(|wheel| wheel.packages.as_ref());
        let configured = wheel.or(hatch.build.packages.as_ref()).into_iter().flatten().cloned();
        let included = poetry.iter().flat_map(|poetry| &poetry.packages).filter(|package| package.is_in_wheels()).map(|package| package.from.join(&package.include));
        let named = self.project.name.as_ref().or(poetry.as_ref().and_then(|poetry| poetry.name.as_ref())).map(|name| distribution(name).replace('-', "_"));
        let modules = uv.build_backend.name.as_ref().map_or_else(|| named.as_deref().into_iter().collect(), texts);
        let roots = uv.build_backend.root.clone().map_or_else(|| vec![PathBuf::from("src"), PathBuf::new()], |root| vec![root]);
        let built = modules.iter().cartesian_product(&roots).map(|(name, root)| root.join(name.split('.').collect::<PathBuf>()));
        configured.chain(included).chain(built).collect()
    }
}

impl PoetryPackage {
    fn is_in_wheels(&self) -> bool {
        let is_plain = !self.include.as_os_str().as_encoded_bytes().contains(&b'*');
        is_plain && self.format.as_ref().is_none_or(|formats| texts(formats).contains(&"wheel"))
    }
}

#[derive(Default, Deserialize)]
#[serde(from = "Value")]
struct Dependencies {
    certain: Vec<String>,
}

impl From<Value> for Dependencies {
    fn from(stated: Value) -> Self {
        let certain = match &stated {
            Value::Table(dependencies) => dependencies.iter().filter(|(_, terms)| is_certain(terms)).map(|(name, _)| distribution(name)).collect(),
            Value::Array(dependencies) => dependencies.iter().filter(|dependency| is_certain(dependency)).filter_map(|dependency| dependency.get("name")?.as_str().map(distribution)).collect(),
            Value::String(_) | Value::Integer(_) | Value::Float(_) | Value::Boolean(_) | Value::Datetime(_) => Vec::new(),
        };
        Self { certain }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(workspace: &Workspace<'_>, folder: &Path, has_clients: bool) -> Result<Reader, ProjectError> {
    let (project, root) = (folder.to_owned(), workspace.root.clone());
    spawn_blocking(move || locate_in_folder(&project, &root, has_clients)).await.map_err(|stopped| inaccessible(folder)(stopped.into()))?
}

fn locate_in_folder(folder: &Path, root: &Path, has_clients: bool) -> Result<Reader, ProjectError> {
    let file = &folder.join("pyproject.toml");
    let text = existing(fs_err::read_to_string(file)).map_err(inaccessible(file))?;
    let text = text.map_or_else(|| fs_err::read_dir(folder).map(|_| String::new()), Ok).map_err(inaccessible(folder))?;
    let project = &decode::<Pyproject>(file, &text)?;
    let parent = module_folder(file, folder, project)?;
    let listed = project.tool.setuptools.packages.iter().filter(|_| project.package_setting().is_some()).flat_map(texts).collect_vec();
    let package = listed.iter().find(|name| parent.ends_with(name.replace('.', "/"))).or(listed.first());
    let written = iter::chain([LAYOUT.folder.to_owned()], has_clients.then(|| format!("{}.clients", LAYOUT.folder)));
    let mut unlisted = written.filter_map(|resources| Some(format!("{}.{resources}", package?))).filter(|resources| !listed.contains(&resources.as_str()));
    unlisted.next().map_or(Ok(()), |resources| Err(refused(file, format_args!("lists the packages a build holds. Add `{resources}` to `tool.setuptools.packages`"))))?;
    let resources = parent.join(LAYOUT.folder);
    let module = resources.with_extension("py");
    if exists_as(&module, fs::Metadata::is_file)? {
        return Err(ProjectError::Taken { target: resources, holder: format!("the Python module `{}`", module.display()) });
    }
    let features = distributions(project, folder, root)?;
    let library = if features.contains(LIBRARY) { Library::Referenced } else { Library::Embedded };
    Ok(Reader { features, ..Reader::within(&parent, Language::Python, library) })
}

fn decode<T: DeserializeOwned>(file: &Path, text: &str) -> Result<T, ProjectError> {
    let document = toml::Deserializer::parse(text).map_err(|error| refused(file, format_args!("holds no TOML: {error}")))?;
    serde_path_to_error::deserialize(document).map_err(|error| refused(file, format_args!("holds another form of `{}`: {}", error.path(), error.inner().message())))
}

fn module_folder(file: &Path, folder: &Path, project: &Pyproject) -> Result<PathBuf, ProjectError> {
    let packages = project.packages().into_iter().map(|package| folder.join(package)).collect_vec();
    if let Some(package) = first_entry(&packages, "", fs::Metadata::is_dir)? {
        return Ok(package.clone());
    }
    let source = folder.join("src");
    let (in_source, in_folder) = (directory_entries(&source)?, directory_entries(folder)?);
    let [has_source_scripts, has_scripts] = [&in_source, &in_folder].map(|entries| entries.iter().any(|path| path.extension().is_some_and(|extension| extension == "py")));
    let Some(setting) = project.package_setting() else { return Ok(if has_source_scripts { source } else { folder.to_owned() }) };
    let is_code = |path: &&PathBuf| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| !name.starts_with('.') && !["test", "tests", LAYOUT.folder].contains(&name));
    let below = |entries: &BTreeSet<PathBuf>| entries.iter().filter(is_code).map(|child| directory_entries(child)).flatten_ok().collect::<Result<Vec<_>, _>>();
    let (below_source, below_folder) = (below(&in_source)?, below(&in_folder)?);
    let candidates = iter::chain(&in_source, &below_source).chain(&in_folder).chain(&below_folder).filter(is_code);
    let package = first_entry(candidates, MARKER, fs::Metadata::is_file)?.or(packages.first().filter(|_| !has_source_scripts && !has_scripts));
    package.cloned().ok_or_else(|| refused(file, format_args!("installs no package for `{}`. Move its modules into one, or set `{setting} = false`", LAYOUT.folder)))
}

fn distributions(project: &Pyproject, folder: &Path, root: &Path) -> Result<BTreeSet<String>, ProjectError> {
    let (lock, pinned) = match nearest(folder, root, &LOCKFILES)? {
        Some((file, text)) if file.ends_with(REQUIREMENTS) => (Lock::default(), text),
        Some((file, text)) => (decode::<Lock>(&file, &text)?, String::new()),
        None => (Lock::default(), String::new()),
    };
    let stated = project.project.dependencies.iter().map(String::as_str).chain(pinned.lines()).filter_map(certain_requirement);
    let declared = iter::chain(stated, project.tool.poetry.iter().flat_map(|poetry| &poetry.dependencies.certain).cloned()).collect_vec();
    let packages = lock.package.iter().map(|package| (distribution(&package.name), &package.dependencies.certain)).collect_vec();
    let edges = packages.iter().flat_map(|(package, dependencies)| dependencies.iter().map(move |dependency| (package.as_str(), dependency.as_str())));
    let graph: DiGraphMap<&str, ()> = DiGraphMap::from_edges(edges);
    let brought = declared.iter().flat_map(|name| Dfs::new(&graph, name.as_str()).iter(&graph).map(str::to_owned).collect_vec());
    Ok(brought.chain(lock.packages.certain.iter().cloned()).collect())
}

// --- [DEPENDENCIES]

fn texts(value: &Value) -> Vec<&str> { value.as_array().map_or_else(|| value.as_str().into_iter().collect(), |items| items.iter().filter_map(Value::as_str).collect()) }

fn is_certain(terms: &Value) -> bool {
    const CONDITIONS: [&str; 5] = ["marker", "markers", "optional", "platform", "python"];
    terms.as_array().map_or_else(|| CONDITIONS.iter().all(|condition| terms.get(condition).is_none()), |alternatives| alternatives.iter().any(is_certain))
}

fn distribution(name: &str) -> String { name.split(['-', '_', '.']).filter(|word| !word.is_empty()).join("-").to_lowercase() }

fn certain_requirement(requirement: &str) -> Option<String> {
    let name = requirement.trim_start().split(|character: char| !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))).next();
    name.filter(|name| !name.is_empty() && !requirement.contains(';')).map(distribution)
}

fn exists_as(path: &Path, is: fn(&fs::Metadata) -> bool) -> Result<bool, ProjectError> { Ok(existing(fs_err::metadata(path)).map_err(inaccessible(path))?.is_some_and(|metadata| is(&metadata))) }

fn first_entry<'path>(paths: impl IntoIterator<Item = &'path PathBuf>, name: &str, is: fn(&fs::Metadata) -> bool) -> Result<Option<&'path PathBuf>, ProjectError> {
    paths.into_iter().map(|path| exists_as(&path.join(name), is).map(|exists| exists.then_some(path))).find_map(Result::transpose).transpose()
}

fn directory_entries(folder: &Path) -> Result<BTreeSet<PathBuf>, ProjectError> {
    let entries = existing(fs_err::read_dir(folder)).map_err(inaccessible(folder))?;
    entries.into_iter().flatten().map_ok(|entry| entry.path()).collect::<Result<_, _>>().map_err(inaccessible(folder))
}
