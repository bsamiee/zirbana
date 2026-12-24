use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cargo_util_schemas::core::PackageIdSpec;
use cargo_util_schemas::lockfile::TomlLockfile;

use crate::definition::{Steps, copy, exec_form, packaged};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, from_repository, in_repository, join, reachable_from};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "Cargo.toml";
pub(super) const LOCK: &str = "Cargo.lock";
const CONFIGURATION: [&str; 2] = [".cargo/config.toml", ".cargo/config"];
const TOOLCHAIN: [&str; 2] = ["rust-toolchain.toml", "rust-toolchain"];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn is_source(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "rs") }

pub(super) fn is_input(path: &Path) -> bool { is_source(path) || iter::chain([MANIFEST, LOCK], iter::chain(CONFIGURATION, TOOLCHAIN)).any(|name| path.ends_with(name)) }

pub(super) async fn read<E: From<EcosystemError>>(
    application: &Application,
    binary: Option<&str>,
    workspace: &Workspace<'_>,
    run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
) -> Result<BuildInputs, E> {
    const SCRIPT: &str = r#"export RUSTC_BOOTSTRAP=1
for package in "$@"; do cargo pkgid --offline "$package"; done"#;
    let images = application.images(|| Ok([IMAGES.rust, IMAGES.debian]))?;
    let Workspace { root, folder, held, .. } = workspace;
    let packages = toml::from_slice::<TomlLockfile>(workspace.lock).map_err(EcosystemError::malformed(join(root, LOCK)))?.package.unwrap_or_default();
    let local = packages.iter().enumerate().filter(|(_, package)| package.source.is_none()).collect::<Vec<_>>();
    let above = |names: &[&str]| {
        Path::new(root).ancestors().flat_map(|at| names.iter().map(|name| at.join(name).display().to_string()).collect::<Vec<_>>()).filter(|path| held.contains_key(path)).collect::<BTreeSet<_>>()
    };
    let (configuration, toolchain) = (above(&CONFIGURATION), above(&TOOLCHAIN));
    let files = iter::chain(workspace.present(&[MANIFEST, LOCK]), configuration).collect::<BTreeSet<_>>();
    let read = held.iter().filter(|(path, _)| files.contains(*path) || Path::new(path).ends_with(MANIFEST) || is_source(Path::new(path))).map(|(path, bytes)| (path.as_str(), bytes.as_slice()));
    let named = local.iter().map(|(_, package)| format!("{}@{}", package.name, package.version));
    let printed = run(Evaluation::script(&images.builder, read, in_repository(root), SCRIPT, named)).await?;
    let located = |line: &str| {
        let id = PackageIdSpec::parse(line).map_err(EcosystemError::malformed("`cargo pkgid`"))?;
        from_repository(&id.url().and_then(|url| url.to_file_path().ok()).unwrap_or_else(|| PathBuf::from(line)))
    };
    let printed = str::from_utf8(&printed).map_err(EcosystemError::malformed("`cargo pkgid`"))?;
    let folders = iter::zip(printed.lines(), &local).map(|(line, (index, _))| Ok((located(line)?, *index))).collect::<Result<BTreeMap<_, _>, EcosystemError>>()?;
    let app = *folders.get(folder).ok_or_else(|| workspace.unlisted())?;
    let linked = reachable_from([app], |&index| {
        let stated = packages.get(index).and_then(|package| package.dependencies.as_deref()).unwrap_or_default();
        let found = stated.iter().filter_map(|id| {
            packages.iter().position(|package| package.name == id.name && id.version.as_ref().is_none_or(|version| *version == package.version) && (id.source.is_none() || id.source == package.source))
        });
        Ok::<_, EcosystemError>(found.collect())
    })?;
    let owner = |path: &str| Path::new(path).ancestors().skip(1).find_map(|at| folders.get(at.to_str()?));
    let placeholders = held.keys().filter(|path| is_source(Path::new(path)) && owner(path).is_some_and(|index| !linked.contains(index))).cloned().collect();
    let sources = folders.iter().filter(|(_, index)| linked.contains(index)).map(|(at, _)| at.clone()).collect();
    let steps = steps(application, workspace, binary, !toolchain.is_empty())?;
    let manifests = folders.into_keys().filter(|at| at != root).map(|at| join(&at, MANIFEST)).collect();
    Ok(BuildInputs { root: root.clone(), files: iter::chain(files, toolchain).collect(), manifests, sources, placeholders, images, steps, .. })
}

fn steps(application: &Application, workspace: &Workspace<'_>, binary: Option<&str>, pinned: bool) -> Result<Steps, EcosystemError> {
    const OUT: &str = "/out";
    const TARGET: &str = "/target";
    const HOME: &str = "/cargo";
    let selected = binary.map(shlex::try_quote).transpose().map_err(EcosystemError::from)?.map_or_default(|named| format!(" --bin {named}"));
    let (package, output) = (workspace.quoted()?, in_repository(&workspace.folder));
    let refreshed = format!("find {} -type f -exec touch -- {{}} +", in_repository(""));
    let (build, runtime) = match &application.command {
        Some(words) => {
            let wrapped = format!(r#"{refreshed} && exec "$@""#);
            (exec_form(["sh", "-c", &wrapped, "sh"].into_iter().chain(words.iter().map(String::as_str))), packaged(&output))
        }
        None =>
            (format!("{refreshed} && cargo install --locked --no-track --path {package} --root {OUT} --target-dir {OUT}/target{selected}"), copy("build", &format!("{OUT}/bin/"), "/usr/local/bin/")),
    };
    Ok(Steps {
        lockfile_only: true,
        prelude: Some(format!("ENV CARGO_BUILD_BUILD_DIR={TARGET} CARGO_HOME={HOME} CARGO_INSTALL_ROOT=/usr/local/cargo")),
        install: pinned.then(|| "rustup toolchain install".to_owned()),
        stores: &[HOME],
        outputs: &[TARGET],
        build: Some(build),
        output,
        runtime,
        ..
    })
}
