// --- [MODULES] -------------------------------------------------------------------------

pub(super) mod lockfile;

use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use itertools::Itertools;
use nodejs_semver::{Range, Version};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value};
use serde_with::{MapSkipError, OneOrMany, serde_as};

use self::lockfile::{Locations, Lockfile, PackageManager, Target};
use crate::development::Reaction;
use crate::ecosystems::{Application, BaseImages, BuildInputs, Ecosystem, EcosystemError, IMAGES, Inputs, Project, decode, in_repository, join, join_within, reachable_from, releases};
use crate::image::dockerfile::{Command, FileCopy, Instruction, Selection};
use crate::image::recipe::{Program, Purpose, Recipe, Toolchain, dependencies};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const MANIFEST: &str = "package.json";
const SETTINGS: [&str; 4] = ["pnpm-workspace.yaml", ".npmrc", ".yarnrc.yml", "bunfig.toml"];
const HOOKS: [&str; 2] = [".pnpmfile", ".npm-extension"];
const LIFECYCLE: [&str; 6] = ["preinstall", "install", "postinstall", "preprepare", "prepare", "postprepare"];
const BUN: &str = "/usr/local/bin/bun";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MANIFESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Development,
    Production,
}

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Manifest {
    name: String,
    bin: Option<IgnoredAny>,
    engines: Engines,
    dev_engines: DevEngines,
    package_manager: Option<String>,
    scripts: BTreeMap<String, String>,
    dependencies: BTreeMap<String, String>,
    dev_dependencies: BTreeMap<String, String>,
    optional_dependencies: BTreeMap<String, String>,
    peer_dependencies: BTreeMap<String, String>,
    #[serde_as(as = "MapSkipError<_, _>")]
    overrides: BTreeMap<String, String>,
    #[serde_as(as = "MapSkipError<_, _>")]
    resolutions: BTreeMap<String, String>,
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
        let (named, exact) = (manager.to_string(), |version: &str| version.split('+').next()?.parse::<Version>().ok());
        let (field, release) = match &*self.dev_engines.package_manager {
            [] => {
                let pinned = self.package_manager.as_deref().and_then(|pinned| pinned.split_once('@'));
                ("packageManager", pinned.filter(|(name, _)| *name == named).and_then(|(_, version)| exact(version)))
            }
            engines => {
                let version = engines.iter().find(|engine| engine.name == named).and_then(|engine| engine.version.as_deref());
                let locked = |range: Range| recorded.and_then(exact).filter(|release| range.satisfies(release));
                ("devEngines.packageManager", version.and_then(|version| locked(Range::parse(version).ok()?).or_else(|| exact(version))))
            }
        };
        release.ok_or(field)
    }

    fn specifiers(&self, scope: Scope) -> impl Iterator<Item = (&String, &String)> {
        let released = [&self.dependencies, &self.optional_dependencies, &self.peer_dependencies, &self.overrides, &self.resolutions];
        released.into_iter().chain((scope == Scope::Development).then_some(&self.dev_dependencies)).flatten()
    }

    fn runs_on_install(&self) -> bool { LIFECYCLE.iter().any(|script| self.scripts.contains_key(*script)) }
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Local {
    Linked(String),
    Copied(String),
    Locked(String),
}

impl Local {
    fn folder(&self) -> Option<&str> {
        match self {
            Self::Linked(path) | Self::Copied(path) => Some(path),
            Self::Locked(_) => None,
        }
    }

    fn locked(&self) -> Option<&str> {
        match self {
            Self::Locked(path) => Some(path),
            Self::Linked(_) | Self::Copied(_) => None,
        }
    }
}

struct Workspace<'files> {
    project: Project<'files>,
    manager: PackageManager,
    manager_version: Option<String>,
    members: BTreeSet<String>,
    copied: BTreeSet<String>,
    manifests: BTreeMap<String, Manifest>,
    folders: BTreeMap<String, String>,
    names: BTreeMap<String, String>,
    locations: Locations,
    installs_root: bool,
}

