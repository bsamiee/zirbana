use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use globset::{Glob, GlobSet};
use itertools::{Either, Itertools};
use nonempty_collections::nev;
use petgraph::data::{Element, FromElements};
use petgraph::graph::DiGraph;
use petgraph::visit::{Dfs, Walker};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use toml::{Table, Value};

use crate::dockerfile::{Command, Instruction, Selection};
use crate::ecosystems::recipe::{Inputs, Program, Purpose, Recipe, Step, Toolchain, from_build};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, IMAGES, Marker, Project, Role, Runnable, folder, in_repository, join, join_within, reachable_from, rust, text};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const MANIFEST: &str = "pyproject.toml";
const LOCKFILES: [&[(&str, Lockfile)]; 2] = [&[("uv.lock", Lockfile::Uv), ("poetry.lock", Lockfile::Poetry), ("pylock.toml", Lockfile::Pylock)], &[("requirements.txt", Lockfile::Requirements)]];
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

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Lockfile {
    Uv,
    Poetry,
    Pylock,
    Requirements,
}

// --- [TABLES]

macro_rules! tables {
    ($($name:ident { $($field:ident: $type:ty),+ $(,)? })+) => {$(
        #[derive(Default, Deserialize)]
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
        source: Option<Source>,
        dependencies: Vec<Dependency>,
        optional_dependencies: BTreeMap<String, Vec<Dependency>>,
        dev_dependencies: BTreeMap<String, Vec<Dependency>>,
    }
    Dependency { name: String, version: Option<String>, source: Option<Source> }

    Pylock { packages: Vec<Distribution>, requires_python: Option<String> }
    Distribution { archive: Option<Location>, directory: Option<Location>, sdist: Option<Location>, wheels: Vec<Location> }
    Location { path: Option<PathBuf>, subdirectory: PathBuf }
}

impl Package {
    fn folder(&self) -> Option<&str> {
        match self.source.as_ref()? {
            Source::Editable(folder) | Source::Virtual(folder) => Some(folder),
            Source::Path(_) | Source::Remote(_) => None,
        }
    }

    fn archive(&self) -> Option<&str> {
        match self.source.as_ref()? {
            Source::Path(file) if !file.contains("://") => Some(file),
            Source::Editable(_) | Source::Virtual(_) | Source::Path(_) | Source::Remote(_) => None,
        }
    }

    fn requirements(&self, groups: Groups) -> impl Iterator<Item = &Dependency> {
        let groups = self.dev_dependencies.iter().filter(move |(group, _)| groups == Groups::All || group.as_str() != "dev").map(|(_, group)| group);
        iter::once(&self.dependencies).chain(self.optional_dependencies.values()).chain(groups).flatten()
    }
}

impl Dependency {
    fn selects(&self, package: &Package) -> bool { (self.version.is_none() || self.version == package.version) && (self.source.is_none() || self.source == package.source) }
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Source {
    #[serde(alias = "directory")]
    Editable(String),
    Virtual(String),
    #[serde(alias = "registry")]
    Path(String),
    #[serde(untagged)]
    Remote(IgnoredAny),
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
    local: LocalPackages,
    editable: String,
    release: Vec<String>,
}

struct LocalPackages {
    folders: BTreeSet<String>,
    sources: Inputs,
    in_image: Option<String>,
}

// --- [ENVIRONMENTS]

struct Environment<'files> {
    application: &'files Application,
    purpose: Purpose,
    groups: Groups,
    project: Project<'files>,
    lock: Marker<'files, Lockfile>,
    manifest: Manifest,
}

impl<'files> Environment<'files> {
    fn new(application: &'files Application, purpose: Purpose, folder: &Path, files: &'files BTreeMap<String, Vec<u8>>) -> Result<Self, EcosystemError> {
        let (project, lock) = Project::locked(folder, &LOCKFILES, files)?;
        let manifest = table(&join(&project.path, MANIFEST), files)?;
        let groups = match (purpose, &application.command) {
            (Purpose::Release, None) => Groups::Production,
            (Purpose::Release, Some(_)) | (Purpose::Development(_), _) => Groups::All,
        };
        Ok(Self { application, purpose, groups, project, lock, manifest })
    }

    fn packages(&self) -> Result<Packages, EcosystemError> {
        match self.lock.tool {
            Lockfile::Uv => self.uv(),
            Lockfile::Poetry => self.poetry(),
            Lockfile::Pylock => self.pylock(),
            Lockfile::Requirements => self.requirements(),
        }
    }

    fn recipe(&self, packages: Packages) -> Result<Recipe, EcosystemError> {
        let Self { application, purpose, groups, project, .. } = self;
        let Packages { tool, inputs, third_party, local: LocalPackages { folders, sources, in_image }, editable, release } = packages;
        let toolchain = Toolchain::new(application, project, application.images(|| Ok([&IMAGES.uv, &IMAGES.debian]))?, None, &["/root/.cache/uv"])?;
        let variables = Instruction::Environment(ENVIRONMENT.map(|(name, value)| (name, value.to_owned())).into());
        let tool = tool.map(|command| toolchain.run(command));
        let third_party = toolchain.run(format!("{third_party} && {}", compiled(groups.option("checked", "unchecked"), "/python /venv")));
        let editable = match groups {
            Groups::All if !folders.is_empty() => toolchain.build(Command::Shell(editable)),
            Groups::All | Groups::Production => Vec::new(),
        };
        let command = application.custom(*purpose).map(|command| toolchain.build(command));
        let authorities = application.authorities("/etc/ssl/cert.pem").into_iter();
        let (build, program) = match purpose {
            Purpose::Release => {
                let compiled = compiled("unchecked", &shlex::try_join(iter::once("/local").chain(in_image.as_deref()))?);
                let packaging = toolchain.build(Command::Shell(iter::once("mkdir /local".to_owned()).chain(release).chain([compiled]).join(" && ")));
                let (build, packaging) = match command {
                    Some(command) => (command, packaging),
                    None => (packaging, Vec::new()),
                };
                let copies = [("/python", "/python"), ("/venv", "/venv"), ("/local", "/venv")].into_iter().chain(in_image.as_deref().map(|folder| (folder, folder)));
                let files = copies.map(|(folder, place)| from_build(Selection::Whole(folder.to_owned()), place)).collect();
                (build, Program::Runtime { packaging, environment: iter::once(Instruction::SearchPath("/venv/bin")).chain(authorities).collect(), files })
            }
            Purpose::Development(_) => (command.unwrap_or_default(), Program::Workspace { environment: authorities.collect() }),
        };
        let folder = in_repository(&project.path);
        Ok(Recipe {
            setup: iter::once(variables).chain(tool).chain([Instruction::SearchPath("/venv/bin")]).collect(),
            dependencies: Step { inputs, instructions: vec![third_party] },
            installation: Step { inputs: self.installation(&folders)?, instructions: editable },
            build: Step { inputs: sources, instructions: build },
            toolchain,
            folder: Some(folder.clone()),
            output: folder,
            program,
            ..
        })
    }

    // --- [INPUTS]

    fn inputs(&self, paths: impl IntoIterator<Item = String>, texts: impl IntoIterator<Item = (String, Vec<u8>)>) -> Result<Inputs, EcosystemError> {
        let Project { root, path, files } = &self.project;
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
        let files = self.project.files;
        let packages = folders.iter().map(|folder| {
            let manifest = join(folder, MANIFEST);
            let Uv { cache_keys, .. } = table::<Manifest>(&manifest, files)?.tool.uv;
            let keys = cache_keys.iter().filter_map(|key| key.as_str().or_else(|| key.get("file")?.as_str()));
            let patterns = keys.chain(BUILD_FILES).map(Glob::new).collect::<Result<Vec<_>, _>>().and_then(GlobSet::new);
            Ok((folder.as_str(), patterns.map_err(EcosystemError::malformed(manifest))?))
        });
        let packages = packages.collect::<Result<Vec<_>, EcosystemError>>()?;
        let own = packages.iter().flat_map(|(folder, patterns)| files.keys().filter_map(move |path| Some((path, *folder, Path::new(path).strip_prefix(folder).ok()?, patterns))));
        let read = own.filter_map(|(path, folder, file, patterns)| match file.extension().and_then(OsStr::to_str) {
            _ if patterns.is_match(file) || rust::role(file).is_some() => Some(Either::Left(path.clone())),
            Some("py") => {
                let module = file.iter().take(1 + usize::from(file.starts_with("src"))).collect::<PathBuf>().with_extension("");
                Some(Either::Right(Path::new(folder).join(module).join("__init__.py").display().to_string()))
            }
            _ => None,
        });
        let (build_files, modules): (BTreeSet<_>, BTreeSet<_>) = read.partition_map(|file| file);
        let texts = (&modules - &build_files).into_iter().map(|module| (module, Vec::new())).collect();
        let stated = self.application.inputs.iter().filter(|_| self.application.command.is_none()).flatten().map(|path| join_within("", path));
        Ok(Inputs { paths: build_files.into_iter().chain([self.lock.path.to_owned()]).map(Ok).chain(stated).collect::<Result<_, _>>()?, texts, .. })
    }

    fn places(&self, paths: impl Iterator<Item: AsRef<Path>>) -> Result<BTreeSet<String>, EcosystemError> { paths.map(|path| join_within(&self.project.root, path)).collect() }

    // --- [UV]

    fn uv(&self) -> Result<Packages, EcosystemError> {
        let Project { root, path, files } = &self.project;
        let UvLock { package: packages } = self.lock.read(toml::from_str)?;
        let named = packages.iter().enumerate().into_group_map_by(|(_, package)| package.name.as_str());
        let uses = packages.iter().enumerate().flat_map(|(source, package)| {
            let used = package.requirements(self.groups).flat_map(|used| named.get(used.name.as_str()).into_iter().flatten().filter(move |(_, package)| used.selects(package)));
            used.map(move |&(target, _)| Element::Edge { source, target, weight: () })
        });
        let graph = DiGraph::<&Package, ()>::from_elements(packages.iter().map(|weight| Element::Node { weight }).chain(uses));
        let is_app = |package: &Package| package.folder().is_some_and(|folder| join_within(root, folder).is_ok_and(|folder| folder == *path));
        let app = graph.node_indices().find(|&index| is_app(graph[index])).ok_or_else(|| self.project.unlisted())?;
        let used = Dfs::new(&graph, app).iter(&graph).map(|index| graph[index]).collect::<Vec<_>>();
        let folders = self.places(used.iter().filter(|package| matches!(package.source, Some(Source::Editable(_)))).filter_map(|package| package.folder()))?;
        let sources = self.places(used.iter().filter_map(|package| package.folder()))?.into_iter().chain(self.project.above(root, &[MANIFEST]).map(str::to_owned)).collect();
        let archives = self.places(used.iter().filter_map(|package| package.archive()))?;
        let members = packages.iter().filter_map(|package| join_within(root, package.folder()?).ok()).collect::<BTreeSet<_>>();

        let member = self.project.quoted()?;
        let sync = format!("uv sync --project {member}");
        let export = format!("uv export -q --project {member} --frozen --no-dev --no-hashes --no-editable --only-emit-local -o /tmp/local");
        let in_image = (self.application.command.is_some() || !folders.contains(path)).then(|| in_repository(path));
        Ok(Packages {
            inputs: self.inputs(archives.into_iter().chain([self.lock.path.to_owned()]), members.iter().filter_map(|member| without_scripts(join(member, MANIFEST), files)))?,
            third_party: format!("{sync} --frozen --no-install-local{}", self.groups.option("", " --no-dev")),
            local: LocalPackages { folders, sources: Inputs { paths: sources, .. }.without(members.iter().map(String::as_str)), in_image },
            editable: format!("{sync} --locked --editable"),
            release: vec![format!("{sync} --locked --no-install-local --no-dev"), export, format!("uv pip install --no-deps {TO_LOCAL} -r /tmp/local")],
            ..
        })
    }

    // --- [POETRY]

    fn poetry(&self) -> Result<Packages, EcosystemError> {
        const SYNC: &str = "POETRY_CACHE_DIR=/root/.cache/uv/poetry poetry sync";
        fn source<'lock>(package: &'lock Table, kind: &str) -> Option<&'lock str> {
            let origin = package.get("source")?;
            origin.get("url")?.as_str().filter(|_| origin.get("type").and_then(Value::as_str) == Some(kind))
        }
        let lock = self.lock.read(toml::from_str::<Table>)?;
        let local = |kind| self.places(packages(&lock, "package").filter_map(|package| source(package, kind)));
        let editable = self.edited_lock("package", |mut package| {
            let develop = source(&package, "directory").map(|_| ("develop".to_owned(), Value::Boolean(true)));
            package.extend(develop);
            Some(package)
        })?;
        let is_package = self.manifest.tool.poetry.package_mode.unwrap_or(true);
        Ok(Packages {
            tool: Some(format!("UV_PYTHON_INSTALL_DIR=/tools UV_TOOL_BIN_DIR=/usr/local/bin uv tool install {POETRY}")),
            inputs: self.inputs(local("file")?.into_iter().chain([self.lock.path.to_owned()]), [])?,
            third_party: self.virtual_environment(None, &format!("{SYNC} --no-root --no-directory{}", self.groups.option("", " --only main")))?,
            local: self.local_packages(local("directory")?, is_package, [(self.lock.path.to_owned(), editable)].into()),
            editable: SYNC.to_owned(),
            release: vec![format!("{SYNC} --only main")],
        })
    }

    // --- [PIP]

    fn pylock(&self) -> Result<Packages, EcosystemError> {
        let Pylock { packages, requires_python } = self.lock.read(toml::from_str)?;
        let folders = packages.iter().filter_map(|package| package.directory.as_ref()).filter_map(|folder| Some(folder.path.as_ref()?.join(&folder.subdirectory)));
        let archives = packages.iter().flat_map(|package| iter::chain(&package.archive, &package.sdist).chain(&package.wheels)).filter_map(|file| file.path.as_ref());
        let third_party = self.edited_lock("packages", |package| (!package.contains_key("directory")).then_some(package))?;
        let local = self.edited_lock("packages", |mut package| {
            package.get_mut("directory")?.as_table_mut()?.insert("editable".to_owned(), Value::Boolean(true));
            Some(package)
        })?;
        let [third_party, local] = [("pylock.third-party.toml", third_party), ("pylock.local.toml", local)].map(|(name, lock)| (join(&self.project.root, name), lock));
        let restored = self.groups.option(Some("uv pip sync --allow-empty-requirements pylock.third-party.toml".to_owned()), None);
        Ok(Packages {
            inputs: self.inputs(self.places(archives)?, [third_party])?,
            third_party: self.pip_environment(requires_python.as_deref(), &format!("{} -r pylock.third-party.toml", self.groups.option(" --group dev", "")))?,
            local: self.local_packages(self.places(folders)?, self.manifest.build_system.is_some(), [local].into()),
            editable: iter::once("uv pip install --group dev -r pylock.local.toml".to_owned()).chain(self.project_install("--editable")?).join(" && "),
            release: restored.into_iter().chain([format!("uv pip install --no-editable {TO_LOCAL} -r pylock.local.toml")]).chain(self.project_install(TO_LOCAL)?).collect(),
            ..
        })
    }

    fn requirements(&self) -> Result<Packages, EcosystemError> {
        let Project { root, files, .. } = &self.project;
        let exists = |path: &String| files.contains_key(path) || files.range(join(path, "")..).next().is_some_and(|(file, _)| Path::new(file).starts_with(path));
        let referenced = reachable_from([self.lock.path.to_owned()], |file| {
            let lines = files.get(file).filter(|_| is_requirements(Path::new(file))).and_then(|bytes| str::from_utf8(text(bytes)).ok()).unwrap_or_default().lines();
            let paths = lines.filter_map(reference).filter_map(|path| [folder(file), root.as_str()].into_iter().filter_map(|base| join_within(base, path).ok()).find(exists));
            Ok::<_, !>(paths.collect())
        });
        let restored = self.groups.option(Some("uv pip sync --allow-empty-requirements requirements.txt".to_owned()), None);
        Ok(Packages {
            inputs: self.inputs(referenced.into_ok().into_keys(), [])?,
            third_party: self.pip_environment(None, " --require-hashes -r requirements.txt")?,
            local: self.local_packages(BTreeSet::new(), self.manifest.build_system.is_some(), BTreeMap::new()),
            editable: self.project_install("--editable")?.unwrap_or_default(),
            release: restored.into_iter().chain(self.project_install(TO_LOCAL)?).collect(),
            ..
        })
    }

    fn pip_environment(&self, python: Option<&str>, options: &str) -> Result<String, EcosystemError> {
        let Self { application: Application { arguments, secrets, .. }, project: Project { path, files, .. }, .. } = self;
        let files = self.project.above(path, &["pip.conf"]).filter(|file| files.get(*file).is_some_and(|settings| names_index(settings))).map(str::to_owned);
        let variables = arguments.keys().chain(secrets).map(ToString::to_string).filter(|name| name.starts_with("PIP_"));
        match files.chain(variables).next() {
            Some(setting) => Err(EcosystemError::PipSetting { setting }),
            None => self.virtual_environment(python, &format!("uv pip install{options}")),
        }
    }

    fn project_install(&self, options: &str) -> Result<Option<String>, EcosystemError> {
        let folder = in_repository(&self.project.path);
        let folder = self.manifest.build_system.is_some().then(|| shlex::try_quote(&folder)).transpose()?;
        Ok(folder.map(|folder| format!("uv pip install --no-deps {options} {folder}")))
    }

    // --- [SHARED]

    fn virtual_environment(&self, python: Option<&str>, install: &str) -> Result<String, EcosystemError> {
        let is_pinned = self.project.above(&self.project.path, &VERSIONS).next().is_some();
        let python = python.filter(|_| !is_pinned).map(shlex::try_quote).transpose()?.map_or_default(|range| format!(" --python {range}"));
        Ok(format!("uv venv --project {}{python} /venv && {install}", self.project.quoted()?))
    }

    fn local_packages(&self, linked: BTreeSet<String>, is_package: bool, texts: BTreeMap<String, Vec<u8>>) -> LocalPackages {
        let Project { root, path, .. } = &self.project;
        let folders = linked.into_iter().chain(is_package.then(|| path.clone())).collect::<BTreeSet<_>>();
        let paths = iter::once(root).chain(&folders).cloned().collect();
        LocalPackages { folders, sources: Inputs { paths, texts, .. }, in_image: Some(in_repository("")) }
    }

    fn edited_lock(&self, list: &str, edit: impl Fn(Table) -> Option<Table>) -> Result<Vec<u8>, EcosystemError> {
        let lock = self.lock.read(toml::from_str::<Table>)?;
        let packages = Value::Array(packages(&lock, list).cloned().filter_map(edit).map(Value::Table).collect());
        let text = toml::to_string(&lock.into_iter().chain([(list.to_owned(), packages)]).collect::<Table>());
        text.map(String::into_bytes).map_err(EcosystemError::malformed(self.lock.path))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn compiled(hashes: &str, folders: &str) -> String { format!("{{ python -I -m compileall -qqfj0 --invalidation-mode {hashes}-hash {folders} || :; }}") }

// --- [FILES]

pub(super) fn role(path: &Path) -> Option<Role> {
    let name = path.file_name()?.to_str()?;
    let is_setting = matches!(name, MANIFEST | "pip.conf" | "setup.cfg" | "setup.py") || iter::chain(VERSIONS, OPTIONS).any(|setting| setting == name);
    (is_setting || LOCKFILES.into_iter().flatten().any(|(lockfile, _)| *lockfile == name) || is_requirements(path)).then_some(Role::Dependency)
}

fn is_requirements(path: &Path) -> bool {
    let is_named = |name: &OsStr| name.to_str().is_some_and(|name| ["constraints", "requirements"].iter().any(|word| name.contains(word)));
    path.extension().is_some_and(|extension| extension == "txt") && [path.file_name(), path.parent().and_then(Path::file_name)].into_iter().flatten().any(is_named)
}

pub(super) fn is_pip_lock(name: &str) -> bool { LOCKFILES.into_iter().flatten().any(|(file, tool)| *file == name && matches!(tool, Lockfile::Pylock | Lockfile::Requirements)) }

// --- [CONTENTS]

fn table<T: DeserializeOwned>(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<T, EcosystemError> {
    let input = str::from_utf8(text(files.get(path).map_or_default(Vec::as_slice))).map_err(EcosystemError::malformed(path))?;
    toml::from_str(input).map_err(EcosystemError::malformed(path))
}

fn packages<'lock>(lock: &'lock Table, list: &str) -> impl Iterator<Item = &'lock Table> { lock.get(list).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_table) }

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
    fn read(table: &str, fields: Table) -> Table {
        let is_read = |field: &str| match table {
            "project" | "poetry" => !matches!(field, "entry-points" | "gui-scripts" | "scripts"),
            "tool" => matches!(field, "poetry" | "uv"),
            _ => true,
        };
        let fields = fields.into_iter().filter(|(field, _)| is_read(field));
        let fields = fields.map(|(field, value)| match value {
            Value::Table(fields) => (field.clone(), Value::Table(read(&field, fields))),
            value => (field, value),
        });
        fields.collect()
    }
    let manifest = files.get(&path)?;
    let reduced = str::from_utf8(text(manifest)).ok().and_then(|text| toml::to_string(&read("", toml::from_str(text).ok()?)).ok());
    Some((path, reduced.map_or_else(|| manifest.clone(), String::into_bytes)))
}

