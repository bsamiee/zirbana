use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf, StripPrefixError};

use serde::Deserialize;
use serde_with::serde_as;
use zirbana_document::Text;

use crate::ImageError;
use crate::closure::{Closure, DEBIAN, Evaluation, Images, Input, find_present, find_root, join, join_within};
use crate::recipe::in_repo;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Pyproject {
    project: Project,
}

#[serde_as]
#[derive(Deserialize)]
struct Project {
    #[serde_as(deserialize_as = "Text")]
    name: String,
}

#[derive(Deserialize)]
struct Pylock {
    #[serde(default)]
    packages: Vec<Locked>,
}

#[derive(Deserialize)]
struct Locked {
    #[serde(rename = "directory", alias = "archive")]
    local: Located,
}

#[derive(Deserialize)]
struct Located {
    path: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) const FILES: [&str; 4] = ["pyproject.toml", "uv.lock", ".python-version", "uv.toml"];
pub(super) const VERSIONS: [&str; 2] = [".python-version", ".python-versions"];

pub(crate) async fn read<E>(folder: &Path, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ImageError> {
    const PIN: Images = Images { build: "ghcr.io/astral-sh/uv:0.14.0-trixie-slim@sha256:0b87012c8205662b20c0bd21ac93d06455e7b1d44a2c9a07ff41c02c397ce7c8", run: DEBIAN, manager: None };
    let (root, folder) = find_root(folder, "uv.lock", snapshot)?;
    let unlisted = || ImageError::Unlisted { folder: PathBuf::from(&folder), root: PathBuf::from(&root) };
    let ancestors = Path::new(&folder).ancestors().take_while(|above| above.starts_with(&root)).map(|above| above.display().to_string());
    let version = ancestors.flat_map(|above| VERSIONS.map(|name| join(&above, name))).find(|path| snapshot.contains_key(path));
    let files = iter::chain(find_present(&root, &FILES, snapshot), version).collect::<BTreeSet<_>>();
    let manifest = |path: &Path| path.starts_with(&root) && path.file_name().is_some_and(|name| name == "pyproject.toml");
    let read = snapshot.iter().filter(|(path, _)| files.contains(*path) || manifest(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect::<BTreeMap<_, _>>();
    let evaluate = |inputs, command: &[&str]| Evaluation { image: PIN.build, files: inputs, workdir: in_repo(&root), command: command.iter().copied().map(str::to_owned).collect() };
    let listed = run(evaluate(read.clone(), &["uv", "workspace", "list", "--paths"])).await?;
    let listing = str::from_utf8(&listed).map_err(|source| ImageError::Text { input: Input::Members(PathBuf::from(&root)), source })?;
    let base = in_repo("");
    let held = |line: &str| match Path::new(line).strip_prefix(&base) {
        Ok(relative) => Ok(relative.display().to_string()),
        Err(StripPrefixError { .. }) => Err(ImageError::Escapes { path: PathBuf::from(line) }),
    };
    let members = listing.lines().map(held).collect::<Result<BTreeSet<_>, _>>()?;
    let pyproject = join(&folder, "pyproject.toml");
    let stated = snapshot.get(&pyproject).filter(|_| members.contains(&folder)).ok_or_else(unlisted)?;
    let decoded = toml::from_slice(stated).map_err(|source| ImageError::Toml { input: Input::File(pyproject.into()), source: Box::new(source) });
    let Pyproject { project: Project { name } } = decoded?;
    drop(listed);
    let pylock = run(evaluate(read, &["uv", "export", "--package", &name, "--frozen", "--no-hashes", "--only-emit-local", "--format", "pylock.toml"])).await?;
    let export = Input::Export { package: name, root: PathBuf::from(&root) };
    let Pylock { packages } = toml::from_slice(&pylock).map_err(|source| ImageError::Toml { input: export, source: Box::new(source) })?;
    let mut sources = packages.into_iter().map(|Locked { local: Located { path } }| join_within(&root, &path)).collect::<Result<BTreeSet<_>, _>>()?;
    let installed = !sources.insert(folder);
    let manifests = members.iter().filter(|&member| member != &root).map(|member| join(member, "pyproject.toml")).collect();
    Ok(Closure { root, files, manifests, sources, stubs: BTreeSet::new(), installed, images: PIN })
}
