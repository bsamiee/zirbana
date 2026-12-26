// --- [MODULES] -------------------------------------------------------------------------

pub(super) mod lockfile;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};
use nodejs_semver::{Range, Version};
use serde::Deserialize;
use serde_with::{MapSkipError, OneOrMany, serde_as};

use self::lockfile::{Lockfile, PackageManager};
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
    locations: BTreeMap<String, BTreeMap<String, String>>,
    installs_root: bool,
}

impl<'held> Project<'held> {
    fn new(application: &Application, folder: &Path, held: &'held BTreeMap<String, Vec<u8>>) -> Result<Self, EcosystemError> {
        let (workspace, lock) = Workspace::locked(folder, &PackageManager::LOCKFILES, held)?;
        let (manager, Lockfile { members, names, overrides, manager_version, locations }) = (lock.tool, Lockfile::read(&lock)?);
        let installs_root = manager != PackageManager::Pnpm || workspace.member.is_empty() || matches!(application.ecosystem, Ecosystem::Node { include_workspace_root: true, .. });
        let member = |at: String| {
            let at = join_within(&workspace.root, at)?;
            let path = join(&at, MANIFEST);
            let manifest = held.get(&path).ok_or_else(|| EcosystemError::malformed(&path)("package manifest is absent from the source")).and_then(|bytes| decode::<Manifest>(&path, bytes));
            Ok::<_, EcosystemError>((at, manifest))
        };
        let (mut members, mut faults): (BTreeMap<_, _>, BTreeMap<_, _>) = members.into_iter().map(member).process_results(|entries| {
            entries.partition_map(|(at, manifest)| match manifest {
                Ok(manifest) => Either::Left((at, manifest)),
                Err(fault) => Either::Right((at, fault)),
            })
        })?;
        [workspace.folder.as_str(), workspace.root.as_str()].into_iter().find_map(|at| faults.remove(at)).map_or(Ok(()), Err)?;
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
        let release = root.release(manager, manager_version.as_deref());
        let release = release.map_err(|field| EcosystemError::Unmanaged { path: PathBuf::from(join(&workspace.root, MANIFEST)), manager, field });
        let release = if manager == PackageManager::Npm { release.ok() } else { Some(release?) };
        let unavailable = faults.keys().cloned().collect();
        let project = Self { workspace, manager, release, images, members, unavailable, members_by_name, yarn_workspace_names: names, locations, installs_root };
        let reached = (!faults.is_empty()).then(|| project.reachable_members(false)).transpose()?;
        faults.into_iter().find_map(|(at, fault)| reached.as_ref().is_some_and(|reached| reached.contains(&at)).then_some(fault)).map_or(Ok(project), Err)
    }

