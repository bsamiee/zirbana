use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_with::{OneOrMany, serde_as};
use toml::de::{DeTable, DeValue, ValueDeserializer};

use super::on;
use crate::application::ProjectError;

// --- [CONSTANTS] -----------------------------------------------------------------------

const PYPROJECT: &str = "pyproject.toml";
const MARKER: &str = "__init__.py";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Default, Deserialize)]
struct Project {
    #[serde(rename = "name")]
    distribution: Option<String>,
    #[serde(rename = "import-names")]
    import_names: Option<Vec<String>>,
    #[serde(rename = "import-namespaces")]
    import_namespaces: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct System {
    #[serde(rename = "build-backend")]
    backend: Option<Backend>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Backend {
    Supported(Builder),
    Unknown(String),
}

#[derive(Deserialize)]
enum Builder {
    #[serde(rename = "hatchling.build")]
    Hatchling,
    #[serde(rename = "maturin")]
    Maturin,
    #[serde(rename = "uv_build")]
    Uv,
    #[serde(rename = "flit_core.buildapi")]
    Flit,
    #[serde(rename = "pdm.backend")]
    Pdm,
    #[serde(rename = "poetry.core.masonry.api")]
    Poetry,
    #[serde(rename = "scikit_build_core.build")]
    ScikitBuild,
    #[serde(rename = "mesonpy")]
    Meson,
    #[serde(rename = "setuptools.build_meta", alias = "setuptools.build_meta:__legacy__")]
    Setuptools,
}

#[derive(Default, Deserialize)]
struct Flit {
    #[serde(default)]
    module: FlitModule,
}

#[derive(Default, Deserialize)]
struct FlitModule {
    name: Option<String>,
}

#[derive(Default, Deserialize)]
struct Pdm {
    #[serde(default)]
    build: PdmBuild,
}

#[derive(Default, Deserialize)]
struct PdmBuild {
    #[serde(rename = "package-dir")]
    package_dir: Option<PathBuf>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Setuptools {
    #[serde(rename = "package-dir")]
    package_dir: BTreeMap<String, PathBuf>,
    packages: Option<PackageSelection>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PackageSelection {
    Named(Vec<String>),
    Discovered { find: Discovery },
}

#[derive(Deserialize)]
struct Discovery {
    #[serde(rename = "where", default)]
    roots: Vec<PathBuf>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Uv {
    #[serde(rename = "build-backend")]
    backend: Modules,
    package: Option<bool>,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(default)]
struct Modules {
    #[serde(rename = "module-name")]
    #[serde_as(as = "Option<OneOrMany<_>>")]
    name: Option<Vec<String>>,
    #[serde(rename = "module-root")]
    root: Option<String>,
    namespace: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct Maturin {
    module_name: Option<String>,
    python_source: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Hatch {
    build: HatchBuild,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HatchBuild {
    packages: Vec<String>,
    targets: Targets,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Targets {
    wheel: Wheel,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Wheel {
    packages: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Poetry {
    name: Option<String>,
    packages: Vec<PoetryPackage>,
}

#[derive(Deserialize)]
#[serde_as]
struct PoetryPackage {
    #[serde_as(as = "Option<OneOrMany<_>>")]
    format: Option<Vec<String>>,
    include: PathBuf,
    from: Option<PathBuf>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn chosen<T: AsRef<Path>>(mut names: Vec<T>, folder: &Path) -> Result<Option<T>, ProjectError> {
    match names.len() {
        0 | 1 => Ok(names.pop()),
        _ => Err(ProjectError::PythonPackages { config: folder.join(PYPROJECT), packages: names.iter().map(|path| path.as_ref().display().to_string()).collect() }),
    }
}

pub(super) async fn locate(folder: &Path) -> Result<Option<PathBuf>, ProjectError> {
    let config = folder.join(PYPROJECT);
    match fs_err::tokio::read_to_string(&config).await {
        Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(source) => Err(ProjectError::Project { project: config, source }),
        Ok(text) => package(folder, &text).await.map(Some),
    }
}

async fn package(folder: &Path, config: &str) -> Result<PathBuf, ProjectError> {
    fn settings<T: DeserializeOwned + Default>(tool: &mut DeTable<'_>, key: &str, input: &str) -> Result<T, toml::de::Error> {
        tool.remove(key).map(|entry| T::deserialize(ValueDeserializer::from(entry))).transpose().map(Option::unwrap_or_default).map_err(|mut error| {
            error.set_input(Some(input));
            error
        })
    }

    let refused = |source: toml::de::Error| ProjectError::Pyproject { config: folder.join(PYPROJECT), source: Box::new(source) };
    let mut document = DeTable::parse(config).map_err(refused)?.into_inner();
    let Project { distribution, import_names, import_namespaces } = settings(&mut document, "project", config).map_err(refused)?;
    let System { backend } = settings(&mut document, "build-system", config).map_err(refused)?;
    let mut tool = match document.remove("tool") {
        Some(entry) if matches!(entry.get_ref(), DeValue::Table(_)) => match entry.into_inner() {
            DeValue::Table(table) => table,
            _ => DeTable::new(),
        },
        Some(entry) => {
            BTreeMap::<String, toml::Value>::deserialize(ValueDeserializer::from(entry)).map_err(|mut error| {
                error.set_input(Some(config));
                refused(error)
            })?;
            DeTable::new()
        }
        None => DeTable::new(),
    };
    let poetry: Poetry = settings(&mut tool, "poetry", config).map_err(refused)?;
    let uv: Uv = settings(&mut tool, "uv", config).map_err(refused)?;
    if uv.package == Some(false) || matches!((import_names.as_deref(), import_namespaces.as_deref()), (Some([]), None | Some([]))) {
        return generated(folder, false).await;
    }
    let project_name = distribution.or(poetry.name).ok_or_else(|| ProjectError::PythonProjectName { config: folder.join(PYPROJECT) })?;
    let joined = |words: &str, split: fn(char) -> bool| words.split(split).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("_");
    let lowered = joined(&project_name.to_lowercase(), |character| matches!(character, '-' | '_' | '.'));
    let spelled = |words: &str| joined(words, |character| !(character.is_alphanumeric() || matches!(character, '_' | '.')));
    let (raw, normal, source) = (spelled(&project_name), spelled(&lowered), folder.join("src"));
    let top_level = |names: Vec<String>| {
        let names = names.into_iter().collect::<BTreeSet<_>>();
        names.iter().filter(|name| !name.match_indices('.').any(|(index, _)| name.get(..index).is_some_and(|parent| names.contains(parent)))).cloned().collect::<Vec<_>>()
    };
    let import_table = |names: Option<Vec<String>>| {
        names
            .into_iter()
            .flatten()
            .map(|entry| {
                let (name, marker) = entry.split_once(';').unwrap_or((entry.as_str(), ""));
                (name.trim().to_owned(), marker.trim() == "private")
            })
            .filter(|(name, _)| !name.is_empty())
            .collect::<BTreeMap<_, _>>()
    };
    let (named, namespaces) = (import_table(import_names), import_table(import_namespaces));
    let overlap = named.keys().filter(|name| namespaces.contains_key(*name)).cloned().collect::<Vec<_>>();
    overlap.is_empty().then_some(()).ok_or_else(|| ProjectError::PythonImportOverlap { config: folder.join(PYPROJECT), imports: overlap })?;
    let published = |names: &BTreeMap<String, bool>| {
        let private = names.values().all(|&private| private);
        names.iter().filter(|&(_, &hidden)| private || !hidden).map(|(name, _)| name.clone()).collect::<Vec<_>>()
    };
    let has_public = |names: &BTreeMap<String, bool>| names.values().any(|&private| !private);
    let use_namespaces = if named.is_empty() { !namespaces.is_empty() } else { !has_public(&named) && has_public(&namespaces) };
    let namespace = use_namespaces || uv.backend.namespace;
    let imports = top_level(published(if use_namespaces { &namespaces } else { &named }));
    let import = imports.first().filter(|_| imports.len() == 1).map(String::as_str);
    let unique = || (imports.len() <= 1).then_some(()).ok_or_else(|| ProjectError::PythonPackages { config: folder.join(PYPROJECT), packages: imports.clone() });
    let import_path = |name: &str| name.split('.').collect::<PathBuf>();
    let import_name = import.unwrap_or(&lowered);
    let backend = match backend {
        Some(Backend::Supported(builder)) => builder,
        Some(Backend::Unknown(_)) if import.is_some() => Builder::Uv,
        Some(Backend::Unknown(backend)) => return Err(ProjectError::PythonBackend { config: folder.join(PYPROJECT), backend }),
        None => Builder::Uv,
    };
    let flat_or_source = || (vec![source.join(import_path(import_name))], folder.join(import_path(import_name)));
    let (tried, otherwise) = match backend {
        Builder::Hatchling => {
            let Hatch { build } = settings(&mut tool, "hatch", config).map_err(refused)?;
            let candidates = build.targets.wheel.packages.unwrap_or(build.packages);
            let (same, different): (Vec<_>, Vec<_>) = if imports.len() <= 1 {
                let target = import_path(import_name);
                candidates.into_iter().partition(|candidate| Path::new(candidate).ends_with(&target))
            } else {
                (Vec::new(), candidates)
            };
            let listed = chosen(if same.is_empty() { different } else { same }, folder)?;
            match (listed, import) {
                (Some(package), _) => (Vec::new(), folder.join(package)),
                (None, Some(import)) => (vec![folder.join(import_path(import))], source.join(import_path(import))),
                (None, None) => {
                    unique()?;
                    (vec![folder.join(&raw), source.join(raw), folder.join(&normal)], source.join(normal))
                }
            }
        }
        Builder::Maturin => {
            let maturin: Maturin = settings(&mut tool, "maturin", config).map_err(refused)?;
            maturin.module_name.is_none().then(unique).transpose()?;
            let default = project_name.replace('-', "_");
            let package = maturin.module_name.as_deref().map(|module| module.rsplit_once('.').map_or(module, |(parent, _)| parent)).or(import).unwrap_or(&default);
            (Vec::new(), maturin.python_source.map_or_else(|| folder.to_path_buf(), |python| folder.join(python)).join(import_path(package)))
        }
        Builder::Uv => match uv.backend {
            Modules { name: None, root: None, namespace: false } => {
                unique()?;
                flat_or_source()
            }
            Modules { name, root, .. } => {
                let configured = chosen(top_level(name.unwrap_or_default()), folder)?;
                configured.is_none().then(unique).transpose()?;
                (Vec::new(), folder.join(root.as_deref().unwrap_or("src")).join(import_path(configured.as_deref().unwrap_or(import_name))))
            }
        },
        Builder::Poetry => match chosen(
            poetry
                .packages
                .into_iter()
                .filter(|package| package.format.as_ref().is_none_or(|formats| formats.iter().any(|format| format == "wheel")))
                .map(|package| folder.join(package.from.unwrap_or_default()).join(package.include))
                .collect(),
            folder,
        )? {
            Some(package) if package.extension().is_some_and(|extension| extension == "py") => return generated(package.parent().unwrap_or(folder), false).await,
            Some(package) => (Vec::new(), package),
            None => {
                unique()?;
                flat_or_source()
            }
        },
        Builder::ScikitBuild => {
            let wheel = settings::<Targets>(&mut tool, "scikit-build", config).map_err(refused)?.wheel;
            match chosen(wheel.packages.unwrap_or_default(), folder)? {
                Some(package) => (Vec::new(), folder.join(package)),
                None => {
                    unique()?;
                    flat_or_source()
                }
            }
        }
        Builder::Meson => {
            unique()?;
            flat_or_source()
        }
        Builder::Flit => {
            let flit: Flit = settings(&mut tool, "flit", config).map_err(refused)?;
            flit.module.name.is_none().then(unique).transpose()?;
            let module = import_path(flit.module.name.as_deref().unwrap_or(import_name));
            (vec![folder.join(&module)], source.join(module))
        }
        Builder::Pdm => {
            unique()?;
            let Pdm { build: PdmBuild { package_dir } } = settings(&mut tool, "pdm", config).map_err(refused)?;
            package_dir.map_or_else(flat_or_source, |root| (Vec::new(), folder.join(root).join(import_path(import_name))))
        }
        Builder::Setuptools => {
            let Setuptools { package_dir, packages } = settings(&mut tool, "setuptools", config).map_err(refused)?;
            let stated = match (&packages, import, imports.len()) {
                (Some(PackageSelection::Named(packages)), None, 0) => {
                    let exact = packages.iter().find(|name| name.as_str() == import_name);
                    exact.cloned().map_or_else(|| chosen(top_level(packages.clone()), folder), |name| Ok(Some(name)))?
                }
                (Some(PackageSelection::Named(packages)), None, _) => chosen(top_level(packages.clone()), folder)?,
                _ => None,
            };
            stated.is_none().then(unique).transpose()?;
            let name = import.or(stated.as_deref()).unwrap_or(import_name);
            let root = package_dir
                .iter()
                .filter_map(|(prefix, path)| {
                    let rest = match prefix.as_str() {
                        "" => Some(name),
                        full if full == name => Some(""),
                        parent => name.strip_prefix(parent).and_then(|rest| rest.strip_prefix('.')),
                    }?;
                    let target = if rest.is_empty() { folder.join(path) } else { folder.join(path).join(import_path(rest)) };
                    Some((prefix.len(), target))
                })
                .max_by_key(|(length, _)| *length);
            match (root, packages.as_ref()) {
                (Some((_, root)), _) => (Vec::new(), root),
                (None, Some(PackageSelection::Discovered { find })) => {
                    let candidates = find.roots.iter().map(|directory| folder.join(directory).join(import_path(name))).collect::<Vec<_>>();
                    match candidates.first().cloned() {
                        None => (Vec::new(), folder.join(import_path(name))),
                        Some(first) if candidates.len() == 1 => (Vec::new(), first),
                        Some(first) => (candidates, first),
                    }
                }
                (None, Some(PackageSelection::Named(_))) => (Vec::new(), folder.join(import_path(name))),
                (None, None) => flat_or_source(),
            }
        }
    };
    let mut observed = None;
    for candidate in &tried {
        let marker = if namespace { candidate.clone() } else { candidate.join(MARKER) };
        if stat(&marker).await?.is_some_and(|found| if namespace { found.is_dir() } else { found.is_file() }) {
            observed = Some(candidate.clone());
            break;
        }
    }
    let observed = match observed {
        Some(found) => found,
        None if tried.is_empty() => otherwise,
        None => {
            let missing = if tried.contains(&otherwise) {
                true
            } else {
                let marker = if namespace { otherwise.clone() } else { otherwise.join(MARKER) };
                stat(&marker).await?.is_none_or(|found| if namespace { !found.is_dir() } else { !found.is_file() })
            };
            if missing {
                for candidate in &tried {
                    if let Some(shadow) = module_file(candidate)
                        && stat(&shadow).await?.is_some_and(|item| item.is_file())
                    {
                        return Err(ProjectError::PythonShadow { package: candidate.clone(), module: shadow });
                    }
                }
            }
            otherwise
        }
    };
    generated(&observed, true).await
}

fn module_file(package: &Path) -> Option<PathBuf> {
    package.file_name().map(|name| {
        let mut file = name.to_os_string();
        file.push(".py");
        package.with_file_name(file)
    })
}

async fn generated(package: &Path, nested: bool) -> Result<PathBuf, ProjectError> {
    let sibling = package.join("zirbana.py");
    let shadowed = match module_file(package).filter(|_| nested) {
        Some(shadow) if stat(&shadow).await?.is_some_and(|item| item.is_file()) && !stat(&package.join(MARKER)).await?.is_some_and(|item| item.is_file()) => Some(shadow),
        _ => stat(&sibling).await?.filter(std::fs::Metadata::is_file).map(|_| sibling),
    };
    match shadowed {
        Some(module) => Err(ProjectError::PythonShadow { package: package.to_owned(), module }),
        None => Ok(package.join("zirbana").join(MARKER)),
    }
}

async fn stat(path: &Path) -> Result<Option<std::fs::Metadata>, ProjectError> {
    match fs_err::tokio::metadata(path).await {
        Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        found => found.map(Some).map_err(on(path)),
    }
}
