// --- [MODULES] -------------------------------------------------------------------------

mod lockfile;
pub(super) mod package_manager;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use nodejs_semver::{Range, Version};
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value};
use serde_with::{OneOrMany, serde_as};
use zirbana_registry::PinnedImage;

use self::lockfile::{Group, Lockfile, Package};
use self::package_manager::{Commands, PackageManager};
use crate::dockerfile::{Command, FileCopy};
use crate::ecosystems::recipe::{Inputs, Purpose, Reaction, Recipe, Step, Toolchain, folders_from_build};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, FileRole, IMAGES, Language, Project, Reading, decode, folder, in_repository, join, join_within, patterns, release, text};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "package.json";

pub(super) static LANGUAGE: Language = Language {
    projects: &[MANIFEST],
    roles: LazyLock::new(|| {
        let settings = [MANIFEST, "pnpm-workspace.yaml", ".npmrc", ".yarnrc.yml", "bunfig.toml", "{.npm-extension,.pnpmfile}.{cjs,cts,js,mjs,mts,ts}", "*.patch", ".yarn/**/*.cjs"];
        let dependencies = PackageManager::LOCKFILES.map(|(lockfile, _)| lockfile).into_iter().chain(settings).collect();
        let sources = vec!["*.{cjs,cts,js,json,jsonc,jsx,mjs,mts,ts,tsx}"];
        patterns([(FileRole::Dependency, dependencies), (FileRole::Configuration, vec!["tsconfig.{json,jsonc}", "tsconfig.*.{json,jsonc}"]), (FileRole::Source, sources)])
    }),
    runnable,
    read: |project| read(project).map(Reading::from),
};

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
        files.contains_key(&path).ok_or_else(|| EcosystemError::malformed(&path)("package manifest is absent from the source"))?;
        decode(&path, text(&path, files)?.as_bytes())
    }

    fn node(&self) -> Option<Range> {
        let runtime = || self.dev_engines.runtime.iter().find(|runtime| runtime.name == "node");
        self.engines.node.clone().or_else(|| Range::parse(runtime()?.version.as_deref()?).ok())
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
        let reached = lockfile.reached(&Group::ALL);
        reached.iter().filter_map(|package| package.path()).try_for_each(|path| join_within("", path).map(drop))?;
        let declaring = reached.iter().filter(|package| package.member().is_some() || package.folder().is_some_and(|folder| project.files.contains_key(&join(folder, MANIFEST))));
        let folders = declaring.filter_map(|package| package.folder()).chain([project.root.as_str()]);
        let manifests = folders.map(|folder| Ok((folder.to_owned(), Manifest::read(project.files, folder)?))).collect::<Result<_, EcosystemError>>()?;
        Ok(Self { project, lockfile, reached, manifests })
    }

    fn images(&self) -> Result<[&'read PinnedImage; 2], EcosystemError> {
        let Project { path, root, .. } = &self.project;
        let stated = [path, root].into_iter().find_map(|folder| Some((join(folder, MANIFEST), self.manifests.get(folder)?.node()?)));
        self.project.images(|| release(&IMAGES.node, "Node", stated, Version::clone).map(|(_, image)| [image; 2]))
    }

    fn release(&self) -> Result<Option<Version>, EcosystemError> {
        let Lockfile { manager, release: recorded, .. } = self.lockfile;
        let (name, manifest) = (manager.to_string(), self.manifests.get(&self.project.root));
        let exact = |version: &str| version.split('+').next()?.parse::<Version>().ok();
        let engines = manifest.map_or_default(|manifest| manifest.dev_engines.package_manager.as_slice());
        let engine = || engines.iter().find(|engine| engine.name == name)?.version.as_deref();
        let locked = |range: Range| recorded.as_deref().and_then(exact).filter(|release| range.satisfies(release));
        let pin = || manifest?.package_manager.as_deref()?.strip_prefix(&name)?.strip_prefix('@');
        let (field, release) = match engines {
            [] => ("packageManager", pin().and_then(exact)),
            [_, ..] => ("devEngines.packageManager", engine().and_then(|version| locked(Range::parse(version).ok()?).or_else(|| exact(version)))),
        };
        let is_installed = release.is_some() || *manager == PackageManager::Npm;
        is_installed.then_some(release).ok_or_else(|| EcosystemError::Unmanaged { path: Path::new(&self.project.root).join(MANIFEST), manager: *manager, field })
    }

    // --- [PACKAGES]

    fn sources(&self) -> BTreeSet<&str> { self.reached.iter().filter_map(|package| package.folder()).collect() }

    fn builds(&self, folder: &str) -> bool { self.manifests.get(folder).is_some_and(|manifest| manifest.scripts.contains_key("build")) }

    fn build(&self) -> Result<Option<Command>, EcosystemError> {
        let Self { project, lockfile, reached, .. } = self;
        let manager = lockfile.manager;
        let libraries = reached.iter().filter_map(|package| package.member()).filter(|folder| *folder != project.path && self.builds(folder)).collect();
        let libraries = lockfile.levels(&libraries).into_values().map(|level| {
            let folders = level.into_iter().map(in_repository).collect::<Vec<_>>();
            let folders = shlex::try_join(folders.iter().map(String::as_str))?;
            Ok(format!(r#"printf '%s\0' {folders} | xargs -0 -n 1 -P "$(nproc)" sh -ec 'cd "$1"; {manager} run build' sh"#))
        });
        let builds_application = project.purpose != Purpose::Development(Reaction::Reload) && self.builds(&project.path);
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
        self.reached.iter().any(|package| matches!(package, Package::Copied(_))) || self.sources().into_iter().chain(self.lockfile.root.as_deref()).any(runs)
    }

    // --- [INPUTS]

    fn installed(&self) -> Inputs {
        let Project { root, files, .. } = &self.project;
        let packed = self.reached.iter().filter_map(|package| if let Package::Packed(path) = package { Some(path) } else { None }).collect::<BTreeSet<_>>();
        let settings = files.keys().filter(|file| {
            let path = Path::new(file);
            let is_vendored = path.extension().is_some_and(|extension| extension == "patch" || extension == "cjs");
            path.starts_with(root) && (is_vendored || folder(file) == root) && LANGUAGE.role(path) == Some(FileRole::Dependency) && !path.ends_with(MANIFEST)
        });
        let folders = self.lockfile.members().chain(self.sources()).chain([root.as_str()]);
        let manifests = folders.filter(|folder| !packed.iter().any(|path| Path::new(folder).starts_with(path))).map(|folder| join(folder, MANIFEST));
        Inputs { paths: settings.chain(packed.iter().copied()).cloned().collect(), texts: manifests.filter_map(|path| without_scripts(&path, files).map(|reduced| (path, reduced))).collect(), .. }
    }

    fn built(&self) -> Result<Inputs, EcosystemError> {
        let Project { root, files, .. } = &self.project;
        let configuration = files.keys().filter(|file| folder(file) == root && LANGUAGE.role(Path::new(file)).is_some_and(FileRole::is_manifest));
        self.project.sources(&configuration.map(String::as_str).chain(self.sources()).map(str::to_owned).collect(), self.lockfile.members())
    }

    fn released(&self) -> FileCopy {
        let folders = self.lockfile.reached(&[Group::Production]).into_iter().filter_map(Package::folder).map(str::to_owned);
        folders_from_build(&folders.chain([MANIFEST, "node_modules"].map(|name| join(&self.project.root, name))).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn without_scripts(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Option<Vec<u8>> {
    let mut manifest = decode::<Map<String, Value>>(path, text(path, files).ok()?.as_bytes()).ok()?;
    manifest.remove("scripts");
    serde_json::to_vec(&manifest).ok()
}

// --- [DISCOVERY]

fn runnable(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<(Application, Option<NEVec<String>>)>, EcosystemError> {
    let place = folder(path);
    let Manifest { name, scripts, .. } = Manifest::read(files, place)?;
    let is_runnable = scripts.get("start").is_some_and(|script| !script.trim().is_empty()) || files.contains_key(&join(place, "server.js"));
    Ok(is_runnable.then(|| (Application { project: name, ecosystem: Ecosystem::Node { folder: PathBuf::from(place), .. }, .. }, None)))
}

// --- [RECIPE]

fn read(project: Project<'_>) -> Result<Recipe, EcosystemError> {
    let include_root = matches!(project.application.ecosystem, Ecosystem::Node { include_workspace_root: true, .. });
    let ranks: [&[_]; 1] = [&PackageManager::LOCKFILES];
    let (project, lock) = project.locked(&ranks)?;
    let lockfile = Lockfile::read(&project, include_root, &lock)?;
    let workspace = Workspace::new(project, &lockfile)?;
    let Commands { package, environment, downloads, install, link, packaging, files } = Commands::new(&workspace)?;
    let toolchain = Toolchain::new(&workspace.project, workspace.images()?, workspace.release()?, downloads)?;

    let installer = toolchain.package_manager.as_ref().map(|release| toolchain.run(format!("npm install --global --force --allow-scripts={package} {package}@{release}")));
    let link = workspace.links_after_copy().then(|| toolchain.run(link));
    let command = workspace.project.command().map_or_else(|| workspace.build(), |command| Ok(Some(command)))?;
    Ok(Recipe {
        setup: installer.into_iter().chain(environment).collect(),
        dependencies: Step { inputs: workspace.installed(), instructions: vec![toolchain.run(install)] },
        build: Step { inputs: workspace.built()?, instructions: link.into_iter().chain(command.into_iter().flat_map(|command| toolchain.build(command))).collect() },
        packaging: vec![toolchain.run(packaging)],
        toolchain,
        files: (workspace.project.purpose == Purpose::Release).then_some(files),
        ..
    })
}
