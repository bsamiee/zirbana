use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use cargo_lock::Lockfile;
use cargo_metadata::{DependencyKind, Metadata};
use itertools::Itertools;
use serde::Deserialize;
use url::Url;

use crate::development::Reaction;
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Inputs, Project, decode, from_repository, in_repository, join, reachable_from, text};
use crate::image::dockerfile::{Command, FileCopy, Instruction, Selection};
use crate::image::recipe::{Program, Purpose, Recipe, Toolchain, dependencies};

// --- [VALUES] --------------------------------------------------------------------------

const CONFIGURATION: [&str; 4] = [".cargo/config.toml", ".cargo/config", "rust-toolchain.toml", "rust-toolchain"];
pub(super) const MANIFEST: &str = "Cargo.toml";
const LOCKFILES: [&[(&str, ())]; 1] = [&[("Cargo.lock", ())]];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Manifest {
    package: Option<Package>,
    #[serde(default)]
    bin: Vec<Binary>,
    #[serde(default)]
    profile: BTreeMap<String, toml::Table>,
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

pub(super) fn is_input(path: &Path) -> bool { is_source(path) || iter::chain([MANIFEST, "Cargo.lock"], CONFIGURATION).any(|name| path.ends_with(name)) }

pub(super) fn runnable(path: &str, folder: &Path, bytes: &[u8], files: &BTreeMap<String, Vec<u8>>) -> Result<Option<(String, String)>, EcosystemError> {
    let manifest = str::from_utf8(text(bytes)).map_err(EcosystemError::malformed(path))?;
    let Manifest { package, bin, .. } = toml::from_str(manifest).map_err(EcosystemError::malformed(path))?;
    let Some(Package { name, autobins, default_run }) = package else { return Ok(None) };
    let conventional = autobins.unwrap_or(true).then(|| {
        let implicit = |file: &str| !bin.iter().filter_map(|target| target.path.as_deref()).any(|source| folder.join(source) == Path::new(file));
        let main = folder.join("src/main.rs");
        let primary = main.to_str().is_some_and(|file| files.contains_key(file) && implicit(file)).then_some(name.as_str());
        let prefix = format!("{}/", folder.join("src/bin").display());
        let binaries = files.range(prefix.clone()..).map(|(file, _)| file).take_while(move |file| file.starts_with(&prefix)).filter(move |file| implicit(file)).filter_map(|file| {
            let relative = Path::new(file).strip_prefix(folder).ok()?.strip_prefix("src/bin").ok()?;
            match relative.parent()? {
                parent if parent.as_os_str().is_empty() && is_source(relative) => relative.file_stem()?.to_str(),
                parent if parent.components().count() == 1 && relative.ends_with("main.rs") => parent.to_str(),
                _ => None,
            }
        });
        iter::chain(primary, binaries)
    });
    let bins = bin.iter().filter_map(|target| target.name.as_deref()).chain(conventional.into_iter().flatten()).collect::<BTreeSet<_>>();
    let picked = default_run.as_deref().filter(|target| bins.contains(target)).or_else(|| bins.into_iter().exactly_one().ok());
    picked
        .map(|binary| {
            let (project, lock) = Project::locate(folder, &LOCKFILES, files)?;
            let lock = lock.ok_or_else(|| project.unlocked(&LOCKFILES))?.read(str::parse::<Lockfile>)?;
            lock.packages.iter().any(|member| member.source.is_none() && member.name.as_str() == name).ok_or_else(|| project.unlisted())?;
            Ok((name.clone(), binary.to_owned()))
        })
        .transpose()
}

// --- [EVALUATION]

pub(super) async fn read<E: From<EcosystemError>>(
    application: &Application,
    purpose: Purpose,
    folder: &Path,
    binary: Option<&str>,
    files: &BTreeMap<String, Vec<u8>>,
    run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
) -> Result<BuildInputs, E> {
    const SCRIPT: &str = r#"export RUSTC_BOOTSTRAP=1
cargo metadata --offline --no-deps --format-version 1
printf '%s\n' "$@" | xargs -n 1 -P "$(nproc)" sh -ec 'id=$(cargo pkgid --offline "$1"); echo "$1 $id"' sh"#;
    let (project, lock) = Project::locate(folder, &LOCKFILES, files)?;
    let lock = lock.ok_or_else(|| project.unlocked(&LOCKFILES))?;
    let downloads: &[_] = match purpose {
        Purpose::Release | Purpose::Development(Reaction::Restart) => &["/cargo"],
        Purpose::Development(Reaction::Reload) => &[],
    };
    let toolchain = Toolchain::new(application, application.images(|| Ok([&IMAGES.rust, &IMAGES.debian]))?, None, downloads)?;
    let root = &project.root;
    let tree = lock.read(|text| text.parse::<Lockfile>()?.dependency_tree())?;
    let local = tree.nodes().iter().filter(|(package, _)| package.source.is_none()).map(|(package, &index)| (format!("{}@{}", package.name, package.version), index)).collect::<BTreeMap<_, _>>();
    let configuration = iter::chain([lock.path], project.above(root, &CONFIGURATION)).map(str::to_owned);
    let (pins, settings) = configuration.partition::<BTreeSet<_>, _>(|path| Path::new(path).file_stem().is_some_and(|stem| stem == "rust-toolchain"));
    let reads = |path: &str| is_source(Path::new(path)) || Path::new(path).ends_with(MANIFEST) || settings.contains(path);
    let printed = run(project.evaluation(&toolchain.images.builder, reads, SCRIPT, local.keys().cloned())).await?;
    let (members, identifiers) = str::from_utf8(&printed).map_err(EcosystemError::malformed("Cargo's reading of the workspace"))?.split_once('\n').unwrap_or_default();
    let entry = |line: &str| {
        let read = line.split_once(" path+").and_then(|(package, id)| Some((Url::parse(id).ok()?.to_file_path().ok()?, *local.get(package)?)));
        let (path, index) = read.ok_or_else(|| EcosystemError::malformed("`cargo pkgid`")(line.to_owned()))?;
        Ok::<_, EcosystemError>((from_repository(&path)?, index))
    };
    let folders = identifiers.lines().map(entry).collect::<Result<BTreeMap<_, _>, _>>()?;
    let app = *folders.get(&project.path).ok_or_else(|| project.unlisted())?;
    let Metadata { packages, .. } = decode("`cargo metadata`", members.as_bytes())?;
    let targets = packages.iter().flat_map(|member| &member.targets).filter_map(|target| from_repository(target.src_path.as_std_path()).ok());
    let targets = targets.chain(folders.keys().map(|at| join(at, "src/lib.rs"))).filter(|path| files.contains_key(path)).map(|path| (path, Vec::new())).collect::<BTreeMap<_, _>>();
    let requirements = packages.into_iter().filter_map(|member| {
        let named = member.dependencies.into_iter().filter(|dependency| dependency.kind != DependencyKind::Development).map(|dependency| dependency.name);
        Some((*local.get(&format!("{}@{}", member.name, member.version))?, named.collect::<BTreeSet<_>>()))
    });
    let requirements = requirements.collect::<BTreeMap<_, _>>();
    let closure = reachable_from([app], |user| {
        let used = tree.graph().neighbors(*user).filter(|&used| requirements.get(user).is_none_or(|named| named.contains(tree.graph()[used].name.as_str())));
        Ok::<_, EcosystemError>(used.collect())
    })?;
    let owner = |path: &str| Path::new(path).ancestors().skip(1).find_map(|at| folders.get(at.to_str()?));
    let placeholders = files.keys().filter(|path| is_source(Path::new(path)) && owner(path).is_some_and(|index| !closure.contains_key(index))).map(|path| (path.clone(), vec![0xFF])).collect();
    let sources = folders.iter().filter(|(_, index)| closure.contains_key(index)).map(|(at, _)| at.clone()).collect::<BTreeSet<_>>();
    let omitted = BuildInputs::omitted(folders.keys().map(String::as_str), &sources);

    let declares_debug = |path: &String| {
        let manifest = files.get(path).and_then(|bytes| toml::from_str::<Manifest>(str::from_utf8(text(bytes)).ok()?).ok());
        manifest.is_some_and(|manifest| manifest.profile.get("dev").is_some_and(|profile| profile.contains_key("debug")))
    };
    let line_tables = (purpose != Purpose::Release && !settings.iter().chain([&join(root, MANIFEST)]).any(declares_debug)).then_some(("CARGO_PROFILE_DEV_DEBUG", "line-tables-only"));
    let pinned = (!pins.is_empty()).then(|| toolchain.run("rustup toolchain install".to_owned()));
    let manifests = folders.into_keys().chain([root.clone()]).map(|at| join(&at, MANIFEST)).chain(settings).collect::<BTreeSet<_>>();

    let environment = [("CARGO_BUILD_BUILD_DIR", "/target"), ("CARGO_HOME", "/cargo"), ("CARGO_INSTALL_ROOT", "/usr/local/cargo")].into_iter().chain(line_tables);
    let environment = Instruction::Environment(environment.map(|(name, value)| (name, value.to_owned())).collect());
    let workspace = [environment, Instruction::Folder(in_repository(root))].into_iter();
    let (inputs, recipe) = match purpose {
        Purpose::Release | Purpose::Development(Reaction::Restart) => {
            let workspace = workspace.chain(pinned.into_iter().flat_map(|install| [dependencies(), install])).collect();
            (Inputs { paths: pins, .. }, install(application, purpose, &toolchain, &project, binary, workspace, &sources)?)
        }
        Purpose::Development(Reaction::Reload) => {
            let target = Instruction::Environment(vec![("CARGO_TARGET_DIR", "/target".to_owned())]);
            let fetch = toolchain.run(r#"cargo fetch --locked --target "$(rustc -vV | sed -n 's/^host: //p')""#.to_owned());
            let workspace = iter::chain(workspace, [dependencies()]).chain(pinned).chain([fetch]).collect();
            let recipe = Recipe { program: Program::Workspace, workspace, build: Vec::new(), output: in_repository(&project.path), runtime: vec![target], copies: Vec::new(), .. };
            (Inputs { paths: &pins | &manifests, texts: targets }, recipe)
        }
    };
    Ok(BuildInputs { root: root.clone(), toolchain, dependencies: inputs, build: Inputs { paths: manifests, texts: placeholders }, sources, omitted, recipe, .. })
}

// --- [BUILD]

fn install(
    application: &Application,
    purpose: Purpose,
    toolchain: &Toolchain,
    project: &Project<'_>,
    binary: Option<&str>,
    workspace: Vec<Instruction>,
    sources: &BTreeSet<String>,
) -> Result<Recipe, EcosystemError> {
    const ANY_CRATE: &str = r#"grep -qv '\.rs$' /tmp/changed && find "$repository" -xdev -name '*.rs'
find "$repository" -xdev -name '*.rs' -exec grep -l '^ *\(async \)*fn main' {} +"#;
    const SAME_CRATE: &str = r#"grep -v '\.rs$' /tmp/changed | while IFS= read -r path; do
  until [ -e "$path/Cargo.toml" ] || [ "$path" = "$repository" ]; do path=${path%/*}; done
  printf '%s\n' "$path"
done | sort -u | tr '\n' '\0' | xargs -0r -I{} find {} -xdev -name '*.rs'"#;
    let (folder, repository) = (in_repository(&project.path), in_repository(""));
    let copy = |files, to: &str| FileCopy { from: "build".to_owned(), files, to: to.to_owned() };
    let (profile, affected, read_at_runtime) = match purpose {
        Purpose::Release => ("release", ANY_CRATE, None),
        Purpose::Development(_) => {
            let files = if sources.contains("") { Selection::Whole(repository.clone()) } else { Selection::Parts { root: repository.clone(), paths: sources.clone() } };
            ("dev", SAME_CRATE, Some(copy(files, &repository)))
        }
    };
    let (words, copies) = match &application.command {
        Some(words) => (words.iter().cloned().collect(), vec![copy(Selection::Whole(folder.clone()), &folder)]),
        None => {
            let install = ["cargo", "install", "--locked", "--no-track", "--profile", profile, "--path", &folder, "--root", "/out", "--target-dir", "/target"];
            let words = install.into_iter().chain(binary.into_iter().flat_map(|name| ["--bin", name])).map(str::to_owned).collect();
            (words, iter::once(copy(Selection::Whole("/out/bin/".to_owned()), "/usr/local/bin/")).chain(read_at_runtime).collect())
        }
    };
    Ok(Recipe {
        program: Program::Output,
        workspace,
        build: toolchain.compile(application, &project.root, Command::Words(words), &["/target"], affected)?,
        output: folder,
        runtime: application.authorities("/etc/ssl/certs/ca-certificates.crt").into_iter().collect(),
        copies,
        ..
    })
}
