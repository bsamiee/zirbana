use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

use super::closure::{Closure, ClosureError, Evaluation, Images, inside, joined, present, rooted, within};
use super::recipe::repo;

#[derive(Deserialize)]
struct Pylock {
    #[serde(default)]
    packages: Vec<Locked>,
}

#[derive(Deserialize)]
struct Locked {
    directory: Directory,
}

#[derive(Deserialize)]
struct Directory {
    path: String,
}

pub(super) async fn read<E>(folder: &str, snapshot: &BTreeMap<String, Vec<u8>>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<Closure, E>
where E: From<ClosureError> {
    const PIN: Images = Images {
        version: [0, 13, 10],
        build: "ghcr.io/astral-sh/uv:0.13.10-trixie-slim@sha256:8b48445a9a356d395bc87d0cc15d6a65e91e67424562f6de9fdcd6205ac3f040",
        run: "public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0",
        manager: None,
    };
    const UV: [&str; 4] = ["pyproject.toml", "uv.lock", ".python-version", "uv.toml"];
    let (root, folder) = rooted(folder, "uv.lock", snapshot)?;
    let unlisted = || ClosureError::Unlisted { folder: folder.clone(), root: root.clone() };
    snapshot.contains_key(&inside(&folder, "pyproject.toml")).then_some(()).ok_or_else(unlisted)?;
    let files = present(&root, &UV, snapshot);
    let manifest = |path: &str| Path::new(path).starts_with(&root) && Path::new(path).file_name().is_some_and(|name| name == "pyproject.toml");
    let read = snapshot.iter().filter(|(path, _)| files.contains(*path) || manifest(path)).map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect::<BTreeMap<_, _>>();
    let exported = async |scope: &[&str]| -> Result<BTreeSet<String>, E> {
        let command = iter::chain(&["uv", "export", "--frozen", "--no-hashes", "--only-emit-local", "--format", "pylock.toml"], scope).map(|word| (*word).to_owned()).collect();
        let printed = run(Evaluation { image: PIN.build, files: read.clone(), workdir: repo(&root), command }).await?;
        let exported = format!("`uv export {}` in {}", scope.join(" "), repo(&root));
        let Pylock { packages } = toml::from_slice(&printed).map_err(|source| ClosureError::Toml { path: exported, source })?;
        Ok(packages.into_iter().map(|Locked { directory: Directory { path } }| joined(&root, &path)).collect::<Result<_, _>>()?)
    };
    let project = within(&folder, &root);
    let sources = exported(&["--project", if project.is_empty() { "." } else { &project }]).await?;
    sources.contains(&folder).then_some(()).ok_or_else(unlisted)?;
    let manifests = exported(&["--all-packages"]).await?.into_iter().filter(|package| *package != root).map(|package| inside(&package, "pyproject.toml")).collect();
    Ok(Closure { root, files, manifests, sources, stubs: BTreeSet::new(), images: PIN })
}
