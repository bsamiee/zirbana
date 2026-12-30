// --- [MODULES] -------------------------------------------------------------------------

mod lockfile;
pub(super) mod package_manager;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nodejs_semver::{Range, Version};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value};
use serde_with::{OneOrMany, serde_as};
use zirbana_registry::PinnedImage;

use self::lockfile::{Group, Lockfile, Package};
use self::package_manager::{Commands, PackageManager, Packaging};
use crate::dockerfile::{Command, FileCopy, Instruction, Selection};
use crate::ecosystems::recipe::{Inputs, Program, Purpose, Reaction, Recipe, Step, Toolchain, from_build};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, IMAGES, Project, Role, Runnable, decode, in_repository, join, join_within, releases};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const MANIFEST: &str = "package.json";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MANIFESTS]

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Manifest {
    name: String,
    bin: Option<IgnoredAny>,
    engines: Engines,
    dev_engines: DevEngines,
    package_manager: Option<String>,
    scripts: BTreeMap<String, String>,
}

impl Manifest {
    fn read(files: &BTreeMap<String, Vec<u8>>, folder: &str) -> Result<Self, EcosystemError> {
        let path = join(folder, MANIFEST);
        files.get(&path).ok_or_else(|| EcosystemError::malformed(&path)("package manifest is absent from the source")).and_then(|bytes| decode(&path, bytes))
    }

    fn node(&self) -> Option<Range> {
        let runtime = || self.dev_engines.runtime.iter().find(|runtime| runtime.name == "node");
        self.engines.node.clone().or_else(|| Range::parse(runtime()?.version.as_deref()?).ok())
    }

    fn release(&self, manager: PackageManager, recorded: Option<&str>) -> Result<Version, &'static str> {
        let (name, exact) = (manager.to_string(), |version: &str| version.split('+').next()?.parse::<Version>().ok());
        let (field, release) = match &*self.dev_engines.package_manager {
            [] => {
                let pin = self.package_manager.as_deref().and_then(|pin| pin.split_once('@'));
                ("packageManager", pin.filter(|(manager, _)| *manager == name).and_then(|(_, version)| exact(version)))
            }
            engines => {
                let version = engines.iter().find(|engine| engine.name == name).and_then(|engine| engine.version.as_deref());
                let locked = |range: Range| recorded.and_then(exact).filter(|release| range.satisfies(release));
                ("devEngines.packageManager", version.and_then(|version| locked(Range::parse(version).ok()?).or_else(|| exact(version))))
            }
        };
        release.ok_or(field)
    }

    fn runs_on_install(&self) -> bool {
        const LIFECYCLE: [&str; 6] = ["preinstall", "install", "postinstall", "preprepare", "prepare", "postprepare"];
        LIFECYCLE.iter().any(|script| self.scripts.contains_key(*script))
    }
}

#[derive(Default, Deserialize)]
struct Engines {
    node: Option<Range>,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct DevEngines {
    #[serde_as(as = "OneOrMany<_>")]
    runtime: Vec<Engine>,
    #[serde_as(as = "OneOrMany<_>")]
    package_manager: Vec<Engine>,
}

#[derive(Deserialize)]
struct Engine {
    name: String,
    version: Option<String>,
}

// --- [WORKSPACES]

struct Workspace<'read> {
    project: Project<'read>,
    lockfile: &'read Lockfile,
    reached: Vec<&'read Package>,
    manifests: BTreeMap<String, Manifest>,
}

impl<'read> Workspace<'read> {
    fn new(project: Project<'read>, lockfile: &'read Lockfile) -> Result<Self, EcosystemError> {
        let reached = lockfile.reached(&[Group::Production, Group::Development]);
        reached.iter().filter_map(|package| package.path()).try_for_each(|path| join_within("", path).map(drop))?;
        let declaring = reached.iter().filter_map(|package| match package {
            Package::Member { folder, .. } => Some(folder),
            Package::Linked(folder) | Package::Copied(folder) => Some(folder).filter(|folder| project.files.contains_key(&join(folder, MANIFEST))),
            Package::Packed(_) | Package::Remote => None,
        });
        let manifests = declaring.chain([&project.root]).map(|folder| Ok((folder.clone(), Manifest::read(project.files, folder)?))).collect::<Result<_, EcosystemError>>()?;
        Ok(Self { project, lockfile, reached, manifests })
    }

