// --- [MODULES] -------------------------------------------------------------------------

pub(super) mod lockfile;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use itertools::Itertools;
use nodejs_semver::{Range, Version};
use serde::Deserialize;
use serde_with::{MapSkipError, OneOrMany, serde_as};

use self::lockfile::{Locations, Lockfile, PackageManager, Target};
use crate::ecosystems::{Application, BaseImages, BuildInputs, Ecosystem, EcosystemError, IMAGES, Workspace, decode, in_repository, join, join_within, reachable_from, releases};
use crate::image::dockerfile::{Steps, cache_mount, copy, escaped, gather};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const MANIFEST: &str = "package.json";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MANIFESTS]

#[serde_as]
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Manifest {
    name: String,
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
    fn node(&self) -> Option<Range> {
        let runtime = || self.dev_engines.runtime.iter().find(|runtime| runtime.name == "node");
        self.engines.node.clone().or_else(|| Range::parse(runtime()?.version.as_deref()?).ok())
    }

    fn release(&self, manager: PackageManager, recorded: Option<&str>) -> Result<Version, &'static str> {
        let (named, exact) = (manager.to_string(), |version: &str| version.split('+').next()?.parse::<Version>().ok());
        let (field, release) = match &*self.dev_engines.package_manager {
            [] => {
                let stated = self.package_manager.as_deref().and_then(|stated| stated.split_once('@'));
                ("packageManager", stated.filter(|(name, _)| *name == named).and_then(|(_, version)| exact(version)))
            }
            engines => {
                let version = engines.iter().find(|engine| engine.name == named).and_then(|engine| engine.version.as_deref());
                let locked = |range: Range| recorded.and_then(exact).filter(|release| range.satisfies(release));
                ("devEngines.packageManager", version.and_then(|version| locked(Range::parse(version).ok()?).or_else(|| exact(version))))
            }
        };
        release.ok_or(field)
    }

    fn dependency_specs(&self, production_only: bool) -> impl Iterator<Item = (&String, &String)> {
        let kept = [&self.dependencies, &self.optional_dependencies, &self.peer_dependencies, &self.overrides, &self.resolutions];
        kept.into_iter().chain((!production_only).then_some(&self.dev_dependencies)).flatten()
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

// --- [PROJECT]

struct Project<'held> {
    workspace: Workspace<'held>,
    manager: PackageManager,
    release: Option<Version>,
    images: BaseImages,
    members: BTreeMap<String, Manifest>,
    unavailable: BTreeSet<String>,
    members_by_name: BTreeMap<String, String>,
    yarn_workspace_names: BTreeMap<String, String>,
    locations: Locations,
    installs_root: bool,
}

