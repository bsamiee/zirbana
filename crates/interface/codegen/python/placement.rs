use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::CodegenError;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const CONFIG: &str = "pyproject.toml";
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
    tool: Tool,
}

#[derive(Deserialize)]
struct Project {
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct System {
    #[serde(rename = "build-backend")]
    backend: Backend,
}

#[derive(Default, Deserialize)]
enum Backend {
    #[serde(rename = "hatchling.build")]
    Hatchling,
    #[serde(rename = "maturin")]
    Maturin,
    #[default]
    #[serde(other)]
    Uv,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tool {
    uv: Uv,
    hatch: Hatch,
    maturin: Maturin,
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
    let refused = |source: toml::de::Error| CodegenError::Pyproject { config: folder.join(CONFIG), source: Box::new(source) };
    let Pyproject { project: Project { name }, system: System { backend }, tool } = toml::from_str(config).map_err(refused)?;
    let Tool { uv: Uv { backend: Modules { name: stated, root } }, hatch: Hatch { build }, maturin } = tool;
    let listed = build.targets.wheel.packages.unwrap_or(build.packages).into_iter().next();
    let joined = |words: &str, split: fn(char) -> bool| words.split(split).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("_");
    let lowered = joined(&name.to_lowercase(), |character| matches!(character, '-' | '_' | '.'));
    let spelled = |words: &str| joined(words, |character| !(character.is_alphanumeric() || matches!(character, '_' | '.')));
    let (raw, normal, source) = (spelled(&name), spelled(&lowered), folder.join("src"));
    let (tried, otherwise) = match (backend, listed, stated, root) {
        (Backend::Hatchling, Some(package), _, _) => (Vec::new(), folder.join(package)),
        (Backend::Hatchling, None, _, _) => (vec![folder.join(&raw), source.join(raw), folder.join(&normal)], source.join(normal)),
        (Backend::Maturin, _, _, _) => {
            let module = maturin.module_name.map_or_else(|| name.replace('-', "_"), |module| module.split('.').take(1).collect());
            (Vec::new(), maturin.python_source.map_or_else(|| folder.to_path_buf(), |python| folder.join(python)).join(module))
        }
        (Backend::Uv, _, None, None) => (vec![source.join(&lowered)], folder.join(lowered)),
        (Backend::Uv, _, stated, root) => {
            let module = stated.map_or_else(|| PathBuf::from(lowered), |module| module.split('.').collect());
            (Vec::new(), folder.join(root.as_deref().unwrap_or("src")).join(module))
        }
    };
    Ok(Packages { tried, otherwise })
}
