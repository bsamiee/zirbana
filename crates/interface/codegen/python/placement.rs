use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::error::CodegenError;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const PYPROJECT: &str = "pyproject.toml";
const MARKER: &str = "__init__.py";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Packages {
    tried: Vec<PathBuf>,
    otherwise: PathBuf,
}

impl Packages {
    pub fn markers(&self) -> impl Iterator<Item = PathBuf> { self.tried.iter().map(|package| package.join(MARKER)) }

    #[must_use]
    pub fn path(self, held: &BTreeSet<PathBuf>) -> PathBuf {
        let Self { tried, otherwise } = self;
        let package = tried.into_iter().find(|package| held.contains(&package.join(MARKER))).unwrap_or(otherwise);
        package.join("zirbana").join(MARKER)
    }
}

#[derive(Deserialize)]
struct Pyproject {
    project: Project,
    #[serde(rename = "build-system", default)]
    system: System,
    #[serde(default)]
    tool: toml::Table,
}

#[derive(Deserialize)]
struct Project {
    name: String,
    #[serde(rename = "import-names")]
    import_names: Option<Vec<String>>,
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
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Modules {
    #[serde(rename = "module-name")]
    name: Option<String>,
    #[serde(rename = "module-root")]
    root: Option<String>,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn packages(folder: &Path, config: &str) -> Result<Packages, CodegenError> {
    fn settings<T: DeserializeOwned + Default>(tool: &mut toml::Table, key: &str) -> Result<T, toml::de::Error> {
        tool.remove(key).map(toml::Value::try_into).transpose().map(Option::unwrap_or_default)
    }

    let refused = |source: toml::de::Error| CodegenError::Pyproject { config: folder.join(PYPROJECT), source: Box::new(source) };
    let Pyproject { project: Project { name, import_names }, system: System { backend }, mut tool } = toml::from_str(config).map_err(refused)?;
    let joined = |words: &str, split: fn(char) -> bool| words.split(split).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("_");
    let lowered = joined(&name.to_lowercase(), |character| matches!(character, '-' | '_' | '.'));
    let spelled = |words: &str| joined(words, |character| !(character.is_alphanumeric() || matches!(character, '_' | '.')));
    let (raw, normal, source) = (spelled(&name), spelled(&lowered), folder.join("src"));
    let chosen = |names: Vec<String>| match names.as_slice() {
        [] => Ok(None),
        [name] => Ok(Some(name.clone())),
        _ => Err(CodegenError::PythonPackages { config: folder.join(PYPROJECT), packages: names }),
    };
    let top_level = |names: Vec<String>| {
        let names = names.into_iter().collect::<BTreeSet<_>>();
        names.iter().filter(|name| {
            !name.match_indices('.').any(|(index, _)| names.contains(&name[..index]))
        }).cloned().collect::<Vec<_>>()
    };
    let imports = import_names.into_iter().flatten().map(|name| name.split_once(';').map_or(name.as_str(), |(name, _)| name).trim().to_owned())
        .filter(|name| !name.is_empty()).collect::<Vec<_>>();
    let imports = top_level(imports);
    let import = imports.first().filter(|_| imports.len() == 1).map(String::as_str);
    let unique = || (imports.len() <= 1).then_some(()).ok_or_else(|| CodegenError::PythonPackages { config: folder.join(PYPROJECT), packages: imports.clone() });
    let import_path = |name: &str| name.split('.').collect::<PathBuf>();
    let import_name = import.unwrap_or(&lowered);
    let backend = match backend {
        Some(Backend::Supported(builder)) => builder,
        Some(Backend::Unknown(backend)) => return Err(CodegenError::PythonBackend { config: folder.join(PYPROJECT), backend }),
        None => Builder::Uv,
    };
    let flat_or_source = || (vec![source.join(import_path(import_name))], folder.join(import_path(import_name)));
    let (tried, otherwise) = match backend {
        Builder::Hatchling => {
            let Hatch { build } = settings(&mut tool, "hatch").map_err(refused)?;
            let candidates = build.targets.wheel.packages.unwrap_or(build.packages);
            let matches = |candidate: &String| Path::new(candidate).ends_with(import_path(import_name));
            let (same, different): (Vec<_>, Vec<_>) = candidates.into_iter().partition(matches);
            let listed = chosen(if same.is_empty() { different } else { same })?;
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
            let maturin: Maturin = settings(&mut tool, "maturin").map_err(refused)?;
            maturin.module_name.is_none().then(unique).transpose()?;
            let default = name.replace('-', "_");
            let module = maturin.module_name.as_deref().or(import).unwrap_or(&default).split('.').next().unwrap_or_default();
            (Vec::new(), maturin.python_source.map_or_else(|| folder.to_path_buf(), |python| folder.join(python)).join(module))
        }
        Builder::Uv => match settings(&mut tool, "uv").map_err(refused)? {
            Uv { backend: Modules { name: None, root: None } } => {
                unique()?;
                flat_or_source()
            }
            Uv { backend: Modules { name, root } } => {
                name.is_none().then(unique).transpose()?;
                (Vec::new(), folder.join(root.as_deref().unwrap_or("src")).join(import_path(name.as_deref().unwrap_or(import_name))))
            }
        },
        Builder::Flit => {
            let flit: Flit = settings(&mut tool, "flit").map_err(refused)?;
            flit.module.name.is_none().then(unique).transpose()?;
            let module = import_path(flit.module.name.as_deref().unwrap_or(import_name));
            (vec![folder.join(&module)], source.join(module))
        }
        Builder::Pdm => {
            unique()?;
            let Pdm { build: PdmBuild { package_dir } } = settings(&mut tool, "pdm").map_err(refused)?;
            package_dir.map_or_else(flat_or_source, |root| (Vec::new(), folder.join(root).join(import_path(import_name))))
        }
        Builder::Setuptools => {
            let Setuptools { package_dir, packages } = settings(&mut tool, "setuptools").map_err(refused)?;
            let stated = match (&packages, import) {
                (Some(PackageSelection::Named(packages)), None) => {
                    let exact = packages.iter().find(|name| name.as_str() == import_name);
                    exact.cloned().map_or_else(|| chosen(top_level(packages.clone())), |name| Ok(Some(name)))?
                }
                (Some(PackageSelection::Named(_) | PackageSelection::Discovered { .. }) | None, _) => None,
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
                    Some((prefix.len(), folder.join(path).join(import_path(rest))))
                })
                .max_by_key(|(length, _)| *length);
            match (root, packages.as_ref()) {
                (Some((_, root)), _) => (Vec::new(), root),
                (None, Some(PackageSelection::Discovered { find })) => (find.roots.iter().map(|root| folder.join(root).join(import_path(name))).collect(), folder.join(import_path(name))),
                (None, Some(PackageSelection::Named(_))) => (Vec::new(), folder.join(import_path(name))),
                (None, None) => flat_or_source(),
            }
        }
    };
    Ok(Packages { tried, otherwise })
}