impl<'files> Workspace<'files> {
    fn read(folder: &Path, include_root: bool, files: &'files BTreeMap<String, Vec<u8>>) -> Result<Self, EcosystemError> {
        let ranks: [&[_]; 1] = [&PackageManager::LOCKFILES];
        let (project, marker) = Project::locate(folder, &ranks, files)?;
        let marker = marker.ok_or_else(|| project.unlocked(&ranks))?;
        let manager = marker.tool;
        let Lockfile { members, copied, names, overrides, manager_version, locations } = Lockfile::read(&marker)?;

        let placed = |path: &String| join_within(&project.root, path);
        let members = members.iter().map(placed).collect::<Result<BTreeSet<_>, _>>()?;
        let copied = copied.iter().map(placed).collect::<Result<_, _>>()?;
        members.contains(&project.path).ok_or_else(|| project.unlisted())?;
        let manifest = |at: &String| match Manifest::read(files, at) {
            Err(fault) if [&project.path, &project.root].contains(&at) => Some(Err(fault)),
            read => read.ok().map(|manifest| Ok((at.clone(), manifest))),
        };
        let mut manifests = members.iter().filter_map(manifest).collect::<Result<BTreeMap<_, _>, _>>()?;
        let recorded = names.iter().map(|(at, name)| Ok((name.clone(), placed(at)?)));
        let declared = manifests.iter().map(|(at, manifest)| Ok((manifest.name.clone(), at.clone())));
        let folders = recorded.chain(declared).collect::<Result<_, EcosystemError>>()?;
        manifests.entry(project.root.clone()).or_default().overrides.extend(overrides);

        let installs_root = manager != PackageManager::Pnpm || project.member().is_none() || include_root;
        Ok(Self { project, manager, manager_version, members, copied, manifests, folders, names, locations, installs_root })
    }

    fn images(&self, application: &Application) -> Result<BaseImages, EcosystemError> {
        let Project { path, root, .. } = &self.project;
        let engine = [path, root].into_iter().find_map(|at| Some((join(at, MANIFEST), self.manifests.get(at)?.node()?)));
        application.images(|| {
            let image = releases::<Version>(&IMAGES.node).rev().find(|(version, _)| engine.as_ref().is_none_or(|(_, range)| range.satisfies(version)));
            image.map(|(_, image)| [image, image]).ok_or_else(|| {
                let (manifest, range) = engine.unwrap_or_else(|| (MANIFEST.to_owned(), Range::any()));
                EcosystemError::Unsatisfied { path: PathBuf::from(manifest), range: Box::new(range), offered: releases(&IMAGES.node).map(|(version, _)| version).collect() }
            })
        })
    }

    fn release(&self) -> Result<Option<Version>, EcosystemError> {
        let root = &self.project.root;
        match self.manifests.get(root).map_or(Err("packageManager"), |manifest| manifest.release(self.manager, self.manager_version.as_deref())) {
            Ok(version) => Ok(Some(version)),
            Err(_) if self.manager == PackageManager::Npm => Ok(None),
            Err(field) => Err(EcosystemError::Unmanaged { path: PathBuf::from(join(root, MANIFEST)), manager: self.manager, field }),
        }
    }

    // --- [DEPENDENCIES]

    fn reached(&self, scope: Scope) -> Result<BTreeMap<Local, Vec<Local>>, EcosystemError> {
        let Project { path, root, .. } = &self.project;
        let tools = self.project.member().filter(|_| self.installs_root).map(|_| self.locals(root, scope)).transpose()?;
        let start = iter::once(Local::Linked(path.clone())).chain(tools.into_iter().flatten());
        reachable_from(start, |local| local.folder().map_or_else(|| Ok(Vec::new()), |at| self.locals(at, scope)))
    }

    fn locals(&self, at: &str, scope: Scope) -> Result<Vec<Local>, EcosystemError> {
        let manifest = match self.manifests.get(at) {
            Some(manifest) => manifest,
            None if self.members.contains(at) => return Manifest::read(self.project.files, at).map(|_| Vec::new()),
            None => return Ok(Vec::new()),
        };
        let importer = match Path::new(at).strip_prefix(&self.project.root).ok().and_then(Path::to_str) {
            Some("") => ".",
            Some(member) => member,
            None => return Ok(Vec::new()),
        };
        let declared = manifest.specifiers(scope).filter_map(|(name, specifier)| self.declared((at, importer), manifest, name, specifier));
        declared.chain((scope == Scope::Development).then(|| self.recorded(at, importer)).into_iter().flatten()).collect()
    }

