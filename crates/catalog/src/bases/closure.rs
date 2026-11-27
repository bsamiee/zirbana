use core::ops::ControlFlow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, NormalizeError, Path, PathBuf};

use nodejs_semver::{Range, Version};

use super::dotnet::Roll;
use super::{Base, Crate, Dotnet, Package, dotnet, node, python, rust};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closure {
    pub root: String,
    pub files: BTreeSet<String>,
    pub manifests: BTreeSet<String>,
    pub sources: BTreeSet<String>,
    pub stubs: BTreeSet<String>,
    pub images: Images,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Images {
    pub version: [u64; 3],
    pub build: &'static str,
    pub run: &'static str,
    pub manager: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation<'snapshot> {
    pub image: &'static str,
    pub files: BTreeMap<&'snapshot str, &'snapshot [u8]>,
    pub workdir: String,
    pub command: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ClosureError {
    #[error("no {lockfile} sits at or above {folder}")]
    Unlocked { folder: String, lockfile: &'static str },
    #[error("{folder} is no member of the workspace at `{root}`")]
    Unlisted { folder: String, root: String },
    #[error("{path} names a path outside the repository")]
    Escapes { path: String, source: NormalizeError },
    #[error("{path} is no lockfile pnpm writes")]
    Yaml { path: String, source: Box<serde_saphyr::Error> },
    #[error("{path} is no TOML its tool reads")]
    Toml { path: String, source: toml::de::Error },
    #[error("{path} is no JSON its tool reads")]
    Json { path: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{path} is no `global.json` .NET reads")]
    Global { path: String, source: jsonc_parser::errors::ParseError },
    #[error("{pattern} of {path} is no member pattern Cargo reads")]
    Pattern { path: String, pattern: String, source: glob::PatternError },
    #[error("{path} states Node {range}, which no image the catalog pins holds")]
    Unpinned { path: String, range: Range },
    #[error("{path} states SDK {version} under `rollForward` {roll}, which no SDK the catalog pins satisfies")]
    Unrolled { path: String, version: Version, roll: Roll },
}

pub async fn closure<E>(base: &Base, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ClosureError> {
    match base {
        Base::Node(Package { folder, build: _, cache: _, env: _ }) => Ok(node::read(folder, snapshot)?),
        Base::Rust(Crate { folder, bin: _, build: _, cache: _, env: _ }) => Ok(rust::read(folder, snapshot)?),
        Base::Python(Package { folder, build: _, cache: _, env: _ }) => python::read(folder, snapshot, run).await,
        Base::Dotnet(Dotnet { project, build: _, cache: _, env: _ }) => dotnet::read(project, snapshot, run).await,
    }
}

pub(super) fn joined(from: &str, relative: &str) -> Result<String, ClosureError> {
    let path = Path::new(from).join(relative).components().filter(|part| *part != Component::CurDir).collect::<PathBuf>();
    let normal = path.normalize_lexically().map_err(|source| ClosureError::Escapes { path: path.display().to_string(), source })?;
    Ok(normal.display().to_string())
}

pub(super) fn inside(folder: &str, name: &str) -> String { Path::new(folder).join(name).display().to_string() }

pub(super) fn nearest(folder: &str, file: &str, snapshot: &BTreeMap<String, Vec<u8>>) -> String {
    let found = Path::new(folder)
        .ancestors()
        .try_fold(Path::new(""), |root, above| if snapshot.contains_key(&inside(&above.display().to_string(), file)) { ControlFlow::Break(above) } else { ControlFlow::Continue(root) });
    found.into_value().display().to_string()
}

pub(super) fn rooted(folder: &str, lockfile: &'static str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<(String, String), ClosureError> {
    let folder = joined("", folder)?;
    let root = nearest(&folder, lockfile, snapshot);
    snapshot.contains_key(&inside(&root, lockfile)).then_some(()).ok_or_else(|| ClosureError::Unlocked { folder: folder.clone(), lockfile })?;
    Ok((root, folder))
}

pub(super) fn present(root: &str, names: &[&str], snapshot: &BTreeMap<String, Vec<u8>>) -> BTreeSet<String> {
    let held = |path: &String| snapshot.contains_key(path) || snapshot.keys().any(|key| Path::new(key).starts_with(path) && key != path);
    names.iter().map(|name| inside(root, name)).filter(held).collect()
}

pub(super) fn reached(start: String, edges: &BTreeMap<String, BTreeSet<String>>) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut next = vec![start];
    while let Some(folder) = next.pop() {
        next.extend(edges.get(&folder).into_iter().flatten().filter(|target| !reached.contains(*target)).cloned());
        reached.insert(folder);
    }
    reached
}

pub(super) fn within(path: &str, root: &str) -> String { Path::new(path).components().skip(Path::new(root).components().count()).collect::<PathBuf>().display().to_string() }
