use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use nodejs_semver::{Range, Version};
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value};
use serde_with::{OneOrMany, serde_as};

use self::lockfile::{Group, Package, Source};
use self::package_manager::{Commands, PackageManager};
use crate::ecosystems::recipe::{Inputs, Purpose, Reaction, Recipe, Step, Toolchain, shell};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, FileRole, IMAGES, Language, Project, Reading, folder, in_repository, join, join_within, json, parse, patterns, release, text};

// --- [MODULES] -------------------------------------------------------------------------

mod lockfile;
pub(super) mod package_manager;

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
    read: |project| Ok(Reading::Recipe(Box::new(read(project)?))),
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
        parse(&path, files, |text| json(text.as_bytes()))
    }

    fn node(&self) -> Option<Range> {
        let runtime = || self.dev_engines.runtime.iter().find(|runtime| runtime.name == "node");
        self.engines.node.clone().or_else(|| Range::parse(runtime()?.version.as_deref()?).ok())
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

struct Workspace<'files> {
    project: Project<'files>,
    manager: PackageManager,
    release: Option<String>,
    root: Option<String>,
    packages: BTreeMap<String, Package>,
    members: BTreeMap<String, String>,
    manifests: BTreeMap<String, Manifest> = BTreeMap::new(),
}

impl<'files> Workspace<'files> {
    fn read(project: Project<'files>) -> Result<Self, EcosystemError> {
        let (project, manager) = project.locked(&[PackageManager::LOCKFILES.as_slice()])?;
        let (release, packages) = lockfile::read(&project, manager)?;
        let members = packages.iter().filter_map(|(key, package)| Some((package.member()?.to_owned(), key.clone()))).collect::<BTreeMap<_, _>>();
        let Project { application, path, root, .. } = &project;
        members.contains_key(path).ok_or_else(|| project.unlisted())?;
        let with_root = manager != PackageManager::Pnpm || matches!(application.ecosystem, Ecosystem::Node { include_workspace_root: true, .. });
        let root = (with_root && root != path && members.contains_key(root)).then(|| root.clone());
        let workspace = Self { project, manager, release, root, packages, members, .. };

        let (reached, Project { root, files, .. }) = (workspace.reached(Group::Development), &workspace.project);
        reached.iter().try_for_each(|package| join_within("", &package.path).map(drop))?;
        let declaring = reached.iter().filter(|package| package.member().is_some() || package.folder().is_some_and(|folder| files.contains_key(&join(folder, MANIFEST))));
        let folders = declaring.filter_map(|package| package.folder()).chain([root.as_str()]);
        let manifests = folders.map(|folder| Ok((folder.to_owned(), Manifest::read(files, folder)?))).collect::<Result<_, EcosystemError>>()?;
        Ok(Self { manifests, ..workspace })
    }

    fn sources(&self) -> BTreeSet<&str> { self.reached(Group::Development).into_iter().filter_map(Package::folder).collect() }
    fn builds(&self, folder: &str) -> bool { self.manifests.get(folder).is_some_and(|manifest| manifest.scripts.contains_key("build")) }

    fn links_after_copy(&self) -> bool {
        const LIFECYCLE: [&str; 6] = ["preinstall", "install", "postinstall", "preprepare", "prepare", "postprepare"];
        let Project { path, files, .. } = &self.project;
        let runs = |folder: &str| {
            let is_native = files.contains_key(&join(folder, "binding.gyp"));
            self.manifests.get(folder).is_some_and(|manifest| is_native || LIFECYCLE.iter().any(|script| manifest.scripts.contains_key(*script)) || manifest.bin.is_some() && folder != path)
        };
        self.reached(Group::Development).iter().any(|package| package.source == Source::Copied) || self.sources().into_iter().chain(self.root.as_deref()).any(runs)
    }

    fn release(&self) -> Result<Option<Version>, EcosystemError> {
        let Self { project, manager, release: recorded, manifests, .. } = self;
        let (name, manifest) = (manager.to_string(), manifests.get(&project.root));
        let exact = |version: &str| version.split('+').next()?.parse::<Version>().ok();
        let locked = |range: Range| recorded.as_deref().and_then(exact).filter(|release| range.satisfies(release));
        let (field, release) = match manifest.map_or_default(|manifest| manifest.dev_engines.package_manager.as_slice()) {
            [] => ("packageManager", manifest.and_then(|manifest| exact(manifest.package_manager.as_deref()?.strip_prefix(&name)?.strip_prefix('@')?))),
            engines => {
                let engine = engines.iter().find(|engine| engine.name == name).and_then(|engine| engine.version.as_deref());
                ("devEngines.packageManager", engine.and_then(|version| locked(Range::parse(version).ok()?).or_else(|| exact(version))))
            }
        };
        let is_installed = release.is_some() || *manager == PackageManager::Npm;
        is_installed.then_some(release).ok_or_else(|| EcosystemError::Unmanaged { path: Path::new(&project.root).join(MANIFEST), manager: *manager, field })
    }

