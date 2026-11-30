use core::ops::Bound;
use core::str::Utf8Error;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, NormalizeError, Path, PathBuf};

use hmac_sha256::Hash;
use nodejs_semver::{Range, Version};
use zirbana_document::Refusal;

use super::dotnet::Roll;
use super::{Base, Crate, Dotnet, Package, dotnet, node, python, rust};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Pinned {
    #[display("devEngines.packageManager")]
    DevEngines,
    #[display("packageManager")]
    PackageManager,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Closure {
    pub root: String,
    pub files: BTreeSet<String>,
    pub manifests: BTreeSet<String>,
    pub sources: BTreeSet<String>,
    pub stubs: BTreeSet<String>,
    pub installed: bool,
    pub images: Images,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Images {
    pub build: &'static str,
    pub run: &'static str,
    pub manager: Option<Version>,
}

#[derive(Debug)]
pub struct Evaluation<'snapshot> {
    pub image: &'static str,
    pub files: BTreeMap<&'snapshot str, &'snapshot [u8]>,
    pub workdir: String,
    pub command: Vec<String>,
}

#[derive(Debug, derive_more::Display)]
pub enum Input {
    #[display("{}", _0.display())]
    File(PathBuf),
    #[display("`uv workspace list` of the workspace at `{}`", _0.display())]
    Members(PathBuf),
    #[display("`uv export --package {package}` of the workspace at `{}`", root.display())]
    Export { package: String, root: PathBuf },
    #[display("the restore graph of {}", _0.display())]
    Graph(PathBuf),
    #[display("`msbuild -preprocess` of the projects under `{}`", _0.display())]
    Preprocessed(PathBuf),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ClosureError {
    #[error("no {lockfile} sits at or above {}", folder.display())]
    Unlocked { folder: PathBuf, lockfile: &'static str },
    #[error("{} is no member of the workspace at `{}`", folder.display(), root.display())]
    Unlisted { folder: PathBuf, root: PathBuf },
    #[error("{} names a path outside the repository", path.display())]
    Escapes { path: PathBuf },
    #[error("{} is no lockfile pnpm writes", path.display())]
    Yaml { path: PathBuf, source: Box<serde_saphyr::Error> },
    #[error("{input} is no TOML its tool reads")]
    Toml { input: Input, source: Box<toml::de::Error> },
    #[error("{input} is no JSON its tool reads")]
    Json { input: Input, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{input} is no UTF-8 text")]
    Text { input: Input, source: Utf8Error },
    #[error("{} holds a target name the engine refuses", path.display())]
    Named { path: PathBuf, source: Box<Refusal> },
    #[error("{} is no `global.json` .NET reads", path.display())]
    Global { path: PathBuf, source: jsonc_parser::errors::ParseError },
    #[error("{} states `rollForward` {roll} with no SDK version", path.display())]
    Unversioned { path: PathBuf, roll: Roll },
    #[error("{} states Node {range}, which no image the catalog pins holds", path.display())]
    Unpinned { path: PathBuf, range: Box<Range> },
    #[error("{} pins no pnpm release at `{field}`", path.display())]
    Unmanaged { path: PathBuf, field: Pinned },
    #[error("{} states pnpm {range}, which no version its lockfile records satisfies", path.display())]
    Unrecorded { path: PathBuf, range: Box<Range> },
    #[error("{} states SDK {version} under `rollForward` {roll}, which no SDK the catalog pins satisfies", path.display())]
    Unrolled { path: PathBuf, version: semver::Version, roll: Roll },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn closure<E>(base: &Base, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ClosureError> {
    match base {
        Base::Node(Package { folder, build: _, cache: _, env: _ }) => Ok(node::read(folder, snapshot)?),
        Base::Rust(Crate { folder, bin: _, build: _, cache: _, env: _ }) => Ok(rust::read(folder, snapshot)?),
        Base::Python(Package { folder, build: _, cache: _, env: _ }) => python::read(folder, snapshot, run).await,
        Base::Dotnet(Dotnet { project, build: _, cache: _, env: _ }) => dotnet::read(project, snapshot, run).await,
    }
}

#[must_use]
#[expect(clippy::expect_used, reason = "RFC 8785 bytes of text alone under keys a map holds once: `serde_jcs` refuses only a number it cannot write and a repeated key")]
pub fn reading(evaluation: &Evaluation<'_>) -> String {
    let Evaluation { image, files, workdir, command } = evaluation;
    let files = files.iter().map(|(path, bytes)| (*path, hex::encode(Hash::hash(bytes)))).collect::<BTreeMap<_, _>>();
    let hashed = serde_json::json!({ "image": image, "files": files, "workdir": workdir, "command": command });
    hex::encode(Hash::hash(&serde_jcs::to_vec(&hashed).expect("an evaluation's key over text alone")))
}

pub(super) fn stated(path: &Path) -> String { path.components().filter(|part| *part != Component::CurDir).collect::<PathBuf>().display().to_string() }

pub(super) fn joined(from: &str, relative: &str) -> Result<String, ClosureError> {
    let path = Path::new(from).join(relative).components().filter(|part| *part != Component::CurDir).collect::<PathBuf>();
    match path.normalize_lexically() {
        Ok(normal) if normal.is_relative() => Ok(normal.display().to_string()),
        Ok(_) | Err(NormalizeError { .. }) => Err(ClosureError::Escapes { path }),
    }
}

pub(super) fn inside(folder: &str, name: &str) -> String { Path::new(folder).join(name).display().to_string() }

pub(super) fn nearest(folder: &str, file: &str, snapshot: &BTreeMap<String, Vec<u8>>) -> Option<String> {
    Path::new(folder).ancestors().map(|above| above.display().to_string()).find(|above| snapshot.contains_key(&inside(above, file)))
}

pub(super) fn rooted(folder: &Path, lockfile: &'static str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<(String, String), ClosureError> {
    let folder = stated(folder);
    let root = nearest(&folder, lockfile, snapshot).ok_or_else(|| ClosureError::Unlocked { folder: PathBuf::from(&folder), lockfile })?;
    Ok((root, folder))
}

pub(super) fn present(root: &str, names: &[&str], snapshot: &BTreeMap<String, Vec<u8>>) -> BTreeSet<String> {
    let held = |path: &String| {
        let below = format!("{path}/");
        let first = snapshot.range::<str, _>((Bound::Included(below.as_str()), Bound::Unbounded)).next();
        snapshot.contains_key(path) || first.is_some_and(|(key, _)| key.starts_with(&below))
    };
    names.iter().map(|name| inside(root, name)).filter(held).collect()
}

pub(super) fn reached<N>(start: N, edges: &BTreeMap<N, BTreeSet<N>>) -> BTreeSet<N>
where N: Ord + Clone {
    let mut reached = BTreeSet::new();
    let mut next = vec![start];
    while let Some(folder) = next.pop() {
        next.extend(edges.get(&folder).into_iter().flatten().filter(|target| !reached.contains(*target)).cloned());
        reached.insert(folder);
    }
    reached
}