// --- [DISCOVERY]

pub(super) fn runnable(path: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<Runnable>, EcosystemError> {
    let (place, pyproject) = (folder(path), join(folder(path), MANIFEST));
    let Manifest { project, tool: Tool { poetry, .. }, .. } = table(&pyproject, files)?;
    let name = project.name.as_deref().or(poetry.name.as_deref()).unwrap_or_default();
    let scripts = iter::chain(&project.scripts, &poetry.scripts).map(|(script, _)| script.as_str()).collect::<BTreeSet<_>>();
    let script = scripts.get(name).or_else(|| scripts.iter().exactly_one().ok()).copied();
    let module = name.split(['-', '_', '.']).filter(|part| !part.is_empty()).join("_").to_ascii_lowercase();
    let holds = |file: &str| files.contains_key(&join(place, file));
    let [module_main, packaged_main] = ["", "src/"].map(|parent| !module.is_empty() && holds(&format!("{parent}{module}/__main__.py")));
    let local = [("__main__.py", "."), ("main.py", "main.py")].into_iter().find(|(file, _)| holds(file)).map(|(_, file)| file);
    let is_runnable = script.is_some() || module_main || packaged_main || local.is_some();
    let application = Application { project: name.to_owned(), ecosystem: Ecosystem::Python { folder: PathBuf::from(place) }, .. };
    let environment = is_runnable.then(|| Environment::new(&application, Purpose::Release, Path::new(place), files)).transpose()?;
    let Some(environment) = environment.filter(|environment| pyproject == path || environment.lock.path == path) else { return Ok(None) };
    let packages = environment.packages()?;
    let (is_package, has_sources) = (packages.local.folders.contains(&environment.project.path), packages.local.in_image.is_some());
    environment.recipe(packages)?;
    let entry = match script.filter(|_| is_package) {
        Some(script) => Some(nev![script.to_owned()]),
        None if module_main || is_package && packaged_main => Some(nev!["python".to_owned(), "-m".to_owned(), module]),
        None => local.filter(|_| has_sources).map(|file| nev!["python".to_owned(), file.to_owned()]),
    };
    Ok(entry.map(|entry| Runnable { application, entry: Some(entry) }))
}

// --- [RECIPE]

pub(super) fn read(application: &Application, purpose: Purpose, folder: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<Recipe, EcosystemError> {
    let environment = Environment::new(application, purpose, folder, files)?;
    environment.recipe(environment.packages()?)
}
