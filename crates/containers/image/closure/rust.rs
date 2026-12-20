use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cargo_util_schemas::lockfile::{TomlLockfile, TomlLockfilePackageId};
use cargo_util_schemas::manifest::{TomlManifest, TomlPackageBuild};
use zirbana_document::error::{Refusal, Rule};

use crate::closure::{Closure, DEBIAN, Images, Input, find_present, find_root, join, join_within, reach};
use crate::error::ImageError;

// --- [OPERATIONS] ----------------------------------------------------------------------

const MANIFEST: &str = "Cargo.toml";
const LOCK: &str = "Cargo.lock";
pub(super) const LOCKED: [&str; 2] = [MANIFEST, LOCK];
pub(super) const ABOVE: [&str; 4] = ["rust-toolchain.toml", "rust-toolchain", ".cargo/config.toml", ".cargo/config"];

pub(crate) fn read(folder: &Path, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, ImageError> {
    const PIN: Images = Images { build: crate::closure::IMAGES.rust, run: DEBIAN, manager: None };
    let (root, folder, lock) = find_root(folder, LOCK, snapshot)?;
    let lock = toml::from_slice::<TomlLockfile>(lock).map_err(|source| ImageError::Toml { input: Input::File(Path::new(&root).join(LOCK)), source: Box::new(source) })?;
    let local = lock.package.iter().flatten().filter(|package| package.source.is_none());
    let versions = zirbana_document::error::grouped::<_, _, BTreeSet<_>>(local.clone().map(|package| (package.name.as_str(), [package.version.as_str()])));
    let resolved = |TomlLockfilePackageId { name, version, source }: &TomlLockfilePackageId| {
        let (&dependency, releases) = versions.get_key_value(name.as_str())?;
        source.is_none().then_some(())?;
        let release = match version {
            Some(stated) => releases.get(stated.as_str()).copied(),
            None if releases.len() == 1 => releases.first().copied(),
            None => None,
        }?;
        Some((dependency, release))
    };
    let edges =
        zirbana_document::error::grouped::<_, _, BTreeSet<_>>(local.map(|package| ((package.name.as_str(), package.version.as_str()), package.dependencies.iter().flatten().filter_map(resolved))));
    let found = snapshot.iter().filter(|(path, _)| Path::new(path).ends_with(MANIFEST));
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
    let found = found.collect::<Result<BTreeMap<_, _>, _>>()?;
    let workspace_version = found.get(&join(&root, MANIFEST)).and_then(|manifest| manifest.workspace.as_ref()?.package.as_ref()?.version.as_ref()).map(semver::Version::to_string);
    let crates = found.into_iter().filter_map(|(path, manifest)| {
        let package = manifest.package.as_ref()?;
        let (&name, releases) = versions.get_key_value(package.name.as_ref()?.as_str())?;
        let declared = package.version.as_ref().and_then(|version| version.as_value().map(semver::Version::to_string).or_else(|| workspace_version.clone()));
        let version = match declared {
            Some(stated) => releases.get(stated.as_str()).copied(),
            None if releases.len() == 1 => releases.first().copied(),
            None => None,
        }?;
        Some((path.rsplit_once('/').map_or("", |(at, _)| at), (name, version), manifest))
    });
    let crates = crates.collect::<Vec<_>>();
    let app = crates.iter().find(|(at, _, _)| *at == folder).map(|(_, name, _)| name);
    let selected = app.ok_or_else(|| ImageError::Unlisted { folder: PathBuf::from(folder), root: PathBuf::from(&root) })?;
    let linked = reach(*selected, |package| Ok::<_, ImageError>(edges.get(package).into_iter().flatten().copied()))?;
    let (sources, outside) = crates.into_iter().partition::<Vec<_>, _>(|(_, name, _)| linked.contains(name));
    let manifests = iter::chain(&sources, &outside).filter(|(at, _, _)| *at != root).map(|(at, _, _)| join(at, MANIFEST)).collect();
    let stubs = outside.into_iter().flat_map(|(at, _, manifest)| {
        let metadata = manifest.package.as_ref();
        let inferred = match (manifest.lib, manifest.bin.as_ref().is_none_or(Vec::is_empty)) {
            (Some(target), _) => Some(target.path.map_or_else(|| PathBuf::from("src/lib.rs"), |path| path.0)),
            (None, true) if metadata.and_then(|package| package.autolib) != Some(false) => Some(PathBuf::from("src/lib.rs")),
            (None, true) if metadata.and_then(|package| package.autobins) != Some(false) => Some(PathBuf::from("src/main.rs")),
            (None, _) => None,
        };
        let declared = [("src/bin", manifest.bin), ("examples", manifest.example), ("tests", manifest.test), ("benches", manifest.bench)];
        let declared = declared.into_iter().flat_map(|(kind, targets)| targets.into_iter().flatten().map(move |target| (kind, target)));
        let declared = declared.filter_map(|(kind, target)| match (target.name, target.path) {
            (Some(named), None) => Some(Path::new(kind).join(format!("{named}.rs"))),
            (_, Some(path)) => Some(path.0),
            (None, None) => None,
        });
        let scripts = match manifest.package.and_then(|package| package.build) {
            Some(TomlPackageBuild::Auto(false)) | None => Vec::new(),
            Some(TomlPackageBuild::Auto(true)) => vec!["build.rs".to_owned()],
            Some(TomlPackageBuild::SingleScript(path)) => vec![path],
            Some(TomlPackageBuild::MultipleScript(paths)) => paths,
        };
        iter::chain(inferred, declared).chain(scripts.into_iter().map(PathBuf::from)).map(move |file| join_within(at, file.to_str().ok_or_else(|| ImageError::NonUtf8Path { path: file.clone() })?))
    });
    let stubs = stubs.collect::<Result<_, _>>()?;
    let tools = Path::new(&root).ancestors().flat_map(|above| find_present(&above.display().to_string(), &ABOVE, snapshot));
    let files = iter::chain(find_present(&root, &LOCKED, snapshot), tools).collect();
    let sources = sources.into_iter().map(|(at, _, _)| at.to_owned()).collect();
    Ok(Closure { root, files, manifests, sources, stubs, installed: true, images: PIN })
}
