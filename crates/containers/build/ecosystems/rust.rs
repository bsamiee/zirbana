use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;

use cargo_lock::Lockfile;
use cargo_lock::dependency::Tree;
use cargo_metadata::{DependencyKind, Metadata, TargetKind};
use itertools::{Either, Itertools};
use petgraph::graph::NodeIndex;
use petgraph::visit::{Dfs, EdgeFiltered, EdgeRef, Walker};
use serde::Deserialize;
use url::Url;
use zirbana_registry::PinnedImage;

use crate::dockerfile::{Command, Instruction, Origin, Selection};
use crate::ecosystems::recipe::{Inputs, Program, Purpose, Reaction, Recipe, Step, Toolchain, WORKSPACE, dependencies_at, from_build};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, IMAGES, Project, Reading, Role, Runnable, decode, from_repository, in_repository, join, join_within, text};
use crate::variables::VariableName;

// --- [VALUES] --------------------------------------------------------------------------

const CONFIGURATION: [&str; 4] = [".cargo/config.toml", ".cargo/config", "rust-toolchain.toml", "rust-toolchain"];
pub(super) const MANIFEST: &str = "Cargo.toml";
const LOCKFILE: &str = "Cargo.lock";
const LOCKFILES: [&[(&str, ())]; 1] = [&[(LOCKFILE, ())]];

const FETCH: &str = r#"cargo fetch --locked --target "$(rustc -vV | sed -n 's/^host: //p')""#;
const SAVED: &str = "/saved";
const STUBS: &str = "/tmp/stubs";
const TARGET: &str = "/target";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MANIFESTS]

#[derive(Deserialize)]
struct Manifest {
    package: Option<Package>,
    lib: Option<Target>,
    #[serde(default)]
    bin: Vec<Target>,
    #[serde(default)]
    bench: Vec<Target>,
    #[serde(default)]
    example: Vec<Target>,
    #[serde(default)]
    test: Vec<Target>,
    #[serde(default)]
    profile: BTreeMap<String, toml::Table>,
}