    fn declared(&self, (at, importer): (&str, &str), owner: &Manifest, name: &str, specifier: &str) -> Option<Result<Local, EcosystemError>> {
        let scheme = scheme(specifier);
        let resolved = |specifier: &str| match self.locations.resolve(importer, &owner.name, name, specifier) {
            Some(Target::Workspace(path)) => Some(join_within(&self.project.root, path)),
            Some(Target::External) => None,
            None => self.folders.get(name).filter(|_| scheme.is_none()).cloned().map(Ok),
        };
        let folder = match scheme {
            Some(("file", path)) => return Some(join_within(at, path).map(|path| self.file(path))),
            Some(("link" | "portal", path)) => Some(join_within(at, path)),
            Some(("workspace", path)) => self.member(at, name, path),
            Some(("npm", range)) if self.manager == PackageManager::Yarn => resolved(range),
            None if !specifier.contains('/') => resolved(specifier),
            Some(_) | None => None,
        };
        folder.map(|folder| folder.map(|path| self.linked(path)))
    }

    fn recorded<'workspace>(&'workspace self, at: &'workspace str, importer: &str) -> impl Iterator<Item = Result<Local, EcosystemError>> + use<'workspace, 'files> {
        let root = self.project.root.as_str();
        let direct = self.locations.importer(importer).into_iter().flatten().map(|(name, location)| (at, name, location));
        let recorded = reachable_from(direct, |&(_, name, location)| {
            let snapshot = self.locations.snapshot(name, location);
            Ok::<_, !>(snapshot.into_iter().flatten().map(|(dependency, resolution)| (root, dependency, resolution)).collect())
        });
        recorded.into_ok().into_keys().filter_map(move |(base, name, location)| {
            let (scheme, path) = location.split_once(':')?;
            match scheme {
                "file" => Some(join_within(root, path.split_once('(').map_or(path, |(path, _)| path)).map(|path| self.file(path))),
                "link" => Some(join_within(base, path).map(|path| self.linked(path))),
                "workspace" => self.member(base, name, path).map(|folder| folder.map(|path| self.linked(path))),
                _ => None,
            }
        })
    }

    fn member(&self, at: &str, name: &str, range: &str) -> Option<Result<String, EcosystemError>> {
        match range {
            path if path.starts_with('.') => Some(join_within(at, path)),
            alias => self.folders.get(alias.rsplit_once('@').map_or(name, |(name, _)| name)).cloned().map(Ok),
        }
    }

    fn linked(&self, path: String) -> Local { if self.copied.contains(&path) { Local::Copied(path) } else { Local::Linked(path) } }

    fn file(&self, path: String) -> Local {
        let is_folder = self.members.contains(&path) || self.project.files.contains_key(&join(&path, MANIFEST));
        match self.manager {
            PackageManager::Pnpm | PackageManager::Bun if is_folder => Local::Copied(path),
            PackageManager::Npm if is_folder => Local::Linked(path),
            PackageManager::Pnpm | PackageManager::Bun | PackageManager::Npm | PackageManager::Yarn => Local::Locked(path),
        }
    }

    // --- [COMMANDS]

    fn commands(&self, reached: &BTreeMap<Local, Vec<Local>>, builds: impl Fn(&str) -> bool) -> Result<Commands, EcosystemError> {
        let member = self.project.member();
        let ordered = self.dependencies_first(reached)?;
        let each = |run: &str| ordered.iter().filter(|(at, _)| builds(at)).map(|(_, folder)| format!("{run}{folder} run build")).join(" && ");
        Ok(match self.manager {
            PackageManager::Pnpm => {
                let app = format!("./{}", member.unwrap_or_default());
                let quoted = |filter: String| shlex::try_quote(&filter).map(Cow::into_owned);
                let (scope, others) = (quoted(format!("{{{app}}}"))?, quoted(format!("!{{{app}}}"))?);
                let [root, tools] = if self.installs_root { ["--filter '{.}' ", "--filter '{.}^...' "] } else { [""; 2] };
                let install = format!("pnpm install {root}{tools}--filter {scope}... --frozen-lockfile");
                let libraries = ordered.iter().any(|(at, _)| *at != self.project.path && builds(at));
                let libraries = libraries.then(|| format!("pnpm {tools}--filter {scope}^... --filter {others} run --if-present build"));
                let own = builds(&self.project.path).then(|| format!("pnpm --filter {scope} run build"));
                let (prune, released) = match member {
                    None => ("pnpm prune --prod --ignore-scripts --config.confirm-modules-purge=false".to_owned(), in_repository(&self.project.path)),
                    Some(_) => {
                        let deploy = "--prod --config.deploy-all-files=true --config.inject-workspace-packages=true deploy /out --prefer-offline";
                        (format!("pnpm --filter {} {deploy}", shlex::try_quote(&app)?), "/out".to_owned())
                    }
                };
                let link = format!("{install} --prefer-offline --config.optimistic-repeat-install=false");
                let environment = [
                    ("PNPM_CONFIG_NPMRC_AUTH_FILE", join(&in_repository(&self.project.root), ".npmrc")),
                    ("PNPM_CONFIG_PM_ON_FAIL", "ignore".to_owned()),
                    ("PNPM_CONFIG_VIRTUAL_STORE_TYPE", "project".to_owned()),
                ];
                Commands {
                    environment: environment.into(),
                    downloads: &["/root/.local/share/pnpm/store", "/root/.npm"],
                    install,
                    link,
                    build: libraries.into_iter().chain(own).join(" && "),
                    prune,
                    released: Some(released),
                }
            }
            PackageManager::Bun => {
                let install = format!("bun install --frozen-lockfile --filter ./{}", ordered.iter().format_with("", |(_, folder), write| write(&format_args!(" --filter {folder}"))));
                let names = ordered.iter().filter_map(|(at, _)| Some(self.manifests.get(*at)?.name.as_str())).filter(|name| !name.is_empty());
                let links = shlex::try_join(names.map(|name| join("node_modules", name)).collect::<Vec<_>>().iter().map(String::as_str))?;
                let link = format!("rm -f {links} && {install}");
                Commands { downloads: &["/root/.bun/install/cache", "/root/.npm"], install, link, build: each("bun --cwd="), prune: "mkdir -p node_modules && bun prune --production".to_owned(), .. }
            }
            PackageManager::Yarn => {
                let named = |at: &str| Ok::<_, EcosystemError>(shlex::try_quote(self.names.get(at).ok_or_else(|| self.project.unlisted())?)?);
                let (root, app) = (named(".")?, named(member.unwrap_or("."))?);
                let link = format!("yarn workspaces focus {root} {app}");
                let others = if builds(&self.project.path) { String::new() } else { format!(" --exclude {app}") };
                let environment = [("YARN_ENABLE_GLOBAL_CACHE", "1"), ("YARN_ENABLE_TELEMETRY", "0"), ("YARN_NODE_LINKER", "node-modules")];
                Commands {
                    environment: environment.map(|(name, value)| (name, value.to_owned())).into(),
                    downloads: &["/root/.yarn/berry", "/root/.npm"],
                    install: format!("yarn install --immutable --mode=skip-build && {link}"),
                    link,
                    build: format!("yarn workspaces foreach --recursive --parallel --topological-dev --from {app}{others} run build"),
                    prune: format!("mkdir -p node_modules && yarn workspaces focus --production {app}"),
                    ..
                }
            }
            PackageManager::Npm => {
                let app = member.map(shlex::try_quote).transpose()?.map_or_default(|at| format!(" --workspace {at}"));
                let selected = format!("--no-audit --no-fund --include-workspace-root{app}");
                Commands {
                    downloads: &["/root/.npm"],
                    install: format!("npm ci {selected}"),
                    link: format!("npm install --prefer-offline --no-save {selected}"),
                    build: each("npm --prefix "),
                    prune: format!("mkdir -p node_modules && npm prune --omit=dev --ignore-scripts {selected}"),
                    ..
                }
            }
        })
    }

    fn dependencies_first<'reached>(&self, reached: &'reached BTreeMap<Local, Vec<Local>>) -> Result<Vec<(&'reached str, String)>, EcosystemError> {
        let members = reached.keys().filter_map(|local| Some((local, local.folder().filter(|at| self.manifests.contains_key(*at))?)));
        let depth = |local: &Local| reachable_from([local.clone()], |local| Ok::<_, !>(reached.get(local).cloned().unwrap_or_default())).into_ok().len();
        let ordered = members.sorted_by_cached_key(|(local, at)| (depth(local), *at)).map(|(_, at)| at).unique();
        let within = ordered.filter_map(|at| Some((at, Path::new(at).strip_prefix(&self.project.root).ok()?)));
        within.map(|(at, folder)| Ok((at, shlex::try_quote(&format!("./{}", folder.display()))?.into_owned()))).collect()
    }

    fn copies(&self, released: Option<String>) -> Result<Vec<FileCopy>, EcosystemError> {
        let Project { path, root, .. } = &self.project;
        let copy = |files, to| FileCopy { from: "build".to_owned(), files, to };
        let app = match released {
            Some(folder) => copy(Selection::Whole(folder), in_repository(path)),
            None => {
                let reached = self.reached(Scope::Production)?;
                let folders = reached.keys().filter_map(Local::folder).map(str::to_owned).collect::<BTreeSet<_>>();
                if folders.contains(root) {
                    copy(Selection::Whole(in_repository(root)), in_repository(root))
                } else {
                    let shared = [MANIFEST, "node_modules"].map(|name| join(root, name));
                    copy(Selection::Parts { root: in_repository(""), paths: folders.into_iter().chain(shared).collect() }, in_repository(""))
                }
            }
        };
        let runtime = (self.manager == PackageManager::Bun).then(|| copy(Selection::Whole(BUN.to_owned()), BUN.to_owned()));
        Ok(iter::once(app).chain(runtime).collect())
    }
}

