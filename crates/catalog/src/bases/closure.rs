use core::ops::Bound;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, NormalizeError, Path, PathBuf};

use hmac_sha256::Hash;
use nodejs_semver::{Range, Version};

use super::dotnet::Roll;
use super::{Base, Crate, Dotnet, Package, dotnet, node, python, rust};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Closure {
    pub root: String,
    pub files: BTreeSet<String>,
    pub manifests: BTreeSet<String>,
    pub sources: BTreeSet<String>,
    pub stubs: BTreeSet<String>,
    pub images: Images,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Images {
    pub version: [u64; 3],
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

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum ClosureError {
    #[error("no {lockfile} sits at or above {folder}")]
    Unlocked { folder: String, lockfile: &'static str },
    #[error("{folder} is no member of the workspace at `{root}`")]
    Unlisted { folder: String, root: String },
    #[error("{folder} is a virtual project, so uv installs none of its source")]
    Virtual { folder: String },
    #[error("{} names a path outside the repository", path.display())]
    Escapes { path: PathBuf },
    #[error("{path} is no lockfile pnpm writes")]
    Yaml { path: String, source: Box<serde_saphyr::Error> },
    #[error("{path} is no TOML its tool reads")]
    Toml { path: String, source: toml::de::Error },
    #[error("{path} is no JSON its tool reads")]
    Json { path: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("{path} is no `global.json` .NET reads")]
    Global { path: String, source: jsonc_parser::errors::ParseError },
    #[error("{path} states Node {range}, which no image the catalog pins holds")]
    Unpinned { path: String, range: Range },
    #[error("{path} states SDK {version} under `rollForward` {roll}, which no SDK the catalog pins satisfies")]
    Unrolled { path: String, version: semver::Version, roll: Roll },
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

pub(super) fn rooted(folder: &str, lockfile: &'static str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<(String, String), ClosureError> {
    let folder = joined("", folder)?;
    let root = nearest(&folder, lockfile, snapshot).ok_or_else(|| ClosureError::Unlocked { folder: folder.clone(), lockfile })?;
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