    fn build(&self) -> Result<Option<Vec<String>>, EcosystemError> {
        let Self { project, manager, .. } = self;
        let libraries = self.reached(Group::Development).into_iter().filter_map(Package::member).filter(|folder| *folder != project.path && self.builds(folder)).collect();
        let libraries = self.levels(&libraries).into_values().map(|level| {
            let folders = level.into_iter().map(in_repository).collect::<Vec<_>>();
            let folders = shlex::try_join(folders.iter().map(String::as_str))?;
            Ok(format!(r#"printf '%s\0' {folders} | xargs -0 -n 1 -P "$(nproc)" sh -ec 'cd "$1"; {manager} run build' sh"#))
        });
        let builds_application = project.purpose != Purpose::Development(Reaction::Reload) && self.builds(&project.path);
        let application = builds_application.then(|| Ok(format!("cd {} && {manager} run build", project.quoted()?)));
        let steps = libraries.chain(application).collect::<Result<Vec<_>, EcosystemError>>()?;
        Ok((!steps.is_empty()).then(|| shell(&steps.join(" && "))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DISCOVERY]

fn runnable(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<(Application, Option<NEVec<String>>)>, EcosystemError> {
    let place = folder(path);
    let Manifest { name, scripts, .. } = Manifest::read(files, place)?;
    let is_runnable = scripts.get("start").is_some_and(|script| !script.trim().is_empty()) || files.contains_key(&join(place, "server.js"));
    Ok(is_runnable.then(|| (Application { project: name, ecosystem: Ecosystem::Node { folder: PathBuf::from(place), .. }, .. }, None)))
}

// --- [RECIPE]

fn read(project: Project<'_>) -> Result<Recipe, EcosystemError> {
    let workspace = Workspace::read(project)?;
    let Workspace { project: project @ Project { path, root, files: captured, .. }, members, manifests, .. } = &workspace;
    let Commands { package, store, environment, install, link, prune, files } = Commands::new(&workspace)?;
    let stated = [path, root].into_iter().find_map(|folder| Some((join(folder, MANIFEST), manifests.get(folder)?.node()?)));
    let images = project.images(|| release(&IMAGES.node, "Node", stated, Version::clone).map(|(_, image)| [image; 2]))?;
    let toolchain = Toolchain::new(project, images, workspace.release()?, &iter::once("/root/.npm").chain(store).collect::<Vec<_>>())?;

    let installer = toolchain.package_manager.as_ref().map(|release| toolchain.run(&format!("npm install --global --force --allow-scripts={package} {package}@{release}")));
    let link = workspace.links_after_copy().then(|| toolchain.run(&link));
    let command = project.command().map_or_else(|| workspace.build(), |command| Ok(Some(command)))?;

    let packed = workspace.reached(Group::Development).into_iter().filter(|package| package.source == Source::Packed).map(|package| &package.path).collect::<BTreeSet<_>>();
    let settings = captured.keys().filter(|file| {
        let path = Path::new(file);
        let is_vendored = path.extension().is_some_and(|extension| extension == "patch" || extension == "cjs");
        path.starts_with(root) && (is_vendored || folder(file) == root) && LANGUAGE.role(path) == Some(FileRole::Dependency) && !path.ends_with(MANIFEST)
    });
    let folders = members.keys().map(String::as_str).chain(workspace.sources()).chain([root.as_str()]);
    let reduced = folders.filter(|folder| !packed.iter().any(|path| Path::new(folder).starts_with(path))).filter_map(|folder| without_scripts(join(folder, MANIFEST), captured));
    let installed = Inputs { paths: settings.chain(packed.iter().copied()).cloned().collect(), texts: reduced.collect(), .. };
    let configuration = captured.keys().filter(|file| folder(file) == root && LANGUAGE.role(Path::new(file)).is_some_and(FileRole::is_manifest));
    let sources = configuration.map(String::as_str).chain(workspace.sources()).map(str::to_owned).collect();
    Ok(Recipe {
        setup: installer.into_iter().chain(environment).collect(),
        dependencies: Step { inputs: installed, instructions: vec![toolchain.run(&install)] },
        build: Step {
            inputs: project.sources(&sources, members.keys().map(String::as_str))?,
            instructions: link.into_iter().chain(command.iter().flat_map(|command| toolchain.build(command))).collect(),
        },
        packaging: vec![toolchain.run(&format!("mkdir -p node_modules && {prune}"))],
        toolchain,
        files: (project.purpose == Purpose::Release).then_some(files),
        ..
    })
}

fn without_scripts(path: String, files: &BTreeMap<String, Vec<u8>>) -> Option<(String, Vec<u8>)> {
    let mut manifest = json::<Map<String, Value>>(text(&path, files).ok()?.as_bytes()).ok()?;
    manifest.remove("scripts");
    serde_json::to_vec(&manifest).ok().map(|reduced| (path, reduced))
}
