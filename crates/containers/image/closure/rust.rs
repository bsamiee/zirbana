use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use cargo_util_schemas::lockfile::{TomlLockfile, TomlLockfilePackageId};
use cargo_util_schemas::manifest::TomlManifest;
use zirbana_document::{Refusal, Rule};

use crate::ImageError;
use crate::closure::{Closure, DEBIAN, Images, Input, find_present, find_root, join, reach};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn read(folder: &Path, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ImageError> {
    const PIN: Images = Images { build: "public.ecr.aws/docker/library/rust:1.100.0-slim-trixie@sha256:24516ae4487ab804e3db145c93f7240e58e225587ab9b7c62ea31a218727bf67", run: DEBIAN, manager: None };
    const LOCKED: [&str; 2] = ["Cargo.toml", "Cargo.lock"];
    const ABOVE: [&str; 4] = ["rust-toolchain.toml", "rust-toolchain", ".cargo/config.toml", ".cargo/config"];
    let (root, folder) = find_root(folder, "Cargo.lock", snapshot)?;
    let lockfile = join(&root, "Cargo.lock");
    let lock = toml::from_slice::<TomlLockfile>(&snapshot[&lockfile]);
    let lock = lock.map_err(|source| ImageError::Toml { input: Input::File(PathBuf::from(lockfile)), source: Box::new(source) })?;
    let local = lock.package.iter().flatten().filter(|package| package.source.is_none());
    let versions = local.clone().map(|package| (package.name.as_str(), package.version.as_str())).collect::<BTreeSet<_>>();
    let resolved = |TomlLockfilePackageId { name, version, source }: &TomlLockfilePackageId| {
        let held = match (version, source) {
            (None, None) => versions.range((name.as_str(), "")..).next().is_some_and(|&(locked, _)| locked == *name),
            (Some(stated), None) => versions.contains(&(name.as_str(), stated.as_str())),
            (None | Some(_), Some(_)) => false,
        };
        held.then(|| name.clone())
    };
    let edges = local.fold(BTreeMap::<String, BTreeSet<String>>::new(), |mut edges, package| {
        edges.entry(package.name.clone()).or_default().extend(package.dependencies.iter().flatten().filter_map(resolved));
        edges
    });
    let found = snapshot.iter().filter(|(path, _)| Path::new(path).file_name() == Some(OsStr::new("Cargo.toml")));
    let found = found.map(|(path, bytes)| {
        let manifest = toml::from_slice::<TomlManifest>(bytes);
        let manifest = manifest.map_err(|source| ImageError::Toml { input: Input::File(path.into()), source: Box::new(source) })?;
        let targets = iter::chain(&manifest.lib, [&manifest.bin, &manifest.example, &manifest.test, &manifest.bench].into_iter().flatten().flatten());
        let held = targets.filter_map(|target| target.name.as_deref()).find(|name| name.contains('\0')).map(str::to_owned);
        match held {
            Some(named) => Err(ImageError::Named { path: path.into(), source: Box::new(Refusal::Value { rule: Rule::Text, found: named }) }),
            None => Ok((path, manifest)),
        }
    });
    let crates = found.collect::<Result<Vec<_>, _>>()?.into_iter().filter_map(|(path, manifest)| {
        let name = manifest.package.as_ref()?.name.as_deref()?.to_owned();
        edges.contains_key(&name).then_some((Path::new(path).parent()?.display().to_string(), name, manifest))
    });
    let crates = crates.collect::<Vec<_>>();
    let app = crates.iter().find(|(at, _, _)| *at == folder).map(|(_, name, _)| name);
    let linked = reach(app.ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(folder), root: PathBuf::from(&root) })?, &edges);
    let (sources, outside) = crates.into_iter().partition::<Vec<_>, _>(|(_, name, _)| linked.contains(name));
    let manifests = iter::chain(&sources, &outside).filter(|(at, _, _)| *at != root).map(|(at, _, _)| join(at, "Cargo.toml")).collect();
    let stubs = outside.into_iter().flat_map(|(at, _, manifest)| {
        let library = match (&manifest.lib, manifest.bin.as_ref().is_none_or(Vec::is_empty)) {
            (Some(target), _) if target.path.is_none() => Some("src/lib.rs".to_owned()),
            (None, true) => Some("src/lib.rs".to_owned()),
            (Some(_) | None, _) => None,
        };
        let declared = [("src/bin", manifest.bin), ("examples", manifest.example), ("tests", manifest.test), ("benches", manifest.bench)];
        let declared = declared.into_iter().flat_map(|(kind, targets)| targets.into_iter().flatten().map(move |target| (kind, target)));
        let declared = declared.filter_map(|(kind, target)| match (target.name, target.path) {
            (Some(named), None) => Some(format!("{kind}/{named}.rs")),
            (None | Some(_), Some(_)) | (None, None) => None,
        });
        iter::chain(library, declared).map(move |file| join(&at, &file))
    });
    let stubs = stubs.collect();
    let tools = Path::new(&root).ancestors().flat_map(|above| find_present(&above.display().to_string(), &ABOVE, snapshot));
    let files = iter::chain(find_present(&root, &LOCKED, snapshot), tools).collect();
    let sources = sources.into_iter().map(|(at, _, _)| at).collect();
    Ok(Closure { root, files, manifests, sources, stubs, installed: true, images: PIN })
}
