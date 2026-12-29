use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use cargo_lock::Lockfile;
use cargo_metadata::{DependencyKind, Metadata};
use itertools::Itertools;
use serde::Deserialize;
use url::Url;

use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, decode, from_repository, in_repository, join, reachable_from, text};
use crate::image::dockerfile::{Steps, copy, exec_form, packaged};

// --- [VALUES] --------------------------------------------------------------------------

const CONFIGURATION: [&str; 4] = [".cargo/config.toml", ".cargo/config", "rust-toolchain.toml", "rust-toolchain"];
pub(super) const MANIFEST: &str = "Cargo.toml";
const LOCKFILE: &str = "Cargo.lock";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Manifest {
    package: Option<Package>,
    #[serde(default)]
    bin: Vec<Binary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Package {
    name: String,
    autobins: Option<bool>,
    default_run: Option<String>,
}

#[derive(Deserialize)]
struct Binary {
    name: Option<String>,
    path: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

pub(super) fn is_source(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "rs") }

pub(super) fn is_input(path: &Path) -> bool { is_source(path) || iter::chain([MANIFEST, LOCKFILE], CONFIGURATION).any(|name| path.ends_with(name)) }

pub(super) fn runnable(path: &str, folder: &Path, bytes: &[u8], held: &BTreeMap<String, Vec<u8>>) -> Result<Option<(String, String)>, EcosystemError> {
    let manifest = str::from_utf8(text(bytes)).map_err(EcosystemError::malformed(path))?;
    let Manifest { package, bin } = toml::from_str(manifest).map_err(EcosystemError::malformed(path))?;
    let Some(Package { name, autobins, default_run }) = package else { return Ok(None) };
    let conventional = autobins.unwrap_or(true).then(|| {
        let implicit = |file: &str| !bin.iter().filter_map(|target| target.path.as_deref()).any(|source| folder.join(source) == Path::new(file));
        let main = folder.join("src/main.rs");
        let primary = main.to_str().is_some_and(|file| held.contains_key(file) && implicit(file)).then_some(name.as_str());
        let prefix = format!("{}/", folder.join("src/bin").display());
        let files = held.range(prefix.clone()..).map(|(file, _)| file).take_while(move |file| file.starts_with(&prefix)).filter(move |file| implicit(file)).filter_map(|file| {
            let relative = Path::new(file).strip_prefix(folder).ok()?.strip_prefix("src/bin").ok()?;
            match relative.parent()? {
                parent if parent.as_os_str().is_empty() && is_source(relative) => relative.file_stem()?.to_str(),
                parent if parent.components().count() == 1 && relative.ends_with("main.rs") => parent.to_str(),
                _ => None,
            }
        });
        iter::chain(primary, files)
    });
    let bins = bin.iter().filter_map(|target| target.name.as_deref()).chain(conventional.into_iter().flatten()).collect::<BTreeSet<_>>();
    let picked = default_run.as_deref().filter(|target| bins.contains(target)).or_else(|| bins.into_iter().exactly_one().ok());
    picked
        .map(|binary| {
            let (workspace, lock) = Workspace::locked(folder, &[(LOCKFILE, ())], held)?;
            let locked = lock.read(str::parse::<Lockfile>)?;
            locked.packages.iter().any(|member| member.source.is_none() && member.name.as_str() == name).ok_or_else(|| workspace.unlisted())?;
            Ok((name.clone(), binary.to_owned()))
        })
        .transpose()
}

// --- [EVALUATION]

pub(super) async fn read<E: From<EcosystemError>>(
    application: &Application,
    folder: &Path,
    binary: Option<&str>,
    held: &BTreeMap<String, Vec<u8>>,
    run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
) -> Result<BuildInputs, E> {
    const SCRIPT: &str = r#"export RUSTC_BOOTSTRAP=1
cargo metadata --offline --no-deps --format-version 1
printf '%s\n' "$@" | xargs -n 1 -P "$(nproc)" sh -ec 'id=$(cargo pkgid --offline "$1"); echo "$1 $id"' sh"#;
    let (workspace, lock) = Workspace::locked(folder, &[(LOCKFILE, ())], held)?;
    let (images, root) = (application.images(|| Ok([&IMAGES.rust, &IMAGES.debian]))?, &workspace.root);
    let tree = lock.read(|text| text.parse::<Lockfile>()?.dependency_tree())?;
    let local = tree.nodes().iter().filter(|(package, _)| package.source.is_none()).map(|(package, &index)| (format!("{}@{}", package.name, package.version), index)).collect::<BTreeMap<_, _>>();
    let configured = iter::chain([lock.path], workspace.above(root, &CONFIGURATION)).map(str::to_owned);
    let (files, settings) = configured.partition::<BTreeSet<_>, _>(|path| Path::new(path).file_stem().is_some_and(|stem| stem == "rust-toolchain"));
    let reads = |path: &str| is_source(Path::new(path)) || Path::new(path).ends_with(MANIFEST) || settings.contains(path);
    let printed = run(workspace.evaluation(&images.builder, reads, SCRIPT, local.keys().cloned())).await?;
    let (members, identified) = str::from_utf8(&printed).map_err(EcosystemError::malformed("Cargo's reading of the workspace"))?.split_once('\n').unwrap_or_default();
    let located = |line: &str| {
        let read = line.split_once(" path+").and_then(|(package, id)| Some((Url::parse(id).ok()?.to_file_path().ok()?, *local.get(package)?)));
        let (path, index) = read.ok_or_else(|| EcosystemError::malformed("`cargo pkgid`")(line.to_owned()))?;
        Ok::<_, EcosystemError>((from_repository(&path)?, index))
    };
    let folders = identified.lines().map(located).collect::<Result<BTreeMap<_, _>, _>>()?;
    let app = *folders.get(&workspace.folder).ok_or_else(|| workspace.unlisted())?;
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
    let omitted = BuildInputs::omitted(folders.keys().map(String::as_str), &sources);
    let manifests = folders.into_keys().chain([root.clone()]).map(|at| join(&at, MANIFEST)).chain(settings).collect();
    let steps = steps(application, &in_repository(&workspace.folder), binary, !files.is_empty());
    Ok(BuildInputs { root: root.clone(), files, manifests, sources, omitted, placeholders, images, steps, .. })
}

// --- [BUILD]

fn steps(application: &Application, folder: &str, binary: Option<&str>, pinned: bool) -> Steps {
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
    let (words, runtime) = match &application.command {
        Some(words) => (words.iter().map(String::as_str).collect(), packaged(folder)),
        None => {
            let install = ["cargo", "install", "--locked", "--no-track", "--path", folder, "--root", "/out", "--target-dir", "/target"];
            (install.into_iter().chain(binary.into_iter().flat_map(|named| ["--bin", named])).collect::<Vec<_>>(), copy("build", "/out/bin/", "/usr/local/bin/"))
        }
    };
    Steps {
        lockfile_only: true,
        prelude: Some("ENV CARGO_BUILD_BUILD_DIR=/target CARGO_HOME=/cargo CARGO_INSTALL_ROOT=/usr/local/cargo".to_owned()),
        install: pinned.then(|| "rustup toolchain install".to_owned()),
        stores: &["/cargo"],
        outputs: &["/target"],
        build: exec_form(["sh", "-ec", INCREMENTAL, "sh"].into_iter().chain(words)),
        runtime: iter::chain(application.trusted("/etc/ssl/certs/ca-certificates.crt"), [runtime]).join("\n"),
        ..
    }
}
