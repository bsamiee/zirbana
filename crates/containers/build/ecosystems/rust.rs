use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cargo_util_schemas::lockfile::{TomlLockfile, TomlLockfilePackageId};
use cargo_util_schemas::manifest::{InheritableDependency, InheritableField, TomlDependency, TomlManifest, TomlPackageBuild, TomlWorkspace};
use glob::{MatchOptions, Pattern};
use itertools::Itertools;
use nonempty_collections::NEVec;

use crate::definition::{Steps, Workspace, copy, exec_form, packaged};
use crate::ecosystems::{BaseImages, BuildInputs, EcosystemError, IMAGES, Images, Input, find_present, find_root, in_repository, join_within, reachable_from};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "Cargo.toml";
const LOCK: &str = "Cargo.lock";
const FILES: [&str; 2] = [MANIFEST, LOCK];
const ABOVE: [&str; 4] = ["rust-toolchain.toml", "rust-toolchain", ".cargo/config.toml", ".cargo/config"];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_manifest(path: &Path) -> bool { path.file_name().and_then(std::ffi::OsStr::to_str).is_some_and(|name| FILES.contains(&name)) || ABOVE.iter().any(|file| path.ends_with(file)) }

fn pick<'lock>(releases: &BTreeSet<&'lock str>, stated: Option<&str>) -> Option<&'lock str> {
    match stated {
        Some(version) => releases.get(version).copied(),
        None if releases.len() == 1 => releases.first().copied(),
        None => None,
    }
}

fn parse(path: &str, bytes: &[u8]) -> Result<TomlManifest, EcosystemError> { toml::from_slice(bytes).map_err(|source| EcosystemError::malformed(Input::File(path.into()), source)) }

fn path(dependency: &TomlDependency) -> Option<&str> {
    match dependency {
        TomlDependency::Detailed(detail) => detail.path.as_deref(),
        TomlDependency::Simple(_) => None,
    }
}

fn manifest_deps(root: &str, at: &str, manifest: &TomlManifest, workspace: &TomlWorkspace) -> Result<Vec<String>, EcosystemError> {
    let top = [manifest.dependencies.as_ref(), manifest.dev_dependencies(), manifest.build_dependencies()];
    let target = manifest.target.iter().flat_map(BTreeMap::values).flat_map(|platform| [platform.dependencies.as_ref(), platform.dev_dependencies(), platform.build_dependencies()]);
    let declared = top.into_iter().chain(target).flatten().flatten().filter_map(|(name, dep)| match dep {
        InheritableDependency::Value(value) => path(value).map(|relative| join_within(at, relative)),
        InheritableDependency::Inherit(_) => path(workspace.dependencies.as_ref()?.get(name)?).map(|relative| join_within(root, relative)),
    });
    let patched = manifest
        .patch
        .iter()
        .flat_map(BTreeMap::values)
        .flat_map(BTreeMap::values)
        .chain(manifest.replace.iter().flat_map(BTreeMap::values))
        .filter_map(path)
        .map(|relative| join_within(at, relative));
    declared.chain(patched).collect()
}

fn placeholders(at: &str, manifest: TomlManifest) -> impl Iterator<Item = Result<String, EcosystemError>> {
    let definition = manifest.package.or(manifest.project);
    let metadata = definition.as_ref();
    let inferred = match (manifest.lib, manifest.bin.as_ref().is_none_or(Vec::is_empty)) {
        (Some(target), _) => Some(target.path.map_or_else(|| PathBuf::from("src/lib.rs"), |path| path.0)),
        (None, true) if metadata.and_then(|package| package.autolib) != Some(false) => Some(PathBuf::from("src/lib.rs")),
        (None, true) if metadata.and_then(|package| package.autobins) != Some(false) => Some(PathBuf::from("src/main.rs")),
        (None, _) => None,
    };
    let default_run = metadata
        .filter(|package| package.autobins != Some(false))
        .and_then(|package| package.default_run.as_deref())
        .filter(|named| !manifest.bin.iter().flatten().any(|target| target.name.as_deref() == Some(*named)))
        .map(|named| Path::new("src/bin").join(format!("{named}.rs")));
    let declared = [("src/bin", manifest.bin), ("examples", manifest.example), ("tests", manifest.test), ("benches", manifest.bench)];
    let declared = declared.into_iter().flat_map(|(kind, targets)| targets.into_iter().flatten().map(move |target| (kind, target)));
    let declared = declared.filter_map(|(kind, target)| match (target.name, target.path) {
        (Some(named), None) => Some(Path::new(kind).join(format!("{named}.rs"))),
        (_, Some(path)) => Some(path.0),
        (None, None) => None,
    });
    let links = metadata.is_some_and(|package| package.links.is_some());
    let scripts = match definition.and_then(|package| package.build) {
        None if links => vec!["build.rs".to_owned()],
        Some(TomlPackageBuild::Auto(false)) | None => Vec::new(),
        Some(TomlPackageBuild::Auto(true)) => vec!["build.rs".to_owned()],
        Some(TomlPackageBuild::SingleScript(path)) => vec![path],
        Some(TomlPackageBuild::MultipleScript(paths)) => paths,
    };
    iter::chain(inferred, default_run)
        .chain(declared)
        .chain(scripts.into_iter().map(PathBuf::from))
        .map(move |file| join_within(at, file.to_str().ok_or_else(|| EcosystemError::NonUtf8 { path: file.clone() })?))
}

