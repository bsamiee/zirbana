use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use cargo_lock::Lockfile;
use url::Url;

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
tr -d '\r' < Cargo.lock | awk -v RS= -F '"|\n' '/^\[\[package\]\]/ && !/\nsource = / { print $3 "@" $6 }' | xargs -r -n 1 -P "$(nproc)" cargo pkgid --offline"#;
    let images = application.images(|| Ok([&IMAGES.rust, &IMAGES.debian]))?;
    let Workspace { root, folder, held, .. } = workspace;
    let (_, lock) = workspace.lock(&[LOCK])?;
    let stated = str::from_utf8(lock).map_err(EcosystemError::malformed(join(root, LOCK)))?;
    let tree = stated.parse::<Lockfile>().and_then(|lockfile| lockfile.dependency_tree()).map_err(EcosystemError::malformed(join(root, LOCK)))?;
    let local = tree.nodes().iter().filter(|(package, _)| package.source.is_none()).map(|(package, &index)| (format!("{}@{}", package.name, package.version), index)).collect::<BTreeMap<_, _>>();
    let toolchain = workspace.above(root, &TOOLCHAIN);
    let files = workspace.present(&[MANIFEST, LOCK]).into_iter().chain(workspace.above(root, &CONFIGURATION)).collect::<BTreeSet<_>>();
    let reads = |path: &Path| is_source(path) || path.ends_with(MANIFEST) || files.iter().any(|file| path == Path::new(file));
    let printed = workspace.ask(run, &images.builder.reference, reads, SCRIPT, []).await?;
    let located = |line: &str| {
        let id = Url::parse(line.strip_prefix("path+").unwrap_or(line)).map_err(EcosystemError::malformed("`cargo pkgid`"))?;
        let path = id.to_file_path().map_err(|()| EcosystemError::Outside { path: PathBuf::from(line) })?;
        let package = match id.fragment().unwrap_or_default() {
            named if named.contains('@') => named.to_owned(),
            version => format!("{}@{version}", path.file_name().and_then(OsStr::to_str).unwrap_or_default()),
        };
        let index = local.get(&package).ok_or_else(|| EcosystemError::malformed("`cargo pkgid`")(format!("`{package}` is no local package of {LOCK}")))?;
        Ok::<_, EcosystemError>((from_repository(&path)?, *index))
    };
    let folders = str::from_utf8(&printed).map_err(EcosystemError::malformed("`cargo pkgid`"))?.lines().map(located).collect::<Result<BTreeMap<_, _>, _>>()?;
    let app = *folders.get(folder).ok_or_else(|| workspace.unlisted())?;
    let linked = reachable_from([app], |&index| Ok::<_, EcosystemError>(tree.graph().neighbors(index).collect()))?;
    let owner = |path: &str| Path::new(path).ancestors().skip(1).find_map(|at| folders.get(at.to_str()?));
    let placeholders = held.keys().filter(|path| is_source(Path::new(path)) && owner(path).is_some_and(|index| !linked.contains(index))).cloned().collect();
    let sources = folders.iter().filter(|(_, index)| linked.contains(index)).map(|(at, _)| at.clone()).collect();
    let manifests = folders.into_keys().filter(|at| at != root).map(|at| join(&at, MANIFEST)).collect();
    let steps = steps(application, &in_repository(folder), binary, !toolchain.is_empty());
    Ok(BuildInputs { root: root.clone(), files: iter::chain(files, toolchain).collect(), manifests, sources, placeholders, images, steps, .. })
}

fn steps(application: &Application, folder: &str, binary: Option<&str>, pinned: bool) -> Steps {
    const OUT: &str = "/out";
    const TARGET: &str = "/target";
    const HOME: &str = "/cargo";
    const INCREMENTAL: &str = r#"touch "$CARGO_BUILD_BUILD_DIR/sources"
find /repo -xdev -type f -exec touch {} + -o -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
find /repo -xdev -type f -exec sha256sum {} + > /tmp/files
state=$({ find /repo -xdev ! -type d -exec stat -c '%a %N' {} +; grep -v '\.rs$' /tmp/files; } | sort | sha256sum)
sed "s/^/$state/" /tmp/files | sort > /tmp/sources
comm -12 "$CARGO_BUILD_BUILD_DIR/sources" /tmp/sources > /tmp/unchanged
cp /tmp/unchanged "$CARGO_BUILD_BUILD_DIR/sources"
sed 's|^[^/]*||' /tmp/unchanged | tr '\n' '\0' | xargs -0r touch -c -d "@$SOURCE_DATE_EPOCH"
"$@"
cp /tmp/sources "$CARGO_BUILD_BUILD_DIR/sources""#;
    let install = ["cargo", "install", "--locked", "--no-track", "--path", folder, "--root", OUT, "--target-dir", TARGET];
    let (words, runtime) = match &application.command {
        Some(words) => (words.iter().map(String::as_str).collect::<Vec<_>>(), packaged(folder)),
        None => (install.into_iter().chain(binary.into_iter().flat_map(|named| ["--bin", named])).collect(), copy("build", &format!("{OUT}/bin/"), "/usr/local/bin/")),
    };
    Steps {
        lockfile_only: true,
        prelude: Some(format!("ENV CARGO_BUILD_BUILD_DIR={TARGET} CARGO_HOME={HOME} CARGO_INSTALL_ROOT=/usr/local/cargo")),
        install: pinned.then(|| "rustup toolchain install".to_owned()),
        stores: &[HOME],
        outputs: &[TARGET],
        build: Some(exec_form(["sh", "-ec", INCREMENTAL, "sh"].into_iter().chain(words))),
        output: folder.to_owned(),
        runtime,
        ..
    }
}