impl<'held> Project<'held> {
    fn new(application: &Application, folder: &Path, held: &'held BTreeMap<String, Vec<u8>>) -> Result<Self, EcosystemError> {
        let (workspace, lock) = Workspace::locked(folder, &PackageManager::LOCKFILES, held)?;
        let (manager, Lockfile { members, names, overrides, manager_version, locations }) = (lock.tool, Lockfile::read(&lock)?);
        let installs_root = manager != PackageManager::Pnpm || workspace.member().is_none() || matches!(application.ecosystem, Ecosystem::Node { include_workspace_root: true, .. });
        let member = |at: String| {
            let at = join_within(&workspace.root, at)?;
            let path = join(&at, MANIFEST);
            let manifest = held.get(&path).ok_or_else(|| EcosystemError::malformed(&path)("package manifest is absent from the source")).and_then(|bytes| decode::<Manifest>(&path, bytes));
            match manifest {
                Ok(manifest) => Ok(Ok((at, manifest))),
                Err(fault) if at == workspace.folder || at == workspace.root => Err(fault),
                Err(fault) => Ok(Err((at, fault))),
            }
        };
        let (mut members, faults): (BTreeMap<_, _>, BTreeMap<_, _>) = members.into_iter().map(member).process_results(|entries| entries.partition_result())?;
        members.contains_key(&workspace.folder).ok_or_else(|| workspace.unlisted())?;
        let locked_names = names.iter().map(|(at, name)| Ok((name.clone(), join_within(&workspace.root, at)?)));
        let declared = members.iter().map(|(at, manifest)| Ok((manifest.name.clone(), at.clone())));
        let members_by_name = locked_names.chain(declared).collect::<Result<_, EcosystemError>>()?;
        let engine = [&workspace.folder, &workspace.root].into_iter().find_map(|at| Some((join(at, MANIFEST), members.get(at)?.node()?)));
        let images = application.images(|| {
            let image = releases::<Version>(&IMAGES.node).rev().find(|(version, _)| engine.as_ref().is_none_or(|(_, range)| range.satisfies(version)));
            image.map(|(_, image)| [image, image]).ok_or_else(|| {
                let (path, range) = engine.unwrap_or_else(|| (MANIFEST.to_owned(), Range::any()));
                EcosystemError::Unsatisfied { path: PathBuf::from(path), range: Box::new(range), offered: releases(&IMAGES.node).map(|(version, _)| version).collect() }
            })
        })?;
        let root = members.entry(workspace.root.clone()).or_default();
        root.overrides.extend(overrides);
        let release = match root.release(manager, manager_version.as_deref()) {
            Ok(version) => Some(version),
            Err(_) if manager == PackageManager::Npm => None,
            Err(field) => return Err(EcosystemError::Unmanaged { path: PathBuf::from(join(&workspace.root, MANIFEST)), manager, field }),
        };
        let unavailable = faults.keys().cloned().collect();
        let project = Self { workspace, manager, release, images, members, unavailable, members_by_name, yarn_workspace_names: names, locations, installs_root };
        let reached = (!faults.is_empty()).then(|| project.reachable_members(false)).transpose()?;
        faults.into_iter().find_map(|(at, fault)| reached.as_ref().is_some_and(|reached| reached.contains(&at)).then_some(fault)).map_or(Ok(project), Err)
    }