pub(super) fn build_inputs(folder: &Path, package_files: &BTreeMap<String, Vec<u8>>, images: Option<&BaseImages>) -> Result<BuildInputs, EcosystemError> {
    let images = Images::new(images, || Ok::<_, EcosystemError>((IMAGES.rust, IMAGES.debian)))?;
    let (root, folder, lock) = find_root(folder, LOCK, package_files)?;
    let lock = toml::from_slice::<TomlLockfile>(lock).map_err(|source| EcosystemError::malformed(Input::File(Path::new(&root).join(LOCK)), source))?;
    let local = lock.root.iter().chain(lock.package.iter().flatten()).filter(|package| package.source.is_none());
    let versions = local.clone().map(|package| (package.name.as_str(), package.version.as_str())).into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect::<BTreeMap<_, _>>();
    let resolved = |TomlLockfilePackageId { name, version, source }: &TomlLockfilePackageId| {
        let (&dependency, releases) = versions.get_key_value(name.as_str())?;
        source.is_none().then_some(())?;
        let release = pick(releases, version.as_deref())?;
        Some((dependency, release))
    };
    let packages = local.map(|package| ((package.name.as_str(), package.version.as_str()), package)).collect::<BTreeMap<_, _>>();
    let all = package_files
        .iter()
        .filter(|(path, _)| Path::new(path).ends_with(MANIFEST))
        .map(|(path, bytes)| (path.rsplit_once('/').map_or("", |(at, _)| at), (path.as_str(), bytes.as_slice())))
        .collect::<BTreeMap<_, _>>();
    let root_path = Path::new(&root).join(MANIFEST);
    let (&base, &(root_file, root_data)) = all.get_key_value(root.as_str()).ok_or(EcosystemError::Missing { path: root_path })?;
    let mut root_manifest = parse(root_file, root_data)?;
    let workspace = root_manifest.workspace.take().unwrap_or_default();
    let patterns = |paths: &Option<Vec<String>>| {
        paths
            .iter()
            .flatten()
            .map(|pattern| {
                let pattern = join_within(&Pattern::escape(&root), pattern)?;
                Pattern::new(&pattern).map_err(|source| EcosystemError::WorkspacePattern { pattern, source })
            })
            .collect::<Result<Vec<_>, _>>()
    };
    let members = patterns(&workspace.members)?;
    let excluded = patterns(&workspace.exclude)?;
    let options = MatchOptions { require_literal_separator: true, ..MatchOptions::new() };
    let includes = |at: &str| {
        members.iter().any(|pattern| pattern.matches_with(at, options)) && !excluded.iter().any(|pattern| Path::new(at).ancestors().any(|parent| pattern.matches_path_with(parent, options)))
    };
    let mut pending = all.keys().copied().filter(|&at| includes(at)).collect::<BTreeSet<_>>();
    let dependencies = |at: &str, manifest: &TomlManifest| {
        let paths = manifest_deps(&root, at, manifest, &workspace)?;
        Ok::<_, EcosystemError>(paths.into_iter().filter_map(|dependency| all.get_key_value(dependency.as_str()).map(|(&key, _)| key)))
    };
    pending.extend(dependencies(base, &root_manifest)?);
    let mut parsed = BTreeMap::from([(base, root_manifest)]);
    while let Some(at) = pending.pop_first() {
        if let std::collections::btree_map::Entry::Vacant(entry) = parsed.entry(at)
            && let Some(&(file, data)) = all.get(at)
        {
            let manifest = parse(file, data)?;
            pending.extend(dependencies(at, &manifest)?);
            entry.insert(manifest);
        }
    }
    let workspace_version = workspace.package.as_ref().and_then(|package| package.version.as_ref()).map(semver::Version::to_string);
    let crates = parsed.into_iter().filter_map(|(at, manifest)| {
        let package = manifest.package()?;
        let (&name, releases) = versions.get_key_value(package.name.as_ref()?.as_str())?;
        let declared = match &package.version {
            Some(InheritableField::Value(version)) => Some(version.to_string()),
            Some(InheritableField::Inherit(_)) => workspace_version.clone(),
            None => Some("0.0.0".to_owned()),
        };
        let version = pick(releases, declared.as_deref())?;
        Some((at, (name, version), manifest))
    });
    let crates = crates.collect::<Vec<_>>();
    let app = crates.iter().find(|(at, _, _)| *at == folder).map(|(_, name, _)| name);
    let selected = app.ok_or_else(|| EcosystemError::Unlisted { folder: PathBuf::from(folder), root: PathBuf::from(&root) })?;
    let linked = reachable_from(*selected, |key| Ok::<_, EcosystemError>(packages.get(key).into_iter().flat_map(|package| package.dependencies.iter().flatten()).filter_map(resolved)))?;
    let (sources, outside) = crates.into_iter().partition::<Vec<_>, _>(|(_, name, _)| linked.contains(name));
    let manifests = iter::chain(&sources, &outside).filter(|(at, _, _)| *at != root).filter_map(|(at, _, _)| all.get(at).map(|(path, _)| (*path).to_owned())).collect();
    let placeholders = outside.into_iter().flat_map(|(at, _, manifest)| placeholders(at, manifest)).collect::<Result<_, _>>()?;
    let tools = Path::new(&root).ancestors().flat_map(|above| find_present(&above.display().to_string(), &ABOVE, package_files));
    let files = iter::chain(find_present(&root, &FILES, package_files), tools).collect();
    let sources = sources.into_iter().map(|(at, _, _)| at.to_owned()).collect();
    Ok(BuildInputs { root, files, manifests, sources, placeholders, installed: true, images })
}

