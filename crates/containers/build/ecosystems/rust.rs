use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use cargo_lock::Lockfile;
use cargo_metadata::{DependencyKind, Metadata};
use itertools::Itertools;
use url::Url;

use crate::definition::{Steps, copy, exec_form, packaged};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, decode, from_repository, in_repository, join, reachable_from};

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
cargo metadata --offline --no-deps --format-version 1
printf '%s\n' "$@" | xargs -n 1 -P "$(nproc)" sh -ec 'id=$(cargo pkgid --offline "$1"); echo "$1 $id"' sh"#;
    let images = application.images(|| Ok([&IMAGES.rust, &IMAGES.debian]))?;
    let Workspace { root, folder, held, .. } = workspace;
    let stated = str::from_utf8(workspace.lock(&[LOCK])?.1).map_err(EcosystemError::malformed(join(root, LOCK)))?;
    let tree = stated.parse::<Lockfile>().and_then(|lockfile| lockfile.dependency_tree()).map_err(EcosystemError::malformed(join(root, LOCK)))?;
    let local = tree.nodes().iter().filter(|(package, _)| package.source.is_none()).map(|(package, &index)| (format!("{}@{}", package.name, package.version), index)).collect::<BTreeMap<_, _>>();
    let files = workspace.above(root, &TOOLCHAIN).into_iter().collect::<BTreeSet<_>>();
    let settings = workspace.present(&[MANIFEST, LOCK]).into_iter().chain(workspace.above(root, &CONFIGURATION)).collect::<BTreeSet<_>>();
    let reads = |path: &Path| is_source(path) || path.ends_with(MANIFEST) || settings.iter().any(|file| path == Path::new(file));
    let printed = run(workspace.evaluation(&images.builder, reads, SCRIPT, local.keys().cloned())).await?;
    let (members, identified) = str::from_utf8(&printed).map_err(EcosystemError::malformed("Cargo's reading of the workspace"))?.split_once('\n').unwrap_or_default();
    let located = |line: &str| {
        let read = line.split_once(" path+").and_then(|(package, id)| Some((Url::parse(id).ok()?.to_file_path().ok()?, *local.get(package)?)));
        let (path, index) = read.ok_or_else(|| EcosystemError::malformed("`cargo pkgid`")(line.to_owned()))?;
        Ok::<_, EcosystemError>((from_repository(&path)?, index))
    };
    let folders = identified.lines().map(located).collect::<Result<BTreeMap<_, _>, _>>()?;
    let app = *folders.get(folder).ok_or_else(|| workspace.unlisted())?;
    let Metadata { packages, .. } = decode("`cargo metadata`", members.as_bytes())?;
    let built = packages.into_iter().filter_map(|member| {
        let named = member.dependencies.into_iter().filter(|dependency| dependency.kind != DependencyKind::Development).map(|dependency| dependency.name);
        Some((*local.get(&format!("{}@{}", member.name, member.version))?, named.collect::<BTreeSet<_>>()))
    });
    let built = built.collect::<BTreeMap<_, _>>();
    let linked = reachable_from([app], |user| {
        let used = tree.graph().neighbors(*user).filter(|&used| built.get(user).is_none_or(|named| named.contains(tree.graph()[used].name.as_str())));
        Ok::<_, EcosystemError>(used.collect())
    })?;
    let owner = |path: &str| Path::new(path).ancestors().skip(1).find_map(|at| folders.get(at.to_str()?));
    let placeholders = held.keys().filter(|path| is_source(Path::new(path)) && owner(path).is_some_and(|index| !linked.contains(index))).cloned().collect();
    let sources = folders.iter().filter(|(_, index)| linked.contains(index)).map(|(at, _)| at.clone()).collect();
    let manifests = folders.into_keys().map(|at| join(&at, MANIFEST)).chain(settings).collect();
    let steps = steps(application, &in_repository(folder), binary, !files.is_empty());
    Ok(BuildInputs { root: root.clone(), files, manifests, sources, placeholders, images, steps, .. })
}

fn steps(application: &Application, folder: &str, binary: Option<&str>, pinned: bool) -> Steps {
    const OUT: &str = "/out";
    const TARGET: &str = "/target";
    const HOME: &str = "/cargo";
    const INCREMENTAL: &str = r#"built=/target/sources
touch "$built"
find /repo -xdev -type f -exec sha256sum {} + > /tmp/files
state=$({ find /repo -xdev ! -type d -exec stat -c '%a %N' {} +; grep -v '^[^\\].*\.rs$' /tmp/files; } | sort | sha256sum)
sed "s/^/$state/" /tmp/files | sort > /tmp/sources
comm -12 "$built" /tmp/sources > /tmp/unchanged
cp /tmp/unchanged "$built"
comm -13 /tmp/unchanged /tmp/sources | sed 's|^[^/]*||' | tr '\n' '\0' | xargs -0r touch -c
find /repo -xdev -name '*.rs' -exec grep -l '^ *\(async \)*fn main' {} + | tr '\n' '\0' | xargs -0r touch -c
"$@"
cp /tmp/sources "$built""#;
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
        build: exec_form(["sh", "-ec", INCREMENTAL, "sh"].into_iter().chain(words)),
        output: folder.to_owned(),
        runtime: iter::chain(application.trusted("/etc/ssl/certs/ca-certificates.crt"), [runtime]).join("\n"),
        ..
    }
}