    fn images<'application>(&self, application: &'application Application) -> Result<[&'application PinnedImage; 2], EcosystemError> {
        let Project { path, root, .. } = &self.project;
        let engine = [path, root].into_iter().find_map(|folder| Some((join(folder, MANIFEST), self.manifests.get(folder)?.node()?)));
        application.images(|| {
            let image = releases::<Version>(&IMAGES.node).rev().find(|(version, _)| engine.as_ref().is_none_or(|(_, range)| range.satisfies(version)));
            image.map(|(_, image)| [image, image]).ok_or_else(|| {
                let (manifest, range) = engine.unwrap_or_else(|| (MANIFEST.to_owned(), Range::any()));
                EcosystemError::Unsatisfied { path: PathBuf::from(manifest), range: Box::new(range), offered: releases(&IMAGES.node).map(|(version, _)| version).collect() }
            })
        })
    }

    fn release(&self) -> Result<Option<Version>, EcosystemError> {
        let Lockfile { manager, release, .. } = self.lockfile;
        let root = &self.project.root;
        match self.manifests.get(root).map_or(Err("packageManager"), |manifest| manifest.release(*manager, release.as_deref())) {
            Ok(version) => Ok(Some(version)),
            Err(_) if manager.is_part_of_node() => Ok(None),
            Err(field) => Err(EcosystemError::Unmanaged { path: PathBuf::from(join(root, MANIFEST)), manager: *manager, field }),
        }
    }

    // --- [PACKAGES]

    fn sources(&self) -> BTreeSet<&str> { self.reached.iter().filter_map(|package| package.folder()).collect() }

    fn builds(&self, folder: &str) -> bool { self.manifests.get(folder).is_some_and(|manifest| manifest.scripts.contains_key("build")) }

    fn build(&self, purpose: Purpose) -> Result<Option<Command>, EcosystemError> {
        let Self { project, lockfile, reached, .. } = self;
        let manager = lockfile.manager;
        let libraries = reached.iter().filter_map(|package| package.member()).filter(|folder| *folder != project.path && self.builds(folder)).collect();
        let libraries = lockfile.levels(libraries).into_iter().map(|level| {
            let folders = level.into_iter().map(in_repository).collect::<Vec<_>>();
            let folders = shlex::try_join(folders.iter().map(String::as_str))?;
            Ok(format!(r#"printf '%s\0' {folders} | xargs -0 -n 1 -P "$(nproc)" sh -ec 'cd "$1"; {manager} run build' sh"#))
        });
        let builds_application = purpose != Purpose::Development(Reaction::Reload) && self.builds(&project.path);
        let application = builds_application.then(|| Ok(format!("cd {} && {manager} run build", project.quoted()?)));
        let steps = libraries.chain(application).collect::<Result<Vec<_>, EcosystemError>>()?;
        Ok((!steps.is_empty()).then(|| Command::Shell(steps.join(" && "))))
    }

    fn links_after_copy(&self) -> bool {
        let Project { path, files, .. } = &self.project;
        let runs = |folder: &str| {
            let is_native = files.contains_key(&join(folder, "binding.gyp"));
            self.manifests.get(folder).is_some_and(|manifest| is_native || manifest.runs_on_install() || manifest.bin.is_some() && folder != path)
        };
        self.reached.iter().any(|package| matches!(package, Package::Copied(_))) || self.sources().into_iter().chain(self.lockfile.root()).any(runs)
    }

    // --- [INPUTS]

    fn installed(&self) -> Inputs {
        let Project { root, files, .. } = &self.project;
        let packed = self.reached.iter().filter_map(|package| if let Package::Packed(path) = package { Some(path) } else { None }).collect::<BTreeSet<_>>();
        let settings = self.files().filter(|(_, place)| is_vendored(place) || is_top_level(place) && role(place) == Some(Role::Dependency) && !place.ends_with(MANIFEST));
        let folders = self.lockfile.members().chain(self.sources()).chain([root.as_str()]);
        let reduced = folders.filter(|folder| !packed.iter().any(|path| Path::new(folder).starts_with(path))).filter_map(|folder| files.get_key_value(&join(folder, MANIFEST)));
        Inputs {
            paths: settings.map(|(file, _)| file).chain(packed.iter().copied()).cloned().collect(),
            texts: reduced.filter_map(|(file, bytes)| Some((file.clone(), without_scripts(bytes)?))).collect(),
            ..
        }
    }

    fn built(&self) -> Inputs {
        let configuration = self.files().filter(|(_, place)| is_top_level(place) && role(place).is_some_and(Role::is_manifest));
        let paths = configuration.map(|(file, _)| file.as_str()).chain(self.sources()).map(str::to_owned).collect();
        Inputs { paths, .. }.without(self.lockfile.members())
    }

    fn files(&self) -> impl Iterator<Item = (&'read String, &'read Path)> {
        let Project { root, files, .. } = &self.project;
        files.keys().filter_map(move |file| Some((file, Path::new(file).strip_prefix(root).ok()?)))
    }

    // --- [RELEASES]

    fn packaged(&self, packaging: Packaging, runtime: Option<&str>) -> (String, Vec<FileCopy>) {
        let Project { path, root, .. } = &self.project;
        let (command, application) = match packaging {
            Packaging::Deploy { command, folder } => (command, from_build(Selection::Whole(folder.to_owned()), &in_repository(path))),
            Packaging::Prune(command) => {
                let folders = self.lockfile.reached(&[Group::Production]).into_iter().filter_map(Package::folder).map(str::to_owned).collect::<BTreeSet<_>>();
                let files = if folders.contains(root) {
                    from_build(Selection::Whole(in_repository(root)), &in_repository(root))
                } else {
                    let shared = [MANIFEST, "node_modules"].map(|name| join(root, name));
                    from_build(Selection::Parts { root: in_repository(""), paths: folders.into_iter().chain(shared).collect() }, &in_repository(""))
                };
                (format!("mkdir -p node_modules && {command}"), files)
            }
        };
        (command, iter::once(application).chain(runtime.map(|program| from_build(Selection::Whole(program.to_owned()), program))).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

fn is_vendored(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "patch" || extension == "cjs" && path.iter().any(|folder| folder == ".yarn")) }

fn is_top_level(path: &Path) -> bool { path.parent() == Some(Path::new("")) }

pub(super) fn role(path: &Path) -> Option<Role> {
    let name = path.file_name()?.to_str()?;
    match name.rsplit_once('.')? {
        _ if is_vendored(path) || PackageManager::LOCKFILES.iter().any(|(lockfile, _)| *lockfile == name) => Some(Role::Dependency),
        ("package", "json") | ("pnpm-workspace", "yaml") | ("", "npmrc") | (".yarnrc", "yml") | ("bunfig", "toml") | (".pnpmfile" | ".npm-extension", "ts" | "mts" | "cts" | "js" | "mjs" | "cjs") =>
            Some(Role::Dependency),
        (stem, "json" | "jsonc") if stem == "tsconfig" || stem.starts_with("tsconfig.") => Some(Role::Configuration),
        (_, "json" | "jsonc" | "ts" | "mts" | "cts" | "tsx" | "js" | "mjs" | "cjs" | "jsx") => Some(Role::Source),
        _ => None,
    }
}

fn without_scripts(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut manifest = decode::<Map<String, Value>>(MANIFEST, bytes).ok()?;
    manifest.remove("scripts");
    serde_json::to_vec(&manifest).ok()
}

// --- [RECIPES]

pub(super) fn runnable(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<Runnable>, EcosystemError> {
    let folder = Path::new(path).parent().unwrap_or_else(|| Path::new(""));
    let manifest = Manifest::read(files, folder.to_str().unwrap_or_default())?;
    let server = folder.join("server.js");
    let runnable = manifest.scripts.get("start").is_some_and(|script| !script.trim().is_empty()) || files.contains_key(server.to_str().unwrap_or_default());
    runnable
        .then(|| {
            let application = Application { project: manifest.name, ecosystem: Ecosystem::Node { folder: folder.to_owned(), .. }, .. };
            read(&application, Purpose::Release, folder, false, files).map(|_| Runnable { application, entry: None })
        })
        .transpose()
}

pub(super) fn read(application: &Application, purpose: Purpose, folder: &Path, include_root: bool, files: &BTreeMap<String, Vec<u8>>) -> Result<Recipe, EcosystemError> {
    let ranks: [&[_]; 1] = [&PackageManager::LOCKFILES];
    let (project, marker) = Project::locked(folder, &ranks, files)?;
    let lockfile = Lockfile::read(&project, include_root, &marker)?;
    let workspace = Workspace::new(project, &lockfile)?;
    let Commands { package, environment, downloads, install, link, packaging, runtime } = Commands::new(&workspace)?;
    let toolchain = Toolchain::new(application, &workspace.project, workspace.images(application)?, workspace.release()?, downloads)?;

    let installer = toolchain.package_manager.as_ref().map(|release| toolchain.run(format!("npm install --global --force --allow-scripts={package} {package}@{release}")));
    let environment = (!environment.is_empty()).then_some(Instruction::Environment(environment));
    let dependencies = Step { inputs: workspace.installed(), instructions: vec![toolchain.run(install)] };

    let link = workspace.links_after_copy().then(|| toolchain.run(link));
    let command = application.custom(purpose).map_or_else(|| workspace.build(purpose), |command| Ok(Some(command)))?;
    let build = Step { inputs: workspace.built(), instructions: link.into_iter().chain(command.into_iter().flat_map(|command| toolchain.build(command))).collect() };

    let program = match purpose {
        Purpose::Release => {
            let (command, files) = workspace.packaged(packaging, runtime);
            Program::Runtime { packaging: vec![toolchain.run(command)], environment: Vec::new(), files }
        }
        Purpose::Development(_) => Program::Workspace { environment: Vec::new() },
    };
    let output = in_repository(&workspace.project.path);
    Ok(Recipe { setup: installer.into_iter().chain(environment).collect(), dependencies, build, toolchain, folder: Some(output.clone()), output, program, .. })
}