pub(crate) fn steps(Workspace { folder, member, .. }: Workspace<'_>, inputs: &BuildInputs, binary: Option<&str>, custom: bool) -> Result<Steps, shlex::QuoteError> {
    const OUT: &str = "/out";
    const TARGET: &str = "/target";
    const HOME: &str = "/cargo";
    let selected = binary.map(shlex::try_quote).transpose()?.map_or_default(|named| format!(" --bin {named}"));
    let package = shlex::try_quote(if member.is_empty() { "." } else { member })?;
    let pinned = inputs.files.iter().any(|file| matches!(Path::new(file).file_stem().and_then(std::ffi::OsStr::to_str), Some("rust-toolchain")));
    Ok(Steps {
        lockfile_only: true,
        prelude: Some(format!("ENV CARGO_BUILD_BUILD_DIR={TARGET} CARGO_HOME={HOME} CARGO_INSTALL_ROOT=/usr/local/cargo")),
        install: pinned.then(|| "rustup toolchain install".to_owned()),
        stores: &[HOME],
        outputs: &[TARGET],
        build: Some(format!("cargo install --locked --no-track --path {package} --root {OUT} --target-dir {OUT}/target{selected}")),
        output: in_repository(folder),
        runtime: if custom { packaged(&in_repository(folder)) } else { copy("build", &format!("{OUT}/bin/"), "/usr/local/bin/") },
        ..
    })
}

pub(crate) fn build_command(command: Option<&NEVec<String>>, install: Option<String>) -> String {
    let refreshed = format!("find {} -type f -exec touch -- {{}} +", in_repository(""));
    match command {
        Some(words) => {
            let wrapped = ["sh", "-c", &format!(r#"{refreshed} && exec "$@""#), "sh"].map(str::to_owned);
            let [first, rest @ ..] = wrapped;
            exec_form(&NEVec::from((first, rest.into_iter().chain(words.iter().cloned()).collect())))
        }
        None => iter::once(refreshed).chain(install).join(" && "),
    }
}
