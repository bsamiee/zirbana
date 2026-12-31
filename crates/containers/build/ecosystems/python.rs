use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use globset::{Glob, GlobSet};
use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, nev};
use serde::Deserialize;
use serde::de::IgnoredAny;
use toml::{Table, Value};

use crate::dockerfile::{Command, Instruction};
use crate::ecosystems::recipe::{Inputs, Purpose, Recipe, Step, Toolchain, from_build};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, FileRole, IMAGES, Language, Marker, Project, Reading, closure, folder, in_repository, join, join_within, patterns, rust, table, text};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "pyproject.toml";
const REQUIREMENTS: &str = "requirements.txt";
const LOCKFILES: [&[(&str, fn(&Environment<'_>) -> Result<Packages, EcosystemError>)]; 2] =
    [&[("uv.lock", |environment| environment.uv()), ("poetry.lock", |environment| environment.poetry()), ("pylock.toml", |environment| environment.pylock())], &[(REQUIREMENTS, |environment| {
        environment.requirements()
    })]];
const VERSIONS: [&str; 2] = [".python-version", ".python-versions"];
const OPTIONS: [&str; 2] = ["poetry.toml", "uv.toml"];
const POETRY: &str = "poetry==2.5.4";
const ENVIRONMENT: [(&str, &str); 8] = [
    ("UV_LINK_MODE", "copy"),
    ("UV_NO_SYNC", "1"),
    ("UV_PREVIEW_FEATURES", "pylock"),
    ("UV_PROJECT_ENVIRONMENT", "/venv"),
    ("UV_PYTHON_CACHE_DIR", "/root/.cache/uv/python"),
    ("UV_PYTHON_INSTALL_DIR", "/python"),
    ("UV_PYTHON_PREFERENCE", "only-managed"),
    ("VIRTUAL_ENV", "/venv"),
];
const TO_LOCAL: &str = "--no-installer-metadata --python /venv --prefix /local";

pub(super) static LANGUAGE: Language = Language {
    projects: &[MANIFEST, "pylock.toml", REQUIREMENTS],
    roles: LazyLock::new(|| {
        let locks = LOCKFILES.into_iter().flatten().map(|(file, _)| *file);
        let settings = [MANIFEST, "pip.conf", "setup.{cfg,py}", "*{constraints,requirements}*.txt", "*{constraints,requirements}*/*.txt"];
        patterns([(FileRole::Dependency, locks.chain(VERSIONS).chain(OPTIONS).chain(settings).collect())])
    }),
    runnable,
    read: |project| read(project).map(Reading::from),
};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TABLES]

macro_rules! tables {
    ($($name:ident { $($field:ident: $type:ty),+ $(,)? })+) => {$(
        #[derive(Default, Deserialize, PartialEq)]
        #[serde(default, rename_all = "kebab-case")]
        struct $name {
            $($field: $type,)+
        }
    )+};
}

tables! {
    Manifest { build_system: Option<IgnoredAny>, project: Metadata, tool: Tool }
    Metadata { name: Option<String>, scripts: Table }
    Tool { poetry: Poetry, uv: Uv }
    Poetry { name: Option<String>, package_mode: Option<bool>, scripts: Table }
    Uv { cache_keys: Vec<Value>, find_links: Vec<String> }

    UvLock { package: Vec<Package> }
    Package {
        name: String,
        version: Option<String>,
        source: Source,
        dependencies: Vec<Dependency>,
        optional_dependencies: BTreeMap<String, Vec<Dependency>>,
        dev_dependencies: BTreeMap<String, Vec<Dependency>>,
    }
    Dependency { name: String, version: Option<String>, source: Option<Source> }
    Source {
        directory: Option<String>,
        editable: Option<String>,
        git: Option<String>,
        path: Option<String>,
        registry: Option<String>,
        url: Option<String>,
        r#virtual: Option<String>,
    }

    PoetryLock { package: Vec<PoetryPackage> }
    PoetryPackage { source: PoetrySource }
    PoetrySource { r#type: String, url: String }

    Pylock { packages: Vec<Distribution>, requires_python: Option<String> }
    Distribution { archive: Option<Location>, directory: Option<Location>, sdist: Option<Location>, wheels: Vec<Location> }
    Location { path: Option<PathBuf>, subdirectory: PathBuf }
}

impl Source {
    fn installed(&self) -> Option<&String> { self.editable.as_ref().or(self.directory.as_ref()) }

    fn folder(&self) -> Option<&String> { self.installed().or(self.r#virtual.as_ref()) }

    fn archive(&self) -> Option<&String> { self.path.as_ref().or(self.registry.as_ref()).filter(|place| !place.contains("://")) }
}

impl Package {
    fn requirements(&self, groups: Groups) -> impl Iterator<Item = &Dependency> {
        let groups = self.dev_dependencies.iter().filter(move |(group, _)| groups == Groups::All || group.as_str() != "dev").map(|(_, group)| group);
        iter::once(&self.dependencies).chain(self.optional_dependencies.values()).chain(groups).flatten()
    }
}

impl Dependency {
    fn selects(&self, package: &Package) -> bool {
        self.name == package.name && (self.version.is_none() || self.version == package.version) && self.source.as_ref().is_none_or(|source| *source == package.source)
    }
}

// --- [PACKAGES]

#[derive(Clone, Copy, PartialEq, Eq)]
enum Groups {
    All,
    Production,
}

impl Groups {
    fn option<T>(self, all: T, production: T) -> T {
        match self {
            Self::All => all,
            Self::Production => production,
        }
    }
}

struct Packages {
    tool: Option<String> = None,
    inputs: Inputs,
    third_party: String,
    sources: Inputs,
    in_image: Option<String>,
    folders: BTreeSet<String>,
    editable: String,
    release: Vec<String>,
}

// --- [ENVIRONMENTS]

struct Environment<'files> {
    project: Project<'files>,
    lock: Marker<'files, fn(&Environment<'_>) -> Result<Packages, EcosystemError>>,
    manifest: Manifest,
    groups: Groups,
}

impl<'files> Environment<'files> {
    fn new(project: Project<'files>) -> Result<Self, EcosystemError> {
        let (project, lock) = project.locked(&LOCKFILES)?;
        let manifest = table(&join(&project.path, MANIFEST), project.files)?;
        let groups = if project.purpose == Purpose::Release && project.application.command.is_none() { Groups::Production } else { Groups::All };
        Ok(Self { project, lock, manifest, groups })
    }

    // --- [INPUTS]

    fn inputs(&self, paths: impl IntoIterator<Item = String>, texts: impl IntoIterator<Item = (String, Vec<u8>)>) -> Result<Inputs, EcosystemError> {
        let Project { root, path, files, .. } = &self.project;
        let settings = [&VERSIONS, &OPTIONS].into_iter().flat_map(|names| self.project.above(path, names)).map(str::to_owned);
        let manifests = self.project.above(path, &[MANIFEST]).filter_map(|path| without_scripts(path.to_owned(), files));
        let configured = self.project.above(root, &["uv.toml"]).map(|file| Ok((file, table::<Uv>(file, files)?)));
        let declared = self.project.above(root, &[MANIFEST]).map(|file| Ok((file, table::<Manifest>(file, files)?.tool.uv)));
        let options = configured.chain(declared).collect::<Result<Vec<_>, EcosystemError>>()?;
        let links = options.iter().flat_map(|(file, options)| options.find_links.iter().filter(|link| !link.contains("://")).map(move |link| join_within(folder(file), link)));
        Ok(Inputs { paths: settings.chain(paths).map(Ok).chain(links).collect::<Result<_, _>>()?, texts: manifests.chain(texts).collect(), .. })
    }

    fn installation(&self, folders: &BTreeSet<String>) -> Result<Inputs, EcosystemError> {
        const BUILD_FILES: [&str; 5] = [
            MANIFEST,
            "setup.cfg",
            "{build,hatch_build,pdm_build,setup}.py",
            "**/{CMakeLists.txt,meson.build,meson.options,meson_options.txt}",
            "**/*.{c,cc,cmake,cpp,cu,cxx,f,f90,h,hh,hpp,hxx,i,inl,ipp,pxd,pxi,pyf,pyx,s}",
        ];
        let Project { application, files, .. } = &self.project;
        let read = folders.iter().map(|folder| {
            let manifest = join(folder, MANIFEST);
            let Uv { cache_keys, .. } = table::<Manifest>(&manifest, files)?.tool.uv;
            let keys = cache_keys.iter().filter_map(|key| key.as_str().or_else(|| key.get("file")?.as_str()));
            let patterns = keys.chain(BUILD_FILES).map(Glob::new).collect::<Result<Vec<_>, _>>().and_then(GlobSet::new).map_err(EcosystemError::malformed(manifest))?;
            let inside = files.keys().filter_map(|path| Some((path, Path::new(path).strip_prefix(folder).ok()?)));
            let read = inside.filter_map(|(path, file)| match file.extension().and_then(OsStr::to_str) {
                _ if patterns.is_match(file) || rust::LANGUAGE.role(file).is_some() => Some(Either::Left(path.clone())),
                Some("py") => {
                    let module = file.iter().take(1 + usize::from(file.starts_with("src"))).collect::<PathBuf>().with_extension("");
                    Some(Either::Right(Path::new(folder).join(module).join("__init__.py").display().to_string()))
                }
                _ => None,
            });
            Ok(read.collect::<Vec<_>>())
        });
        let (build_files, modules): (BTreeSet<_>, BTreeSet<_>) = read.collect::<Result<Vec<_>, EcosystemError>>()?.into_iter().flatten().partition_map(|file| file);
        let texts = (&modules - &build_files).into_iter().map(|module| (module, Vec::new())).collect();
        let stated = application.inputs.iter().filter(|_| application.command.is_none()).flatten().map(|path| join_within("", path));
        Ok(Inputs { paths: build_files.into_iter().chain([self.lock.path.to_owned()]).map(Ok).chain(stated).collect::<Result<_, _>>()?, texts, .. })
    }

    fn places(&self, paths: impl Iterator<Item: AsRef<Path>>) -> Result<BTreeSet<String>, EcosystemError> { paths.map(|path| join_within(&self.project.root, path)).collect() }

    // --- [UV]

    fn uv(&self) -> Result<Packages, EcosystemError> {
        let Project { application, root, path, files, .. } = &self.project;
        let UvLock { package: packages } = self.lock.read(toml::from_str)?;
        let is_app = |package: &Package| package.source.folder().is_some_and(|folder| join_within(root, folder).is_ok_and(|folder| folder == *path));
        let app = packages.iter().position(is_app).ok_or_else(|| self.project.unlisted())?;
        let used_by = |&index: &usize| {
            let requirements = packages.get(index).into_iter().flat_map(|package| package.requirements(self.groups));
            Ok::<_, !>(requirements.flat_map(|requirement| packages.iter().positions(|package| requirement.selects(package))).collect::<Vec<_>>())
        };
        let Ok(used) = closure([app], used_by, Vec::clone);
        let used = |place: fn(&Source) -> Option<&String>| self.places(used.keys().filter_map(|&index| place(&packages.get(index)?.source)));
        let (folders, archives) = (used(Source::installed)?, used(Source::archive)?);
        let sources = used(Source::folder)?.into_iter().chain(self.project.above(root, &[MANIFEST]).map(str::to_owned)).collect();
        let members = packages.iter().filter_map(|package| join_within(root, package.source.folder()?).ok()).collect::<BTreeSet<_>>();

        let member = self.project.quoted()?;
        let sync = format!("uv sync --project {member}");
        let export = format!("uv export -q --project {member} --frozen --no-dev --no-hashes --no-editable --only-emit-local -o /tmp/local");
        Ok(Packages {
            inputs: self.inputs(archives.into_iter().chain([self.lock.path.to_owned()]), members.iter().filter_map(|member| without_scripts(join(member, MANIFEST), files)))?,
            third_party: format!("{sync} --frozen --no-install-local{}", self.groups.option("", " --no-dev")),
            sources: self.project.sources(&sources, members.iter().map(String::as_str))?,
            in_image: (application.command.is_some() || !folders.contains(path)).then(|| in_repository(path)),
            folders,
            editable: format!("{sync} --locked --editable"),
            release: vec![format!("{sync} --locked --no-install-local --no-dev"), export, format!("uv pip install --no-deps {TO_LOCAL} -r /tmp/local")],
            ..
        })
    }

    // --- [POETRY]

    fn poetry(&self) -> Result<Packages, EcosystemError> {
        const SYNC: &str = "POETRY_CACHE_DIR=/root/.cache/uv/poetry poetry sync";
        let PoetryLock { package: packages } = self.lock.read(toml::from_str)?;
        let local = |kind: &str| self.places(packages.iter().map(|package| &package.source).filter(|source| source.r#type == kind).map(|source| &source.url));
        let editable = self.edited_lock("package", |mut package| {
            let is_folder = package.get("source").and_then(|source| source.get("type")?.as_str()) == Some("directory");
            package.extend(is_folder.then(|| ("develop".to_owned(), Value::Boolean(true))));
            Some(package)
        })?;
        let (folders, sources) = self.local_packages(local("directory")?, self.manifest.tool.poetry.package_mode.unwrap_or(true), [(self.lock.path.to_owned(), editable)])?;
        Ok(Packages {
            tool: Some(format!("UV_PYTHON_INSTALL_DIR=/tools UV_TOOL_BIN_DIR=/usr/local/bin uv tool install {POETRY}")),
            inputs: self.inputs(local("file")?.into_iter().chain([self.lock.path.to_owned()]), [])?,
            third_party: self.virtual_environment(None, &format!("{SYNC} --no-root --no-directory{}", self.groups.option("", " --only main")))?,
            sources,
            in_image: Some(in_repository("")),
            folders,
            editable: SYNC.to_owned(),
            release: vec![format!("{SYNC} --only main")],
        })
    }

    // --- [PIP]

    fn pylock(&self) -> Result<Packages, EcosystemError> {
        const THIRD_PARTY: &str = "pylock.third-party.toml";
        let Pylock { packages, requires_python } = self.lock.read(toml::from_str)?;
        let folders = packages.iter().filter_map(|package| package.directory.as_ref()).filter_map(|folder| Some(folder.path.as_ref()?.join(&folder.subdirectory)));
        let archives = packages.iter().flat_map(|package| iter::chain(&package.archive, &package.sdist).chain(&package.wheels)).filter_map(|file| file.path.as_ref());
        let third_party = self.edited_lock("packages", |package| (!package.contains_key("directory")).then_some(package))?;
        let local = self.edited_lock("packages", |mut package| {
            package.get_mut("directory")?.as_table_mut()?.insert("editable".to_owned(), Value::Boolean(true));
            Some(package)
        })?;
        let inputs = self.inputs(self.places(archives)?, [(join(&self.project.root, THIRD_PARTY), third_party)])?;
        self.pip(inputs, requires_python.as_deref(), self.groups.option("--group dev", ""), THIRD_PARTY, Some((self.places(folders)?, local)))
    }

    fn requirements(&self) -> Result<Packages, EcosystemError> {
        let Project { root, files, .. } = &self.project;
        let exists = |path: &String| files.contains_key(path) || files.range(join(path, "")..).next().is_some_and(|(file, _)| Path::new(file).starts_with(path));
        let references = |file: &String| {
            let paths = text(file, files)
                .unwrap_or_default()
                .lines()
                .filter_map(reference)
                .filter_map(|path| [folder(file), root.as_str()].into_iter().filter_map(|base| join_within(base, path).ok()).find(exists));
            Ok::<_, !>(paths.collect::<Vec<_>>())
        };
        let Ok(referenced) = closure([self.lock.path.to_owned()], references, Vec::clone);
        self.pip(self.inputs(referenced.into_keys(), [])?, None, "--require-hashes", REQUIREMENTS, None)
    }

    fn pip(&self, inputs: Inputs, python: Option<&str>, options: &str, lock: &str, local: Option<(BTreeSet<String>, Vec<u8>)>) -> Result<Packages, EcosystemError> {
        const LOCAL: &str = "pylock.local.toml";
        let Project { application: Application { variables, .. }, path, root, files, .. } = &self.project;
        let settings = self.project.above(path, &["pip.conf"]).filter(|file| files.get(*file).is_some_and(|settings| names_index(settings))).map(str::to_owned);
        let variables = variables.keys().map(ToString::to_string).filter(|name| name.starts_with("PIP_"));
        settings.chain(variables).next().map_or(Ok(()), |setting| Err(EcosystemError::PipSetting { setting }))?;

        let (linked, text) = local.unzip();
        let place = in_repository(path);
        let own = self.manifest.build_system.is_some().then(|| shlex::try_quote(&place)).transpose()?;
        let installs = |of_lock: &str, of_own: &str| {
            let linked = text.as_ref().map(|_| format!("uv pip install {of_lock} -r {LOCAL}"));
            linked.into_iter().chain(own.as_ref().map(|folder| format!("uv pip install --no-deps {of_own} {folder}"))).collect::<Vec<_>>()
        };
        let restored = self.groups.option(Some(format!("uv pip sync --allow-empty-requirements {lock}")), None);
        let editable = installs("--group dev", "--editable").join(" && ");
        let release = restored.into_iter().chain(installs(&format!("--no-editable {TO_LOCAL}"), TO_LOCAL)).collect();
        let (folders, sources) = self.local_packages(linked.unwrap_or_default(), own.is_some(), text.map(|text| (join(root, LOCAL), text)))?;
        Ok(Packages {
            inputs,
            third_party: self.virtual_environment(python, &format!("uv pip install {options} -r {lock}"))?,
            sources,
            in_image: Some(in_repository("")),
            folders,
            editable,
            release,
            ..
        })
    }

    // --- [SHARED]

    fn virtual_environment(&self, python: Option<&str>, install: &str) -> Result<String, EcosystemError> {
        let is_pinned = self.project.above(&self.project.path, &VERSIONS).next().is_some();
        let python = python.filter(|_| !is_pinned).map(shlex::try_quote).transpose()?.map_or_default(|range| format!(" --python {range}"));
        Ok(format!("uv venv --project {}{python} /venv && {install}", self.project.quoted()?))
    }

    fn local_packages(&self, linked: BTreeSet<String>, is_package: bool, texts: impl IntoIterator<Item = (String, Vec<u8>)>) -> Result<(BTreeSet<String>, Inputs), EcosystemError> {
        let Project { root, path, .. } = &self.project;
        let folders = linked.into_iter().chain(is_package.then(|| path.clone())).collect::<BTreeSet<_>>();
        let sources = self.project.sources(&iter::once(root).chain(&folders).cloned().collect(), [])?;
        Ok((folders, Inputs { texts: texts.into_iter().collect(), ..sources }))
    }

    fn edited_lock(&self, list: &str, edit: impl Fn(Table) -> Option<Table>) -> Result<Vec<u8>, EcosystemError> {
        let lock = self.lock.read(toml::from_str::<Table>)?;
        let packages = lock.get(list).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_table).cloned();
        let packages = Value::Array(packages.filter_map(edit).map(Value::Table).collect());
        let text = toml::to_string(&lock.into_iter().chain([(list.to_owned(), packages)]).collect::<Table>());
        text.map(String::into_bytes).map_err(EcosystemError::malformed(self.lock.path))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn compiled(hashes: &str, folders: &str) -> String { format!("{{ python -I -m compileall -qqfj0 --invalidation-mode {hashes}-hash {folders} || :; }}") }

// --- [CONTENTS]

fn reference(line: &str) -> Option<&str> {
    let mut words = line.split([' ', '\t', '=']).filter(|word| !word.is_empty());
    match words.next()? {
        "-c" | "--constraint" | "-f" | "--find-links" | "-r" | "--requirement" => words.next(),
        word => word.contains(['.', '/']).then_some(word),
    }
}

fn names_index(settings: &[u8]) -> bool {
    let options = str::from_utf8(settings).unwrap_or_default().lines().filter_map(|line| line.split_once(['=', ':']));
    options.map(|(name, _)| name.trim().to_ascii_lowercase().replace('_', "-")).any(|name| matches!(name.as_str(), "extra-index-url" | "find-links" | "index-url" | "no-index"))
}

fn without_scripts(path: String, files: &BTreeMap<String, Vec<u8>>) -> Option<(String, Vec<u8>)> {
    let manifest = files.get(&path)?;
    let reduced = table::<Table>(&path, files).ok().and_then(|mut manifest| {
        let reduce = |table: Option<&mut Value>, is_read: fn(&str) -> bool| table.and_then(Value::as_table_mut).into_iter().for_each(|table| table.retain(|field, _| is_read(field)));
        let is_metadata = |field: &str| !matches!(field, "entry-points" | "gui-scripts" | "scripts");
        reduce(manifest.get_mut("project"), is_metadata);
        reduce(manifest.get_mut("tool"), |tool| matches!(tool, "poetry" | "uv"));
        reduce(manifest.get_mut("tool").and_then(|tools| tools.get_mut("poetry")), is_metadata);
        toml::to_string(&manifest).ok()
    });
    Some((path, reduced.map_or_else(|| manifest.clone(), String::into_bytes)))
}

// --- [DISCOVERY]

fn runnable(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<(Application, Option<NEVec<String>>)>, EcosystemError> {
    let place = folder(path);
    let Manifest { project, tool: Tool { poetry, .. }, .. } = table(&join(place, MANIFEST), files)?;
    let name = project.name.as_deref().or(poetry.name.as_deref()).unwrap_or_default();
    let scripts = iter::chain(&project.scripts, &poetry.scripts).map(|(script, _)| script.as_str()).collect::<BTreeSet<_>>();
    let script = scripts.get(name).or_else(|| scripts.iter().exactly_one().ok()).copied();
    let module = name.split(['-', '_', '.']).filter(|part| !part.is_empty()).join("_").to_ascii_lowercase();
    let holds = |file: &str| files.contains_key(&join(place, file));
    let [module_main, packaged_main] = ["", "src/"].map(|parent| !module.is_empty() && holds(&format!("{parent}{module}/__main__.py")));
    let local = [("__main__.py", "."), ("main.py", "main.py")].into_iter().find(|(file, _)| holds(file)).map(|(_, file)| file);
    let is_runnable = script.is_some() || module_main || packaged_main || local.is_some();
    let application = Application { project: name.to_owned(), ecosystem: Ecosystem::Python { folder: PathBuf::from(place) }, .. };
    let environment = is_runnable.then(|| Project::new(&application, Purpose::Release, files).and_then(Environment::new)).transpose()?;
    let Some(environment) = environment else { return Ok(None) };
    let Packages { folders, in_image, .. } = (environment.lock.tool)(&environment)?;
    let is_package = folders.contains(place);
    let entry = match script.filter(|_| is_package) {
        Some(script) => Some(nev![script.to_owned()]),
        None if module_main || is_package && packaged_main => Some(nev!["python".to_owned(), "-m".to_owned(), module]),
        None => local.filter(|_| in_image.is_some()).map(|file| nev!["python".to_owned(), file.to_owned()]),
    };
    Ok(entry.map(|entry| (application, Some(entry))))
}

// --- [RECIPE]

fn read(project: Project<'_>) -> Result<Recipe, EcosystemError> {
    let environment = Environment::new(project)?;
    let Packages { tool, inputs, third_party, sources, in_image, folders, editable, release } = (environment.lock.tool)(&environment)?;
    let Environment { project, groups, .. } = &environment;
    let toolchain = Toolchain::new(project, project.images(|| Ok([&IMAGES.uv, &IMAGES.debian]))?, None, &["/root/.cache/uv"])?;
    let programs = Instruction::SearchPath("/venv/bin");
    let third_party = format!("{third_party} && {}", compiled(groups.option("checked", "unchecked"), "/python /venv"));
    let installation = match groups {
        Groups::All if !folders.is_empty() => Step { inputs: environment.installation(&folders)?, instructions: toolchain.build(Command::Shell(editable)) },
        Groups::All | Groups::Production => Step { .. },
    };
    let compiled = compiled("unchecked", &shlex::try_join(iter::once("/local").chain(in_image.as_deref()))?);
    let packaging = iter::once("mkdir /local".to_owned()).chain(release).chain([compiled]).join(" && ");
    let copies = [("/python", "/python"), ("/venv", "/venv"), ("/local", "/venv")].into_iter().chain(in_image.as_deref().map(|folder| (folder, folder)));
    let files = copies.map(|(folder, place)| from_build(folder, place)).collect();
    Ok(Recipe {
        setup: iter::once(Instruction::environment(ENVIRONMENT)).chain(tool.map(|command| toolchain.run(command))).chain([programs.clone()]).collect(),
        dependencies: Step { inputs, instructions: vec![toolchain.run(third_party)] },
        installation,
        build: Step { inputs: sources, instructions: project.command().map_or_default(|command| toolchain.build(command)) },
        packaging: toolchain.build(Command::Shell(packaging)),
        toolchain,
        environment: iter::once(programs).chain(project.authorities("/etc/ssl/cert.pem")).collect(),
        files: (project.purpose == Purpose::Release).then_some(files),
        ..
    })
}