    fn relative<'path>(&self, at: &'path str) -> Option<&'path str> {
        Some(match Path::new(at).strip_prefix(&self.workspace.root).ok()?.to_str()? {
            "" => ".",
            member => member,
        })
    }

    fn locked_paths<'project>(&'project self, at: &'project str) -> impl Iterator<Item = Result<String, EcosystemError>> + 'project {
        let direct = self.relative(at).and_then(|path| self.locations.importer(path)).into_iter().flatten().map(|(name, location)| (at, name, location));
        let root = self.workspace.root.as_str();
        let dependencies = reachable_from(direct, |&(_, name, location)| {
            let snapshot = self.locations.snapshot(name, location);
            Ok::<_, !>(snapshot.into_iter().flatten().map(|(dependency, resolution)| (root, dependency, resolution)).collect())
        })
        .into_ok();
        dependencies.into_iter().filter_map(move |(base, name, location)| {
            let (scheme, path) = location.split_once(':')?;
            match scheme {
                "link" => Some(join_within(base, path)),
                "file" => Some(join_within(root, path.split_once('(').map_or(path, |(path, _)| path))),
                "workspace" => self.workspace_path(base, name, path),
                _ => None,
            }
        })
    }

    fn workspace_path(&self, at: &str, name: &str, stated: &str) -> Option<Result<String, EcosystemError>> {
        match stated {
            path if path.starts_with('.') => Some(join_within(at, path)),
            alias => self.members_by_name.get(alias.rsplit_once('@').map_or(name, |(name, _)| name)).cloned().map(Ok),
        }
    }

    fn local_dependencies(&self, at: &str, production_only: bool) -> Result<Vec<String>, EcosystemError> {
        let member = |path: Result<String, EcosystemError>| path.map(|path| (self.members.contains_key(&path) || self.unavailable.contains(&path)).then_some(path)).transpose();
        let (Some(manifest), Some(relative)) = (self.members.get(at), self.relative(at)) else { return Ok(Vec::new()) };
        let locked = self.locations.importer(relative);
        let folder = |(name, stated): (&String, &String)| {
            let spec = dependency(stated);
            let named = |specifier: &str| match self.locations.named(relative, &manifest.name, name, specifier) {
                Some(Target::Workspace(path)) => Some(join_within(&self.workspace.root, path)),
                None if spec.is_none() => self.members_by_name.get(name).cloned().map(Ok),
                Some(Target::External) | None => None,
            };
            match spec {
                Some(("link" | "portal", path)) => Some(join_within(at, path)),
                Some(("file", path)) => member(join_within(at, path)),
                Some(("workspace", path)) => self.workspace_path(at, name, path),
                Some(("npm", range)) if self.manager == PackageManager::Yarn => named(range),
                None if !stated.contains('/') && locked.is_none_or(|entries| !entries.contains_key(name)) => named(stated),
                _ => None,
            }
        };
        let actual = (!production_only).then(|| self.locked_paths(at));
        manifest.dependency_specs(production_only).filter_map(folder).chain(actual.into_iter().flatten().filter_map(member)).collect()
    }

    fn reachable_members(&self, production_only: bool) -> Result<BTreeSet<String>, EcosystemError> {
        let tools = self.installs_root && self.workspace.member().is_some();
        let root = tools.then(|| self.local_dependencies(&self.workspace.root, production_only)).transpose()?.into_iter().flatten();
        let start = iter::chain([self.workspace.folder.clone()], root);
        reachable_from(start, |at| self.local_dependencies(at, production_only))
    }

    fn dependencies_first(&self) -> Result<Vec<String>, EcosystemError> {
        let below = |at: String| Ok::<_, EcosystemError>((reachable_from([at.clone()], |at| self.local_dependencies(at, false))?.len(), at));
        let ordered = self.reachable_members(false)?.into_iter().filter(|at| self.members.contains_key(at)).map(below).collect::<Result<BTreeSet<_>, _>>()?;
        let within = ordered.iter().filter_map(|(_, at)| Path::new(at).strip_prefix(&self.workspace.root).ok());
        within.map(|at| Ok(shlex::try_quote(&format!("./{}", at.display()))?.into_owned())).collect()
    }

    fn copy_runtime(&self) -> Result<String, EcosystemError> {
        let (root, released) = (&self.workspace.root, self.reachable_members(true)?);
        if released.contains(root) {
            return Ok(copy("build", &in_repository(root), &join("/app", root)));
        }
        let common = [MANIFEST, "node_modules"].map(|name| join(root, name));
        Ok(gather("build", &in_repository(""), released.iter().chain(&common), "/app"))
    }

    fn steps(&self, application: &Application) -> Result<Steps, EcosystemError> {
        let (workspace, manager) = (&self.workspace, self.manager);
        let Workspace { root, folder, .. } = workspace;
        let member = workspace.member();
        let installed = self.release.as_ref().map(|release| {
            let package = match manager {
                PackageManager::Yarn => "@yarnpkg/cli-dist".to_owned(),
                _ => manager.to_string(),
            };
            let mount = cache_mount("/root/.npm", &self.images.builder.digest, false);
            format!("RUN {mount} npm install --global --force --allow-scripts={package} {package}@{release}")
        });
        let without_scripts = |install: &str| Some(format!("{{ npm pkg delete scripts --include-workspace-root --workspaces 2>/dev/null || npm pkg delete scripts; }} && {install}"));
        let build_each = |folders: &[String], option: &str| folders.iter().map(|at| format!("{manager} {option}{at} run --if-present build")).join(" && ");
        let placed = |copying: &str| format!("WORKDIR {}\n{copying}", escaped(&join("/app", folder)));
        let steps = match manager {
            PackageManager::Pnpm => {
                let filter = format!("./{}", member.unwrap_or_default());
                let scope = shlex::try_quote(&format!("{{{filter}}}"))?.into_owned();
                let has_root_dependencies = self.installs_root && member.is_some() && self.local_dependencies(root, false)?.iter().any(|path| self.members.contains_key(path));
                let dependencies = has_root_dependencies.then_some("--filter '{.}^...'");
                let selectors = self.installs_root.then_some("--filter '{.}'").into_iter().chain(dependencies);
                let filter_app = format!("--filter {scope}...");
                let selected = selectors.chain([filter_app.as_str()]).join(" ");
                let build = match dependencies {
                    Some(tools) => {
                        let exclude = shlex::try_quote(&format!("!{{{filter}}}"))?.into_owned();
                        format!("pnpm {tools} --filter {scope}^... --filter {exclude} run --if-present build && pnpm --filter {scope} run --if-present build")
                    }
                    None => format!("pnpm {filter_app} run --if-present build"),
                };
                let trusted = escaped(&join(&in_repository(root), ".npmrc"));
                let (packing, packaged) = match member {
                    None => ("pnpm prune --prod --ignore-scripts --config.confirm-modules-purge=false".to_owned(), in_repository(folder)),
                    Some(_) => {
                        let deploy = "--prod --config.deploy-all-files=true --config.inject-workspace-packages=true deploy /out --prefer-offline";
                        (format!("pnpm --filter {} {deploy}", shlex::try_quote(&filter)?), "/out".to_owned())
                    }
                };
                Steps {
                    lockfile_only: true,
                    prelude: Some(format!("ENV PNPM_CONFIG_VIRTUAL_STORE_TYPE=project PNPM_CONFIG_NPMRC_AUTH_FILE={trusted}")),
                    install: self.installs_root.then(|| format!("pnpm fetch {selected}")),
                    prepare: Some(format!("pnpm install {selected} --prefer-offline --frozen-lockfile")),
                    stores: &["/root/.local/share/pnpm/store"],
                    build,
                    package: Some(packing),
                    runtime: placed(&copy("build", &packaged, ".")),
                    ..
                }
            }
            PackageManager::Bun => {
                let folders = self.dependencies_first()?;
                let install = format!("bun install --frozen-lockfile --filter ./ --filter {}", folders.iter().format(" --filter "));
                let program = "/usr/local/bin/bun";
                Steps {
                    install: without_scripts(&install),
                    prepare: Some(install),
                    stores: &["/root/.bun/install/cache"],
                    build: build_each(&folders, "--cwd="),
                    package: Some("mkdir -p node_modules && bun prune --production".to_owned()),
                    runtime: format!("{}\n{}", copy("build", program, program), placed(&self.copy_runtime()?)),
                    ..
                }
            }
            PackageManager::Yarn => {
                let quoted = |at: &str| Ok::<_, EcosystemError>(shlex::try_quote(self.yarn_workspace_names.get(at).ok_or_else(|| workspace.unlisted())?)?);
                let focused = quoted(member.unwrap_or("."))?;
                Steps {
                    prelude: Some("ENV YARN_ENABLE_GLOBAL_CACHE=1 YARN_ENABLE_TELEMETRY=0 YARN_NODE_LINKER=node-modules".to_owned()),
                    install: Some("yarn install --immutable --mode=skip-build".to_owned()),
                    prepare: Some(format!("yarn workspaces focus {} {focused}", quoted(".")?)),
                    stores: &["/root/.yarn/berry"],
                    build: format!("yarn workspaces foreach --recursive --parallel --topological-dev --from {focused} run build"),
                    package: Some(format!("mkdir -p node_modules && yarn workspaces focus --production {focused}")),
                    runtime: placed(&self.copy_runtime()?),
                    ..
                }
            }
            PackageManager::Npm => {
                let focused = member.map(shlex::try_quote).transpose()?.map_or_default(|at| format!(" --workspace {at}"));
                let selected = format!("--no-audit --no-fund --include-workspace-root{focused}");
                let folders = self.dependencies_first()?;
                Steps {
                    install: without_scripts(&format!("npm ci {selected}")),
                    prepare: Some(format!("npm ci {selected}")),
                    stores: &["/root/.npm"],
                    build: build_each(&folders, "--prefix "),
                    package: Some(format!("mkdir -p node_modules && npm prune --omit=dev --ignore-scripts {selected}")),
                    runtime: placed(&self.copy_runtime()?),
                    ..
                }
            }
        };
        let prelude = installed.into_iter().chain(steps.prelude).reduce(|installing, setting| format!("{installing}\n{setting}"));
        Ok(Steps { prelude, build: application.custom().unwrap_or(steps.build), ..steps })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn dependency(stated: &str) -> Option<(&str, &str)> {
    match Path::new(stated).components().next() {
        Some(Component::CurDir | Component::ParentDir | Component::RootDir) => Some(("file", stated)),
        _ => stated.split_once(':'),
    }
}

pub(super) fn is_source(path: &Path) -> bool { matches!(path.extension().and_then(OsStr::to_str), Some("json" | "jsonc" | "ts" | "mts" | "cts" | "tsx" | "js" | "mjs" | "cjs" | "jsx")) }

fn is_vendored(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "patch" || extension == "cjs" && path.iter().any(|folder| folder == ".yarn")) }