struct Commands {
    environment: Vec<(&'static str, String)> = Vec::new(),
    downloads: &'static [&'static str],
    install: String,
    link: String,
    build: String,
    prune: String,
    released: Option<String> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn scheme(specifier: &str) -> Option<(&str, &str)> {
    match Path::new(specifier).components().next() {
        Some(Component::CurDir | Component::ParentDir | Component::RootDir) => Some(("file", specifier)),
        _ => specifier.split_once(':'),
    }
}

// --- [FILES]

pub(super) fn is_source(path: &Path) -> bool { matches!(path.extension().and_then(OsStr::to_str), Some("json" | "jsonc" | "ts" | "mts" | "cts" | "tsx" | "js" | "mjs" | "cjs" | "jsx")) }

pub(super) fn is_input(path: &Path) -> bool {
    is_dependency_input(path) || is_named(path, |name| name.starts_with("tsconfig.")) && matches!(path.extension().and_then(OsStr::to_str), Some("json" | "jsonc"))
}

pub(super) fn is_dependency_input(path: &Path) -> bool { is_vendored(path) || is_setting(path) || is_named(path, |name| name == MANIFEST) }

fn is_vendored(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "patch" || extension == "cjs" && path.iter().any(|folder| folder == ".yarn")) }

fn is_setting(path: &Path) -> bool {
    let is_hook = path.file_stem().and_then(OsStr::to_str).is_some_and(|name| HOOKS.contains(&name)) && is_source(path);
    is_hook || is_named(path, |name| SETTINGS.contains(&name) || PackageManager::LOCKFILES.iter().any(|(lockfile, _)| *lockfile == name))
}

