use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;

use cargo_util_schemas::lockfile::{TomlLockfile, TomlLockfileDependency, TomlLockfilePackageId};
use cargo_util_schemas::manifest::{TomlManifest, TomlTarget};
use serde::de::Error as _;
use zirbana_types::{Refusal, Rule};

use super::DEBIAN;
use super::closure::{Closure, ClosureError, Images, inside, present, reached, rooted};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(folder: &str, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ClosureError> {
    const PIN: Images = Images {
        version: [1, 100, 0],
        build: "public.ecr.aws/docker/library/rust:1.100.0-slim-trixie@sha256:3b199fd6db7d709274df56565b8f4003f9e30d7bfcff9d53148c86053b7855e2",
        run: DEBIAN,
        manager: None,
    };
    const LOCKED: [&str; 2] = ["Cargo.toml", "Cargo.lock"];
    const ABOVE: [&str; 4] = ["rust-toolchain.toml", "rust-toolchain", ".cargo/config.toml", ".cargo/config"];
    let (root, folder) = rooted(folder, "Cargo.lock", snapshot)?;
    let lockfile = inside(&root, "Cargo.lock");
    let lock = toml::from_slice::<TomlLockfile>(&snapshot[&lockfile]).map_err(|source| ClosureError::Toml { path: lockfile, source })?;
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
    let mut edges = BTreeMap::<String, BTreeSet<String>>::new();
    for TomlLockfileDependency { name, dependencies, .. } in local {
        edges.entry(name.clone()).or_default().extend(dependencies.iter().flatten().filter_map(resolved));
    }
    let found = snapshot.iter().filter(|(path, _)| Path::new(path).file_name() == Some(OsStr::new("Cargo.toml")));
    let found = found.map(|(path, bytes)| {
        let refused = |source| ClosureError::Toml { path: path.clone(), source };
        let manifest = toml::from_slice::<TomlManifest>(bytes).map_err(refused)?;
        let targets = iter::chain(&manifest.lib, [&manifest.bin, &manifest.example, &manifest.test, &manifest.bench].into_iter().flatten().flatten());
        let held = targets.filter_map(|target| target.name.as_deref()).find(|name| name.contains('\0')).map(str::to_owned);
        match held {
            Some(text) => Err(refused(toml::de::Error::custom(Refusal::Value { rule: Rule::Text, found: text }))),
            None => Ok((path, manifest)),
        }
    });
    let crates = found.collect::<Result<Vec<_>, _>>()?.into_iter().filter_map(|(path, manifest)| {
        let name = manifest.package.as_ref()?.name.as_deref()?.to_owned();
        edges.contains_key(&name).then_some((Path::new(path).parent()?.display().to_string(), name, manifest))
    });
    let crates = crates.collect::<Vec<_>>();
    let app = crates.iter().find(|(at, _, _)| *at == folder && Path::new(at).starts_with(&root)).map(|(_, name, _)| name.clone());
    let linked = reached(app.ok_or_else(|| ClosureError::Unlisted { folder, root: root.clone() })?, &edges);
    let (sources, outside) = crates.into_iter().partition::<Vec<_>, _>(|(_, name, _)| linked.contains(name));
    let manifests = iter::chain(&sources, &outside).filter(|(at, _, _)| *at != root).map(|(at, _, _)| inside(at, "Cargo.toml")).collect();
    let stubs = outside.into_iter().flat_map(|(at, _, TomlManifest { lib, bin, example, test, bench, .. })| {
        let library = match (lib, bin.as_ref().is_none_or(Vec::is_empty)) {
            (Some(TomlTarget { path: None, .. }), _) | (None, true) => Some("src/lib.rs".to_owned()),
            (Some(TomlTarget { path: Some(_), .. }), _) | (None, false) => None,
        };
        let declared = [("src/bin", bin), ("examples", example), ("tests", test), ("benches", bench)];
        let declared = declared.into_iter().flat_map(|(kind, targets)| targets.into_iter().flatten().map(move |target| (kind, target)));
        let declared = declared.filter_map(|(kind, target)| match target {
            TomlTarget { name: Some(named), path: None, .. } => Some(format!("{kind}/{named}.rs")),
            TomlTarget { name: _, path: Some(_), .. } | TomlTarget { name: None, path: None, .. } => None,
        });
        iter::chain(library, declared).map(move |file| inside(&at, &file))
    });
    let stubs = stubs.collect();
    let tools = Path::new(&root).ancestors().flat_map(|above| present(&above.display().to_string(), &ABOVE, snapshot));
    let files = iter::chain(present(&root, &LOCKED, snapshot), tools).collect();
    let sources = sources.into_iter().map(|(at, _, _)| at).collect();
    Ok(Closure { root, files, manifests, sources, stubs, images: PIN })
}