impl Manifest {
    fn read(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Self, EcosystemError> {
        let manifest = str::from_utf8(text(files.get(path).map_or_default(Vec::as_slice))).map_err(EcosystemError::malformed(path))?;
        toml::from_str(manifest).map_err(EcosystemError::malformed(path))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Package {
    name: String,
    autobins: Option<bool>,
    build: Option<toml::Value>,
    default_run: Option<String>,
}

#[derive(Deserialize)]
struct Target {
    name: Option<String>,
    path: Option<String>,
}

// --- [WORKSPACES]

struct Crate {
    folder: String,
    targets: BTreeSet<String>,
    test_dependencies: BTreeSet<String> = BTreeSet::new(),
}

impl Crate {
    fn member(package: cargo_metadata::Package, files: &BTreeMap<String, Vec<u8>>) -> Result<Self, EcosystemError> {
        let manifest = from_repository(package.manifest_path.as_std_path())?;
        let Manifest { bench, example, test, .. } = Manifest::read(&manifest, files)?;
        let declared = [bench, example, test].into_iter().flatten().filter_map(|target| target.name).collect::<BTreeSet<_>>();
        let is_needed =
            |target: &&cargo_metadata::Target| declared.contains(&target.name) || !target.kind.iter().any(|kind| matches!(kind, TargetKind::Bench | TargetKind::Example | TargetKind::Test));
        let targets = package.targets.iter().filter(is_needed).filter_map(|target| from_repository(target.src_path.as_std_path()).ok()).filter(|path| files.contains_key(path)).collect();
        let (tests, linked): (BTreeSet<_>, BTreeSet<_>) = package.dependencies.into_iter().partition_map(|dependency| match dependency.kind {
            DependencyKind::Development => Either::Left(dependency.name),
            _ => Either::Right(dependency.name),
        });
        let folder = Path::new(&manifest).parent().and_then(Path::to_str).unwrap_or_default().to_owned();
        Ok(Self { folder, targets, test_dependencies: &tests - &linked })
    }

    fn outside(folder: String, files: &BTreeMap<String, Vec<u8>>) -> Result<Self, EcosystemError> {
        let Manifest { package, lib, .. } = Manifest::read(&join(&folder, MANIFEST), files)?;
        let declared = [lib.and_then(|library| library.path), package.and_then(|package| Some(package.build?.as_str()?.to_owned()))];
        let declared = declared.into_iter().flatten().filter_map(|path| join_within(&folder, path).ok()).filter(|path| files.contains_key(path));
        let discovered = files.keys().filter(|path| discovering_package(Path::new(path), files) == Some(Path::new(&folder))).cloned();
        let targets = declared.chain(discovered).collect();
        Ok(Self { folder, targets, .. })
    }
}

struct Workspace<'files> {
    application: &'files Application,
    binary: Option<&'files str>,
    project: Project<'files>,
    images: [&'files PinnedImage; 2],
    lockfile: Tree,
    local: BTreeMap<String, NodeIndex>,
    pins: BTreeSet<String>,
    settings: BTreeSet<String>,
}

impl Workspace<'_> {
    fn crates(&self, printed: &[u8]) -> Result<BTreeMap<NodeIndex, Crate>, EcosystemError> {
        let files = self.project.files;
        let printed = str::from_utf8(printed).map_err(EcosystemError::malformed("Cargo's reading of the workspace"))?;
        let (metadata, outside) = printed.split_once('\n').unwrap_or_default();
        let Metadata { packages, .. } = decode("`cargo metadata`", metadata.as_bytes())?;
        let members = packages.into_iter().filter_map(|package| Some((*self.local.get(&format!("{}@{}", package.name, package.version))?, package)));
        let members = members.map(|(index, package)| Ok((index, Crate::member(package, files)?)));
        let outside = outside.lines().map(|line| {
            let read = line.split_once(" path+").and_then(|(package, id)| Some((*self.local.get(package)?, Url::parse(id).ok()?.to_file_path().ok()?)));
            let (index, folder) = read.ok_or_else(|| EcosystemError::malformed("`cargo pkgid`")(line.to_owned()))?;
            Ok((index, Crate::outside(from_repository(&folder)?, files)?))
        });
        members.chain(outside).collect()
    }

    fn closure(&self, app: NodeIndex, crates: &BTreeMap<NodeIndex, Crate>) -> BTreeSet<NodeIndex> {
        let graph = self.lockfile.graph();
        let linked = EdgeFiltered::from_fn(graph, |edge| crates.get(&edge.source()).is_none_or(|user| !user.test_dependencies.contains(graph[edge.target()].name.as_str())));
        Dfs::new(&linked, app).iter(&linked).collect()
    }

    fn declares_debug(&self) -> bool {
        let manifest = join(&self.project.root, MANIFEST);
        let mut profiles = self.settings.iter().chain([&manifest]).filter_map(|path| Manifest::read(path, self.project.files).ok()?.profile.remove("dev"));
        profiles.any(|profile| profile.contains_key("debug"))
    }

    fn recipe(self, purpose: Purpose, printed: &[u8]) -> Result<Recipe, EcosystemError> {
        let crates = self.crates(printed)?;
        let app = crates.iter().find(|(_, member)| member.folder == self.project.path).map(|(&index, _)| index).ok_or_else(|| self.project.unlisted())?;
        let line_tables = (purpose != Purpose::Release && !self.declares_debug()).then_some(("CARGO_PROFILE_DEV_DEBUG", "line-tables-only"));
        let environment = [("CARGO_BUILD_BUILD_DIR", TARGET), ("CARGO_HOME", "/cargo"), ("CARGO_INSTALL_ROOT", "/usr/local/cargo")].into_iter().chain(line_tables);
        let environment = Instruction::Environment(environment.map(|(name, value)| (name, value.to_owned())).collect());
        let downloads: &[_] = match purpose {
            Purpose::Release | Purpose::Development(Reaction::Restart) => &["/cargo"],
            Purpose::Development(Reaction::Reload) => &[],
        };
        let toolchain = Toolchain::new(self.application, &self.project, self.images, None, downloads)?;
        let pinned = (!self.pins.is_empty()).then(|| [dependencies_at(self.pins.clone()), toolchain.run("rustup toolchain install".to_owned())]);
        let setup = iter::once(environment).chain(pinned.into_iter().flatten()).collect();
        match purpose {
            Purpose::Release | Purpose::Development(Reaction::Restart) => self.install(toolchain, setup, &crates, app, purpose),
            Purpose::Development(Reaction::Reload) => Ok(self.watch(toolchain, setup, &crates)),
        }
    }

    // --- [STEPS]

    fn manifests(&self, crates: &BTreeMap<NodeIndex, Crate>) -> Inputs {
        const PROGRAM: &[u8] = b"#![allow(dead_code, missing_docs, unused_crate_dependencies)]\nfn main() {}\n";
        let manifests = crates.values().flat_map(|member| self.project.above(&member.folder, &[MANIFEST])).map(str::to_owned);
        let paths = manifests.chain(self.pins.iter().chain(&self.settings).cloned()).collect();
        let texts = crates.values().flat_map(|member| &member.targets).map(|path| (path.clone(), PROGRAM.to_vec())).collect();
        Inputs { paths, texts, .. }
    }

    fn watch(&self, toolchain: Toolchain, setup: Vec<Instruction>, crates: &BTreeMap<NodeIndex, Crate>) -> Recipe {
        let Project { root, path, files } = &self.project;
        let beside = files.keys().filter(|file| Path::new(file).parent() == Some(Path::new(root)));
        let paths = crates.values().map(|member| &member.folder).chain(beside).cloned().collect();
        Recipe {
            setup,
            dependencies: Step { inputs: self.manifests(crates), instructions: vec![toolchain.run(FETCH.to_owned())] },
            build: Step { inputs: Inputs { paths, .. }, .. },
            toolchain,
            folder: Some(in_repository(path)),
            output: in_repository(path),
            program: Program::Workspace { environment: vec![Instruction::Environment(vec![("CARGO_TARGET_DIR", TARGET.to_owned())])] },
            ..
        }
    }

    fn third_party<'word>(&self, toolchain: &Toolchain, install: impl Iterator<Item = &'word str>) -> Result<Vec<Instruction>, EcosystemError> {
        let Self { application: Application { arguments, .. }, lockfile, .. } = self;
        let is_read_by_cargo = |name: &VariableName| ["CARGO_", "RUST"].iter().any(|prefix| AsRef::<str>::as_ref(name).starts_with(prefix));
        let settings = arguments.iter().filter(|&(name, _)| is_read_by_cargo(name)).map(|(name, value)| (name.clone(), value.clone())).collect::<BTreeMap<_, _>>();
        let is_local = |index: NodeIndex| lockfile.graph()[index].source.is_none();
        let links_local = lockfile.graph().edge_references().any(|edge| !is_local(edge.source()) && is_local(edge.target()));
        let past_failures = (links_local || settings.len() < arguments.len()).then_some("--keep-going");
        let install = shlex::try_join(install.chain(past_failures).chain(["--message-format", "json-render-diagnostics"]))?;
        let units = format!("grep -vF path+file: | grep -Eo '[0-9a-f]{{16}}' | sort -u > units && rm -rf {STUBS}");
        let save = format!(r"find . \( ! -type d -o -empty \) | grep -Ff units | tar -cf - -T - | tar -xf - -C {SAVED}");
        let compile = Command::Shell(format!("{FETCH} && mkdir {SAVED} && {install} | {{ cd {TARGET} && {units} && {save}; }}"));
        Ok(toolchain.run_with_caches(compile, &settings, [(TARGET.to_owned(), None)]))
    }

    fn install(&self, toolchain: Toolchain, setup: Vec<Instruction>, crates: &BTreeMap<NodeIndex, Crate>, app: NodeIndex, purpose: Purpose) -> Result<Recipe, EcosystemError> {
        const ANY_CRATE: &str = r#"grep -qv '\.rs$' /tmp/changed && find "$repository" -xdev -name '*.rs'
find "$repository" -xdev -name '*.rs' -exec grep -l '^ *\(async \)*fn main' {} +"#;
        const SAME_CRATE: &str = r#"grep -v '\.rs$' /tmp/changed | while IFS= read -r path; do
  until [ -e "$path/Cargo.toml" ] || [ "$path" = "$repository" ]; do path=${path%/*}; done
  printf '%s\n' "$path"
done | sort -u | tr '\n' '\0' | xargs -0r -I{} find {} -xdev -name '*.rs'"#;
        let Self { application, binary, project, .. } = self;
        let (folder, repository) = (in_repository(&project.path), in_repository(""));
        let closure = self.closure(app, crates);
        let linked = || crates.iter().filter(|(index, _)| closure.contains(index)).map(|(_, member)| member);
        let sources = linked().map(|member| member.folder.clone()).collect::<BTreeSet<_>>();
        let paths = linked().flat_map(|member| &member.targets).chain(&sources).cloned().collect();
        let (profile, affected, read_at_runtime) = match purpose {
            Purpose::Release => ("release", ANY_CRATE, None),
            Purpose::Development(_) => {
                let folders = if sources.contains("") { Selection::Whole(repository.clone()) } else { Selection::Parts { root: repository.clone(), paths: sources } };
                ("dev", SAME_CRATE, Some(from_build(folders, &repository)))
            }
        };

        let install = |root: &'static str| {
            let options = ["cargo", "install", "--locked", "--no-track", "--profile", profile, "--path", &folder, "--root", root, "--target-dir", TARGET];
            options.into_iter().chain(binary.iter().flat_map(|name| ["--bin", *name]))
        };
        let (third_party, command, origin, files) = match application.custom(purpose) {
            Some(command) => (Vec::new(), command, None, vec![from_build(Selection::Whole(folder.clone()), &folder)]),
            None => {
                let programs = from_build(Selection::Whole("/out/bin/".to_owned()), "/usr/local/bin/");
                let command = Command::Words(install("/out").map(str::to_owned).collect());
                let origin = Origin { stage: WORKSPACE, folder: SAVED };
                (self.third_party(&toolchain, install(STUBS))?, command, Some(origin), iter::once(programs).chain(read_at_runtime).collect())
            }
        };
        Ok(Recipe {
            setup,
            dependencies: Step { inputs: self.manifests(crates), instructions: third_party },
            build: Step {
                inputs: Inputs { paths, .. }.without(crates.values().map(|member| member.folder.as_str())),
                instructions: toolchain.compile(command, [(TARGET.to_owned(), origin)], affected),
            },
            toolchain,
            folder: Some(folder.clone()),
            output: folder,
            program: Program::Runtime { environment: application.authorities("/etc/ssl/certs/ca-certificates.crt").into_iter().collect(), files, .. },
            ..
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

fn is_source(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "rs") }

pub(super) fn role(path: &Path) -> Option<Role> {
    let is_manifest = || iter::chain([MANIFEST, LOCKFILE], CONFIGURATION).any(|name| path.ends_with(name));
    if is_source(path) { Some(Role::Source) } else { is_manifest().then_some(Role::Dependency) }
}

fn discovering_package<'path>(path: &'path Path, files: &BTreeMap<String, Vec<u8>>) -> Option<&'path Path> {
    is_source(path).then_some(())?;
    let package = path.ancestors().skip(1).find(|at| at.join(MANIFEST).to_str().is_some_and(|manifest| files.contains_key(manifest)))?;
    let place = path.strip_prefix(package).ok()?.iter().filter_map(OsStr::to_str).collect::<Vec<_>>();
    let is_found = matches!(
        place.as_slice(),
        ["build.rs"] | ["src", "lib.rs" | "main.rs"] | ["src", "bin", _] | ["src", "bin", _, "main.rs"] | ["benches" | "examples" | "tests", _] | ["benches" | "examples" | "tests", _, "main.rs"]
    );
    is_found.then_some(package)
}

// --- [DISCOVERY]

pub(super) fn runnable(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<Runnable>, EcosystemError> {
    let folder = Path::new(path).parent().unwrap_or_else(|| Path::new(""));
    let Manifest { package, bin, .. } = Manifest::read(path, files)?;
    let Some(Package { name, autobins, default_run, .. }) = package else { return Ok(None) };
    let sources = join(folder.to_str().unwrap_or_default(), "src/");
    let is_declared = |file: &str| bin.iter().filter_map(|target| target.path.as_deref()).any(|path| folder.join(path) == Path::new(file));
    let beside = files.range(sources.clone()..).map(|(file, _)| file).take_while(|file| file.starts_with(&sources));
    let discovered = beside.filter(|file| autobins.unwrap_or(true) && !is_declared(file)).filter_map(|file| match file.strip_prefix(&sources)?.split('/').collect::<Vec<_>>().as_slice() {
        ["main.rs"] => Some(name.as_str()),
        ["bin", program] => program.strip_suffix(".rs"),
        ["bin", program, "main.rs"] => Some(*program),
        _ => None,
    });
    let bins = bin.iter().filter_map(|target| target.name.as_deref()).chain(discovered).collect::<BTreeSet<_>>();
    let picked = default_run.as_deref().filter(|target| bins.contains(target)).or_else(|| bins.into_iter().exactly_one().ok());
    picked
        .map(|binary| {
            let (project, lock) = Project::locked(folder, &LOCKFILES, files)?;
            let lock = lock.read(str::parse::<Lockfile>)?;
            lock.packages.iter().any(|member| member.source.is_none() && member.name.as_str() == name).ok_or_else(|| project.unlisted())?;
            let ecosystem = Ecosystem::Rust { folder: folder.to_owned(), binary: Some(binary.to_owned()) };
            Ok(Runnable { application: Application { project: name.clone(), ecosystem, .. }, entry: None })
        })
        .transpose()
}

// --- [EVALUATION]

pub(super) fn read<'files>(
    application: &'files Application,
    purpose: Purpose,
    folder: &Path,
    binary: Option<&'files str>,
    files: &'files BTreeMap<String, Vec<u8>>,
) -> Result<Reading<'files>, EcosystemError> {
    const SCRIPT: &str = r#"export RUSTC_BOOTSTRAP=1
metadata=$(cargo metadata --offline --no-deps --format-version 1)
printf '%s\n' "$metadata"
for package; do
  case $metadata in *"\"name\":\"${package%@*}\",\"version\":\"${package#*@}\""*) ;; *) printf '%s\n' "$package" ;; esac
done | xargs -r -n 1 -P "$(nproc)" sh -ec 'id=$(cargo pkgid --offline "$1"); echo "$1 $id"' sh"#;
    let (project, lock) = Project::locked(folder, &LOCKFILES, files)?;
    let lockfile = lock.read(|text| text.parse::<Lockfile>()?.dependency_tree())?;
    let local = lockfile.nodes().iter().filter(|(package, _)| package.source.is_none()).map(|(package, &index)| (format!("{}@{}", package.name, package.version), index)).collect::<BTreeMap<_, _>>();
    let configuration = iter::chain([lock.path], project.above(&project.root, &CONFIGURATION)).map(str::to_owned);
    let (pins, settings) = configuration.partition::<BTreeSet<_>, _>(|path| Path::new(path).file_stem().is_some_and(|stem| stem == "rust-toolchain"));
    let is_read = |path: &str| match role(Path::new(path)) {
        Some(Role::Source) => discovering_package(Path::new(path), files).is_some(),
        Some(Role::Dependency | Role::Configuration) => Path::new(path).ends_with(MANIFEST) || settings.contains(path),
        None => false,
    };
    let images @ [builder, _] = application.images(|| Ok([&IMAGES.rust, &IMAGES.debian]))?;
    let evaluation = project.evaluation(builder, is_read, SCRIPT, local.keys().cloned());
    let workspace = Workspace { application, binary, project, images, lockfile, local, pins, settings };
    Ok(Reading::Evaluation(evaluation, Box::new(move |printed: &[u8]| workspace.recipe(purpose, printed))))
}