pub(super) fn is_input(path: &Path) -> bool {
    is_vendored(path)
        || path.file_name().and_then(OsStr::to_str).is_some_and(|name| {
            matches!(name, MANIFEST | "pnpm-workspace.yaml" | ".npmrc" | ".yarnrc.yml" | "bunfig.toml")
                || PackageManager::LOCKFILES.iter().any(|(lockfile, _)| *lockfile == name)
                || name.starts_with("tsconfig.") && matches!(path.extension().and_then(OsStr::to_str), Some("json" | "jsonc"))
                || matches!(path.file_stem().and_then(OsStr::to_str), Some(".pnpmfile" | ".npm-extension")) && is_source(path)
        })
}

pub(super) fn runnable(path: &str, folder: &Path, bytes: &[u8], held: &BTreeMap<String, Vec<u8>>) -> Result<Option<Application>, EcosystemError> {
    let manifest = decode::<Manifest>(path, bytes)?;
    let server = folder.join("server.js");
    let runnable = manifest.scripts.get("start").is_some_and(|script| !script.trim().is_empty()) || held.contains_key(server.to_str().unwrap_or_default());
    runnable
        .then(|| {
            let build = Application { project: manifest.name, ecosystem: Ecosystem::Node { folder: folder.to_owned(), .. }, .. };
            Project::new(&build, folder, held)?;
            Ok(build)
        })
        .transpose()
}