fn is_named(path: &Path, accepts: impl FnOnce(&str) -> bool) -> bool { path.file_name().and_then(OsStr::to_str).is_some_and(accepts) }

fn without_scripts(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut manifest = decode::<Map<String, Value>>(MANIFEST, bytes).ok()?;
    manifest.remove("scripts");
    serde_json::to_vec(&manifest).ok()
}

// --- [INPUTS]

pub(super) fn runnable(path: &str, folder: &Path, bytes: &[u8], files: &BTreeMap<String, Vec<u8>>) -> Result<Option<Application>, EcosystemError> {
    let manifest = decode::<Manifest>(path, bytes)?;
    let server = folder.join("server.js");
    let runnable = manifest.scripts.get("start").is_some_and(|script| !script.trim().is_empty()) || files.contains_key(server.to_str().unwrap_or_default());
    runnable
        .then(|| {
            let application = Application { project: manifest.name, ecosystem: Ecosystem::Node { folder: folder.to_owned(), .. }, .. };
            read(&application, Purpose::Release, folder, false, files).map(|_| application)
        })
        .transpose()
}

pub(super) fn read(application: &Application, purpose: Purpose, folder: &Path, include_root: bool, files: &BTreeMap<String, Vec<u8>>) -> Result<BuildInputs, EcosystemError> {
    let workspace = Workspace::read(folder, include_root, files)?;
    let reached = workspace.reached(Scope::Development)?;
    let Workspace { project: Project { root, path, .. }, manager, members, manifests, installs_root, .. } = &workspace;
    let sources = reached.keys().filter_map(Local::folder).map(str::to_owned).collect::<BTreeSet<_>>();

    let includes_app = purpose != Purpose::Development(Reaction::Reload);
    let builds = |at: &str| (includes_app || at != path) && manifests.get(at).is_some_and(|manifest| manifest.scripts.contains_key("build"));
    let Commands { environment, downloads, install, link, build, prune, released } = workspace.commands(&reached, builds)?;
    let toolchain = Toolchain::new(application, workspace.images(application)?, workspace.release()?, downloads)?;

    let package = match manager {
        PackageManager::Yarn => "@yarnpkg/cli-dist".to_owned(),
        PackageManager::Pnpm | PackageManager::Bun | PackageManager::Npm => manager.to_string(),
    };
    let setup = toolchain.package_manager.as_ref().map(|release| toolchain.run(format!("npm install --global --force --allow-scripts={package} {package}@{release}")));
    let environment = (!environment.is_empty()).then_some(Instruction::Environment(environment));
    let installing = [Instruction::Folder(in_repository(root)), dependencies(), toolchain.run(install)];

    let runs_on_install = |at: &String| {
        let native = files.contains_key(&join(at, "binding.gyp"));
        manifests.get(at).is_some_and(|manifest| native || manifest.runs_on_install() || manifest.bin.is_some() && at != path)
    };
    let is_linked = reached.keys().any(|local| matches!(local, Local::Copied(_))) || sources.iter().chain(installs_root.then_some(root)).any(runs_on_install);
    let command = application.custom().filter(|_| includes_app).or_else(|| sources.iter().any(|at| builds(at)).then_some(Command::Shell(build)));
    let compiling = command.map(|command| toolchain.build(application, root, command, &[])).transpose()?;
    let (package, copies) = match purpose {
        Purpose::Release => (vec![toolchain.run(prune)], workspace.copies(released)?),
        Purpose::Development(_) => (Vec::new(), Vec::new()),
    };
    let recipe = Recipe {
        program: Program::Workspace,
        workspace: setup.into_iter().chain(environment).chain(installing).collect(),
        build: is_linked.then(|| toolchain.run(link)).into_iter().chain(compiling.into_iter().flatten()).collect(),
        package,
        output: in_repository(path),
        copies,
        ..
    };

    let locked = reached.keys().filter_map(Local::locked).map(str::to_owned).collect::<BTreeSet<_>>();
    let below_root = |is_wanted: fn(&Path) -> bool| files.keys().filter(move |file| Path::new(file).strip_prefix(root).is_ok_and(is_wanted)).cloned();
    let is_reduced = |at: &&String| !locked.iter().any(|folder| Path::new(at).starts_with(folder));
    let reduced = members.iter().chain(&sources).chain([root]).filter(is_reduced).filter_map(|at| files.get_key_value(&join(at, MANIFEST)));
    let texts = reduced.filter_map(|(file, bytes)| Some((file.clone(), without_scripts(bytes)?))).collect();
    let settings = below_root(|file| is_vendored(file) || is_setting(file) && file.parent() == Some(Path::new("")));
    let configuration = below_root(|file| is_input(file) && file.parent() == Some(Path::new(""))).collect();
    let omitted = BuildInputs::omitted(members.iter().map(String::as_str), &sources);
    Ok(BuildInputs {
        root: root.clone(),
        toolchain,
        dependencies: Inputs { paths: settings.chain(locked.iter().cloned()).collect(), texts },
        build: Inputs { paths: configuration, .. },
        sources,
        omitted,
        recipe,
        ..
    })
}