    fn locked_paths(&self, at: &str) -> impl Iterator<Item = Result<String, EcosystemError>> {
        let relative = Path::new(at).strip_prefix(&self.workspace.root).ok().and_then(Path::to_str).filter(|path| !path.is_empty()).unwrap_or(".");
        self.locations.get(relative).into_iter().flatten().filter_map(move |(name, location)| {
            let (scheme, path) = location.split_once(':')?;
            match scheme {
                "link" => Some(join_within(at, path)),
                "file" => Some(join_within(&self.workspace.root, path.split_once('(').map_or(path, |(path, _)| path))),
                "workspace" => self.workspace_path(at, name, path),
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
        let folder = |(name, stated): (&String, &String)| match stated.split_once(':') {
            Some(("link" | "portal", path)) => Some(join_within(at, path)),
            Some(("file", path)) if let Some(folder) = join_within(at, path).ok().filter(|folder| self.members.contains_key(folder) || self.unavailable.contains(folder)) => Some(Ok(folder)),
            Some(("workspace", path)) => self.workspace_path(at, name, path),
            _ => self.members_by_name.get(name).cloned().map(Ok),
        };
        let actual = (!production_only).then(|| self.locked_paths(at));
        self.members
            .get(at)
            .into_iter()
            .flat_map(|manifest| manifest.dependency_specs(production_only))
            .filter_map(folder)
            .chain(actual.into_iter().flatten().filter(|path| path.as_ref().map_or(true, |path| self.members.contains_key(path) || self.unavailable.contains(path))))
            .collect()
    }

    fn reachable_members(&self, production_only: bool) -> Result<BTreeSet<String>, EcosystemError> {
        let tools = self.installs_root && !self.workspace.member.is_empty();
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
        Ok(if released.contains(root) {
            copy("build", &in_repository(root), &join("/app", root))
        } else {
            let kept = released.into_iter().chain([MANIFEST, "node_modules"].map(|name| join(root, name))).collect::<Vec<_>>();
            gather("build", &in_repository(""), &kept, "/app")
        })
    }

    fn steps(&self, application: &Application) -> Result<Steps, EcosystemError> {
        let (workspace, manager) = (&self.workspace, self.manager);
        let Workspace { root, folder, member, .. } = workspace;
        let is_root = member.is_empty();
        let package = if manager == PackageManager::Yarn { "@yarnpkg/cli-dist".to_owned() } else { manager.to_string() };
        let mount = cache_mount("/root/.npm", &self.images.builder.digest, false);
        let installed = self.release.as_ref().map(|release| format!("RUN {mount} npm install --global --force --allow-scripts={package} {package}@{release}"));
        let without_scripts = |install: &str| Some(format!("{{ npm pkg delete scripts --include-workspace-root --workspaces 2>/dev/null || npm pkg delete scripts; }} && {install}"));
        let build_each = |folders: &[String], option: &str| folders.iter().map(|at| format!("{manager} {option}{at} run --if-present build")).join(" && ");
        let placed = |copying: &str| format!("WORKDIR {}\n{copying}", escaped(&join("/app", folder)));
        let steps = match manager {
            PackageManager::Pnpm => {
                let filter = format!("./{member}");
                let scope = shlex::try_quote(&format!("{{{filter}}}"))?.into_owned();
                let tools = self.installs_root && !is_root && self.local_dependencies(root, false)?.iter().any(|path| self.members.contains_key(path));
                let root_filter = if self.installs_root { "--filter '{.}' " } else { "" };
                let dependencies = if tools { "--filter '{.}^...' " } else { "" };
                let selected = format!("{root_filter}{dependencies}--filter {scope}...");
                let build = if tools {
                    let exclude = shlex::try_quote(&format!("!{{{filter}}}"))?.into_owned();
                    format!("pnpm {dependencies}--filter {scope}^... --filter {exclude} run --if-present build && pnpm --filter {scope} run --if-present build")
                } else {
                    format!("pnpm --filter {scope}... run --if-present build")
                };
                let trusted = escaped(&join(&in_repository(root), ".npmrc"));
                let (packing, packaged) = if is_root {
                    ("pnpm prune --prod --ignore-scripts --config.confirm-modules-purge=false".to_owned(), in_repository(folder))
                } else {
                    let deploy = "--prod --config.deploy-all-files=true --config.inject-workspace-packages=true deploy /out --prefer-offline";
                    (format!("pnpm --filter {} {deploy}", shlex::try_quote(&filter)?), "/out".to_owned())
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
                let focused = quoted(if is_root { "." } else { member })?;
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
                let focused = if is_root { String::new() } else { format!(" --workspace {}", workspace.quoted()?) };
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

pub(super) fn is_source(path: &Path) -> bool { matches!(path.extension().and_then(OsStr::to_str), Some("json" | "jsonc" | "ts" | "mts" | "cts" | "tsx" | "js" | "mjs" | "cjs" | "jsx")) }

fn is_vendored(path: &Path) -> bool { path.extension().is_some_and(|extension| extension == "patch" || extension == "cjs" && path.iter().any(|folder| folder == ".yarn")) }

pub(super) fn is_input(path: &Path) -> bool {
    let configuration = [MANIFEST, "pnpm-workspace.yaml", ".pnpmfile.", ".npm-extension.", ".npmrc", ".yarnrc.yml", "bunfig.toml", "tsconfig"];
    let is_named = |name: &str| PackageManager::LOCKFILES.iter().any(|(lockfile, _)| *lockfile == name) || configuration.iter().any(|start| name.starts_with(start));
    is_vendored(path) || path.file_name().and_then(OsStr::to_str).is_some_and(is_named)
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
    let local = stated.filter_map(|(at, stated)| {
        let path = ["file:", "portal:"].into_iter().find_map(|scheme| stated.strip_prefix(scheme));
        Some(join_within(at, path.or_else(|| stated.starts_with('.').then_some(stated))?))
    });
    let local = local.chain(affected.flat_map(|at| project.locked_paths(at))).collect::<Result<Vec<_>, _>>()?.into_iter().filter(|path| !members.contains_key(path));
    let files = iter::chain(early, local).collect();
    let manifests = members.keys().filter(|at| *at != root).map(|at| join(at, MANIFEST)).collect();
    Ok(BuildInputs { root: root.clone(), files, manifests, sources, images: project.images, package_manager: project.release, steps, .. })
}