pub(super) fn read(application: &Application, folder: &Path, held: &BTreeMap<String, Vec<u8>>) -> Result<BuildInputs, EcosystemError> {
    let project = Project::new(application, folder, held)?;
    let steps = project.steps(application)?;
    let (root, members) = (&project.workspace.root, &project.members);
    let is_early = |path: &Path| is_vendored(path) || is_input(path) && path.parent() == Some(Path::new(""));
    let early = held.keys().filter(|path| Path::new(path).strip_prefix(root).is_ok_and(is_early)).cloned();
    let sources = project.reachable_members(false)?;
    let affected = sources.iter().chain(project.installs_root.then_some(root)).unique();
    let stated = affected.clone().filter_map(|at| Some((at, members.get(at)?))).flat_map(|(at, manifest)| manifest.dependency_specs(false).map(move |(_, stated)| (at, stated)));
    let local = stated.filter_map(|(at, stated)| match dependency(stated) {
        Some(("file" | "portal", path)) => Some(join_within(at, path)),
        _ => None,
    });
    let local = local.chain(affected.flat_map(|at| project.locked_paths(at)));
    let files = local.process_results(|paths| early.chain(paths.filter(|path| !members.contains_key(path))).collect())?;
    let manifests = members.keys().filter(|at| *at != root).map(|at| join(at, MANIFEST)).collect();
    let omitted = BuildInputs::omitted(members.keys().chain(&project.unavailable).map(String::as_str), &sources);
    Ok(BuildInputs { root: root.clone(), files, manifests, sources, omitted, images: project.images, package_manager: project.release, steps, .. })
}
