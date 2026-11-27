use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;
use serde_with::serde_as;
use zirbana_types::Text;

use super::DEBIAN;
use super::closure::{Closure, ClosureError, Evaluation, Images, inside, joined, present, rooted, within};
use super::recipe::repo;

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

pub(super) async fn read<E>(folder: &str, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ClosureError> {
    const PIN: Images =
        Images { version: [0, 13, 10], build: "ghcr.io/astral-sh/uv:0.13.10-trixie-slim@sha256:8b48445a9a356d395bc87d0cc15d6a65e91e67424562f6de9fdcd6205ac3f040", run: DEBIAN, manager: None };
    const FILES: [&str; 4] = ["pyproject.toml", "uv.lock", ".python-version", "uv.toml"];
    const VERSIONS: [&str; 2] = [".python-version", ".python-versions"];
    let (root, folder) = rooted(folder, "uv.lock", snapshot)?;
    let unlisted = || ClosureError::Unlisted { folder: folder.clone(), root: root.clone() };
    let ancestors = Path::new(&folder).ancestors().take_while(|above| above.starts_with(&root)).map(|above| above.display().to_string());
    let version = ancestors.flat_map(|above| VERSIONS.map(|name| inside(&above, name))).find(|path| snapshot.contains_key(path));
    let files = iter::chain(present(&root, &FILES, snapshot), version).collect::<BTreeSet<_>>();
    let manifest = |path: &Path| path.starts_with(&root) && path.file_name().is_some_and(|name| name == "pyproject.toml");
    let read = snapshot.iter().filter(|(path, _)| files.contains(*path) || manifest(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect::<BTreeMap<_, _>>();
    let evaluated = async |command: &[&str]| run(Evaluation { image: PIN.build, files: read.clone(), workdir: repo(&root), command: command.iter().map(|word| (*word).to_owned()).collect() }).await;
    let listed = evaluated(&["uv", "workspace", "list", "--paths"]).await?;
    let members = String::from_utf8_lossy(&listed).lines().map(|member| within(member, &repo(""))).collect::<BTreeSet<_>>();
    let pyproject = inside(&folder, "pyproject.toml");
    let stated = snapshot.get(&pyproject).filter(|_| members.contains(&folder)).ok_or_else(unlisted)?;
    let Pyproject { project: Project { name } } = toml::from_slice(stated).map_err(|source| ClosureError::Toml { path: pyproject, source })?;
    let exported = evaluated(&["uv", "export", "--package", &name, "--frozen", "--no-hashes", "--only-emit-local", "--format", "pylock.toml"]).await?;
    let export = format!("`uv export --package {name}` in {}", repo(&root));
    let Pylock { packages } = toml::from_slice(&exported).map_err(|source| ClosureError::Toml { path: export, source })?;
    let sources = packages.into_iter().map(|Locked { local: Located { path } }| joined(&root, &path)).collect::<Result<BTreeSet<_>, _>>()?;
    sources.contains(&folder).then_some(()).ok_or_else(|| ClosureError::Virtual { folder: folder.clone() })?;
    let manifests = members.iter().filter(|member| **member != root).map(|member| inside(member, "pyproject.toml")).collect();
    Ok(Closure { root, files, manifests, sources, stubs: BTreeSet::new(), images: PIN })
}
