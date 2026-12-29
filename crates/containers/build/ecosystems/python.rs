use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use globset::Glob;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use serde::Deserialize;
use serde::de::IgnoredAny;
use toml::{Table, Value};

use crate::development::Reaction;
use crate::ecosystems::{Application, BuildInputs, Ecosystem, EcosystemError, IMAGES, Inputs, Marker, Project, in_repository, join, join_within, reachable_from, rust, text};
use crate::image::dockerfile::{Command, FileCopy, Instruction, Selection};
use crate::image::recipe::{Program, Purpose, Recipe, Toolchain, dependencies};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const MANIFEST: &str = "pyproject.toml";
const LOCKFILES: [&[(&str, Lockfile)]; 2] = [&[("uv.lock", Lockfile::Uv), ("poetry.lock", Lockfile::Poetry), ("pylock.toml", Lockfile::Pip)], &[("requirements.txt", Lockfile::Requirements)]];
const SETUP: [&str; 2] = ["setup.cfg", "setup.py"];
const ENVIRONMENT: [(&str, &str); 7] = [
    ("PYC_INVALIDATION_MODE", "UNCHECKED_HASH"),
    ("UV_COMPILE_BYTECODE", "1"),
    ("UV_LINK_MODE", "copy"),
    ("UV_PROJECT_ENVIRONMENT", "/venv"),
    ("UV_PYTHON_CACHE_DIR", "/root/.cache/uv/python"),
    ("UV_PYTHON_INSTALL_DIR", "/python"),
    ("UV_PYTHON_PREFERENCE", "only-managed"),
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Lockfile {
    Uv,
    Poetry,
    Pip,
    Requirements,
}

#[derive(Deserialize)]
struct Lock {
    package: Vec<Package>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Package {
    name: String,
    version: Option<String>,
    source: Source,
    #[serde(default)]
    dependencies: Vec<Dependency>,
    #[serde(default)]
    optional_dependencies: BTreeMap<String, Vec<Dependency>>,
    #[serde(default)]
    dev_dependencies: BTreeMap<String, Vec<Dependency>>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    version: Option<String>,
    source: Option<Source>,
}

impl Dependency {
    fn selects(&self, package: &Package) -> bool {
        self.version.as_ref().is_none_or(|version| package.version.as_ref() == Some(version)) && self.source.as_ref().is_none_or(|source| package.source == *source)
    }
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

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Distributions {
    #[serde(default, alias = "package")]
    packages: Vec<Distribution>,
    #[serde(default)]
    dependency_groups: Vec<String>,
    requires_python: Option<String>,
}

impl Distributions {
    fn local(&self, root: &str) -> Result<[BTreeSet<String>; 2], EcosystemError> {
        let folders = self.packages.iter().filter_map(Distribution::folder).map(|path| join_within(root, path));
        let archives = self.packages.iter().flat_map(Distribution::archives).map(|path| join_within(root, path));
        Ok([folders.collect::<Result<_, _>>()?, archives.collect::<Result<_, _>>()?])
    }
}

#[derive(Deserialize)]
struct Distribution {
    source: Option<Origin>,
    directory: Option<Location>,
    archive: Option<Location>,
    sdist: Option<Location>,
    #[serde(default)]
    wheels: Vec<Location>,
}

impl Distribution {
    fn folder(&self) -> Option<PathBuf> {
        match (&self.source, &self.directory) {
            (Some(Origin::Directory { url }), _) => Some(PathBuf::from(url)),
            (Some(Origin::File { .. } | Origin::Remote) | None, directory) => directory.as_ref().and_then(|folder| Some(Path::new(folder.path.as_ref()?).join(&folder.subdirectory))),
        }
    }

    fn archives(&self) -> impl Iterator<Item = &str> {
        let poetry = match &self.source {
            Some(Origin::File { url }) => Some(url.as_str()),
            Some(Origin::Directory { .. } | Origin::Remote) | None => None,
        };
        poetry.into_iter().chain([&self.archive, &self.sdist].into_iter().flatten().chain(&self.wheels).filter_map(|file| file.path.as_deref()))
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Origin {
    Directory {
        url: String,
    },
    File {
        url: String,
    },
    #[serde(other)]
    Remote,
}

#[derive(Deserialize)]
struct Location {
    path: Option<String>,
    #[serde(default)]
    subdirectory: String,
}

struct Packages {
    tool: &'static str,
    python: Option<String> = None,
    install: String,
    folders: BTreeSet<String>,
    install_local: Option<String>,
    paths: BTreeSet<String>,
    texts: BTreeMap<String, Vec<u8>> = BTreeMap::new(),
}

struct Environment {
    tool: Option<&'static str> = None,
    variables: Vec<(&'static str, String)> = Vec::new(),
    downloads: &'static [&'static str],
    inputs: Inputs,
    build: Inputs = Inputs { .. },
    omitted: BTreeSet<PathBuf> = BTreeSet::new(),
    sources: BTreeSet<String>,
    folders: BTreeSet<String>,
    install: String,
    install_local: Option<String>,
    package: Option<String> = None,
    program: Vec<FileCopy>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub(super) fn is_input(path: &Path) -> bool { is_setting(path) || path.file_name().and_then(OsStr::to_str).is_some_and(|name| name == MANIFEST || SETUP.contains(&name)) }

fn is_setting(path: &Path) -> bool {
    let is_named =
        |name: &str| matches!(name, ".python-version" | ".python-versions" | "uv.toml" | "poetry.toml" | "pip.conf") || LOCKFILES.into_iter().flatten().any(|(lockfile, _)| *lockfile == name);
    path.file_name().and_then(OsStr::to_str).is_some_and(is_named) || is_requirements(path)
}

fn is_requirements(path: &Path) -> bool {
    let is_named = |name: &OsStr| name.to_str().is_some_and(|name| ["constraints", "requirements"].iter().any(|word| name.contains(word)));
    path.extension().is_some_and(|extension| extension == "txt") && [path.file_name(), path.parent().and_then(Path::file_name)].into_iter().flatten().any(is_named)
}

fn is_compiled(path: &Path) -> bool {
    let is_source = |extension: &str| matches!(extension, "c" | "cc" | "cpp" | "cxx" | "f90" | "h" | "hh" | "hpp" | "hxx" | "pxd" | "pxi" | "pyx");
    rust::is_input(path) || path.extension().and_then(OsStr::to_str).is_some_and(is_source) || path.ends_with("CMakeLists.txt") || path.ends_with("meson.build")
}

pub(super) fn is_pip_lock(name: &str) -> bool { LOCKFILES.into_iter().flatten().any(|(file, tool)| *file == name && matches!(tool, Lockfile::Pip | Lockfile::Requirements)) }

fn table(files: &BTreeMap<String, Vec<u8>>, path: &str) -> Result<Table, EcosystemError> {
    let input = str::from_utf8(text(files.get(path).map_or_default(Vec::as_slice))).map_err(EcosystemError::malformed(path))?;
    toml::from_str(input).map_err(EcosystemError::malformed(path))
}

fn locate<'files>(folder: &Path, files: &'files BTreeMap<String, Vec<u8>>) -> Result<(Project<'files>, Marker<'files, Lockfile>), EcosystemError> {
    let (project, lock) = Project::locate(folder, &LOCKFILES, files)?;
    let lock = lock.ok_or_else(|| project.unlocked(&LOCKFILES))?;
    Ok((project, lock))
}

// --- [DISCOVERY]

pub(super) fn runnable(path: &str, folder: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<Option<(Application, NEVec<String>)>, EcosystemError> {
    let pyproject = folder.join(MANIFEST);
    let manifest_path = pyproject.to_str().unwrap_or_default();
    let metadata = table(files, manifest_path)?;
    let tool = |name: &str| metadata.get("tool")?.get(name);
    let field = |name: &str| metadata.get("project").and_then(|project| project.get(name)).or_else(|| tool("poetry")?.get(name));
    let name = field("name").and_then(Value::as_str).unwrap_or_default();
    let script = field("scripts").and_then(Value::as_table).and_then(|scripts| scripts.keys().find(|key| *key == name).or_else(|| scripts.keys().exactly_one().ok()));
    let module = name.split(['-', '_', '.']).filter(|part| !part.is_empty()).join("_").to_ascii_lowercase();
    let holds = |file: &Path| folder.join(file).to_str().is_some_and(|file| files.contains_key(file));
    let main = Path::new(&module).join("__main__.py");
    let module_main = !module.is_empty() && holds(&main);
    let packaged_main = !module.is_empty() && holds(&Path::new("src").join(main));
    let local = [("__main__.py", "."), ("main.py", "main.py")].into_iter().find(|(file, _)| holds(Path::new(file)));
    let runnable = script.is_some() || module_main || packaged_main || local.is_some();
    let selected = runnable.then(|| locate(folder, files)).transpose()?.filter(|(_, lock)| manifest_path == path || lock.path == path);
    let Some((_, lock)) = selected else { return Ok(None) };
    let packaged = metadata.contains_key("build-system");
    let installs = match lock.tool {
        Lockfile::Uv => tool("uv").and_then(|uv| uv.get("package")).and_then(Value::as_bool).unwrap_or(packaged),
        Lockfile::Poetry => tool("poetry").and_then(|poetry| poetry.get("package-mode")).and_then(Value::as_bool).unwrap_or(true),
        Lockfile::Pip | Lockfile::Requirements => packaged,
    };
    let sources = !installs || !matches!(lock.tool, Lockfile::Uv);
    let entry = match script.filter(|_| installs) {
        Some(command) => Some(NEVec::new(command.clone())),
        None if module_main || installs && packaged_main => Some(nev!["python".to_owned(), "-m".to_owned(), module]),
        None => local.filter(|_| sources).map(|(_, file)| nev!["python".to_owned(), file.to_owned()]),
    };
    let Some(entry) = entry else { return Ok(None) };
    let application = Application { project: name.to_owned(), ecosystem: Ecosystem::Python { folder: folder.to_owned() }, .. };
    read(&application, Purpose::Release, folder, files)?;
    Ok(Some((application, entry)))
}

// --- [RECIPE]

pub(super) fn read(application: &Application, purpose: Purpose, folder: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<BuildInputs, EcosystemError> {
    let (project, lock) = locate(folder, files)?;
    let Project { root, path, .. } = &project;
    let manifest = table(files, &join(path, MANIFEST))?;
    let command = application.custom().filter(|_| purpose != Purpose::Development(Reaction::Reload));
    let environment = match lock.tool {
        Lockfile::Uv => uv(&project, &lock, purpose, command.as_ref()),
        Lockfile::Poetry => standalone(&project, &manifest, poetry(&project, &lock, purpose, &manifest)?),
        Lockfile::Pip => standalone(&project, &manifest, pylock(&project, &lock, purpose, &manifest)?),
        Lockfile::Requirements => standalone(&project, &manifest, requirements(&project, &lock, purpose, &manifest)?),
    }?;
    let Environment { tool, variables, downloads, inputs, build, sources, omitted, folders, install, install_local, package, program } = environment;
    let toolchain = Toolchain::new(application, application.images(|| Ok([&IMAGES.uv, &IMAGES.debian]))?, None, downloads)?;

    let (metadata, runtime, installation) = match purpose {
        Purpose::Release => (Some(("UV_NO_INSTALLER_METADATA", "1")), Instruction::SearchPath("/venv/bin"), Inputs { .. }),
        Purpose::Development(_) => (None, Instruction::Environment(vec![("UV_NO_SYNC", "1".to_owned())]), installation(files, &folders)?),
    };
    let settings = ENVIRONMENT.into_iter().chain(metadata).map(|(name, value)| (name, value.to_owned())).chain(variables).collect();
    let tool = tool.map(|tool| [Instruction::SearchPath("/tools/bin"), toolchain.run(format!("UV_PYTHON_INSTALL_DIR=/tools/python UV_TOOL_BIN_DIR=/tools/bin uv tool install --python 3.15 {tool}"))]);
    let installing = [Instruction::Folder(in_repository(root)), dependencies(), toolchain.run(format!("{install} && {}", compiled("/python")))];

    let (install_local, command, package) = match (purpose, command) {
        (Purpose::Release, None) => (None, install_local.or(package).map(Command::Shell), None),
        (Purpose::Release | Purpose::Development(_), command) => (install_local.map(Command::Shell), command, package),
    };
    let building = |command: Option<Command>| command.map_or_else(|| Ok(Vec::new()), |command| toolchain.build(application, root, command, &[]));
    let recipe = Recipe {
        program: Program::Workspace,
        workspace: iter::once(Instruction::Environment(settings)).chain(tool.into_iter().flatten()).chain([Instruction::SearchPath("/venv/bin")]).chain(installing).collect(),
        installation: building(install_local)?,
        build: building(command)?,
        package: package.map(|command| toolchain.run(command)).into_iter().collect(),
        output: in_repository(path),
        runtime: iter::once(runtime).chain(application.authorities("/etc/ssl/cert.pem")).collect(),
        copies: ["/python", "/venv"].map(|folder| copy(folder, folder)).into_iter().chain(program).collect(),
        ..
    };
    Ok(BuildInputs { root: root.clone(), toolchain, dependencies: inputs, installation, build, sources, omitted, recipe })
}

fn copy(from: &str, to: &str) -> FileCopy { FileCopy { from: "build".to_owned(), files: Selection::Whole(from.to_owned()), to: to.to_owned() } }

fn compiled(folder: &str) -> String { format!("{{ python -I -m compileall -qfj0 --invalidation-mode unchecked-hash {folder} || :; }}") }

// --- [INPUTS]

fn reduced(manifest: &[u8]) -> Vec<u8> {
    let read = || toml::to_string(&without_scripts("", toml::from_str(str::from_utf8(text(manifest)).ok()?).ok()?)).ok();
    read().map_or_else(|| manifest.to_vec(), String::into_bytes)
}

fn without_scripts(table: &str, fields: Table) -> Table {
    let is_read = |field: &str| match (table, field) {
        ("project" | "poetry", "entry-points" | "gui-scripts" | "scripts") => false,
        ("tool", tool) => matches!(tool, "poetry" | "uv"),
        _ => true,
    };
    let read = fields.into_iter().filter(|(field, _)| is_read(field));
    let nested = read.map(|(field, value)| match value {
        Value::Table(fields) => (field.clone(), Value::Table(without_scripts(&field, fields))),
        value => (field, value),
    });
    nested.collect()
}

fn installation(files: &BTreeMap<String, Vec<u8>>, folders: &BTreeSet<String>) -> Result<Inputs, EcosystemError> {
    let read = folders.iter().map(|folder| {
        let path = join(folder, MANIFEST);
        let manifest = table(files, &path)?;
        let keys = manifest.get("tool").and_then(|tools| tools.get("uv")?.get("cache-keys")?.as_array()).into_iter().flatten();
        let keys = keys.filter_map(|key| key.as_str().or_else(|| key.get("file")?.as_str())).map(|pattern| Glob::new(pattern).map(|glob| glob.compile_matcher()));
        let keys = keys.collect::<Result<Vec<_>, _>>().map_err(EcosystemError::malformed(&*path))?;
        let is_read = |file: &Path| SETUP.iter().any(|name| file == Path::new(name)) || is_compiled(file) || keys.iter().any(|key| key.is_match(file));
        let own = files.keys().filter_map(|path| Some((path, Path::new(path).strip_prefix(folder).ok()?)));
        let modules = own.clone().filter(|(_, file)| file.extension().is_some_and(|extension| extension == "py"));
        let modules = modules.map(|(_, file)| file.iter().take(1 + usize::from(file.starts_with("src"))).collect::<PathBuf>().with_extension("")).collect::<BTreeSet<_>>();
        let state = [files.get(&path).cloned().unwrap_or_default(), modules.iter().map(|module| module.display()).join("\n").into_bytes()].concat();
        Ok::<_, EcosystemError>((own.filter(|(_, file)| is_read(file)).map(|(path, _)| path.clone()).collect::<Vec<_>>(), (path, state)))
    });
    let (paths, texts): (Vec<_>, BTreeMap<_, _>) = read.collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
    Ok(Inputs { paths: paths.into_iter().flatten().collect(), texts })
}

// --- [POETRY_AND_PIP]

fn standalone(project: &Project<'_>, manifest: &Table, packages: Packages) -> Result<Environment, EcosystemError> {
    let Project { root, path, files } = project;
    let Packages { tool, python, install, install_local, folders, paths, texts } = packages;
    let pin = project.above(path, &[".python-version", ".python-versions"]).next();
    let pip = project.above(path, &["pip.conf"]).next();
    let settings = pin.into_iter().chain(pip).chain(project.above(root, &["poetry.toml", "uv.toml"])).map(str::to_owned);
    let manifests = [root, path].map(|folder| join(folder, MANIFEST)).into_iter().filter_map(|path| Some((path.clone(), reduced(files.get(&path)?))));
    let python = python.as_deref().or_else(|| manifest.get("project")?.get("requires-python")?.as_str()).filter(|_| pin.is_none());
    let python = python.map(shlex::try_quote).transpose()?.map_or_default(|range| format!(" --python {range}"));
    let variables = [("PIP_DISABLE_PIP_VERSION_CHECK", "1"), ("PIP_PYTHON", "/venv"), ("POETRY_INSTALLER_RE_RESOLVE", "false"), ("VIRTUAL_ENV", "/venv")].map(|(name, value)| (name, value.to_owned()));
    Ok(Environment {
        tool: Some(tool),
        variables: variables.into_iter().chain(pip.map(|file| ("PIP_CONFIG_FILE", in_repository(file)))).collect(),
        downloads: &["/root/.cache/uv", "/root/.cache/pip", "/root/.cache/pypoetry"],
        inputs: Inputs { paths: settings.chain(paths).collect(), texts: manifests.chain(texts).collect() },
        sources: iter::once(root).chain(&folders).cloned().collect(),
        folders,
        install: format!("uv venv --project {}{python} /venv && {install}", project.quoted()?),
        install_local,
        program: vec![copy(&in_repository(""), &in_repository(""))],
        ..
    })
}

fn poetry(project: &Project<'_>, lock: &Marker<'_, Lockfile>, purpose: Purpose, manifest: &Table) -> Result<Packages, EcosystemError> {
    let [linked, archives] = lock.read(toml::from_str::<Distributions>)?.local(&project.root)?;
    let is_package = manifest.get("tool").and_then(|tools| tools.get("poetry")?.get("package-mode")?.as_bool()).unwrap_or(true);
    let link = |mut package: Table| {
        let is_folder = package.get("source").and_then(|source| source.get("type")?.as_str()) == Some("directory");
        package.extend(is_folder.then(|| ("develop".to_owned(), Value::Boolean(true))));
        Some(package)
    };
    let (groups, links) = match purpose {
        Purpose::Release => (" --only main", None),
        Purpose::Development(_) => ("", (!linked.is_empty()).then(|| rewritten(lock, "package", link)).transpose()?),
    };
    let file = join(&project.root, "poetry.local.lock");
    let linking = links.as_ref().map(|_| shlex::try_join([&*file, lock.path].map(in_repository).iter().map(String::as_str)).map(|files| format!("cp {files} && "))).transpose()?;
    let folders = linked.into_iter().chain(is_package.then(|| project.path.clone())).collect::<BTreeSet<_>>();
    let install_local = (!folders.is_empty()).then(|| format!("{}/tools/bin/poetry sync --compile{groups}", linking.unwrap_or_default()));
    Ok(Packages {
        tool: "poetry==2.5.3",
        install: format!("/tools/bin/poetry sync --compile --no-root --no-directory{groups}"),
        folders,
        install_local,
        paths: iter::once(lock.path.to_owned()).chain(archives).collect(),
        texts: links.map(|links| (file, links)).into_iter().collect(),
        ..
    })
}

fn pylock(project: &Project<'_>, lock: &Marker<'_, Lockfile>, purpose: Purpose, manifest: &Table) -> Result<Packages, EcosystemError> {
    let distributions = lock.read(toml::from_str::<Distributions>)?;
    let [linked, archives] = distributions.local(&project.root)?;
    let (editable, group) = match purpose {
        Purpose::Release => (None, None),
        Purpose::Development(_) => (Some(("editable".to_owned(), Value::Boolean(true))), distributions.dependency_groups.iter().find(|group| *group == "dev")),
    };
    let link = |mut package: Table| {
        package.get_mut("directory")?.as_table_mut()?.extend(editable.clone());
        Some(package)
    };
    let external = rewritten(lock, "packages", |package| (!package.contains_key("directory")).then_some(package))?;
    let links = (!linked.is_empty()).then(|| rewritten(lock, "packages", link)).transpose()?;
    let install = |path: &str| {
        let file = in_repository(path);
        let group = group.map(|group| format!("{file}:{group}"));
        shlex::try_join(["-r", file.as_str()].into_iter().chain(group.iter().flat_map(|group| ["--group", group.as_str()]))).map(|files| format!("/tools/bin/pip install --no-deps {files}"))
    };
    let file = join(&project.root, "pylock.local.toml");
    let install_linked = links.as_ref().map(|_| Ok::<_, EcosystemError>(format!("{} && rm {}", install(&file)?, shlex::try_quote(&in_repository(&file))?))).transpose()?;
    let own = install_project(project, purpose, manifest)?;
    Ok(Packages {
        tool: "pip==26.3.1",
        python: distributions.requires_python,
        install: install(lock.path)?,
        folders: linked.into_iter().chain(own.as_ref().map(|_| project.path.clone())).collect(),
        install_local: install_linked.into_iter().chain(own).reduce(|linked, own| format!("{linked} && {own}")),
        paths: archives,
        texts: iter::once((lock.path.to_owned(), external)).chain(links.map(|links| (file, links))).collect(),
    })
}

fn requirements(project: &Project<'_>, lock: &Marker<'_, Lockfile>, purpose: Purpose, manifest: &Table) -> Result<Packages, EcosystemError> {
    let Project { root, path, files } = project;
    let exists = |path: &String| files.contains_key(path) || files.range(join(path, "")..).next().is_some_and(|(file, _)| Path::new(file).starts_with(path));
    let referenced = reachable_from([lock.path.to_owned()], |file| {
        let folder = Path::new(file).parent().and_then(Path::to_str).unwrap_or_default();
        let lines = files.get(file).filter(|_| is_requirements(Path::new(file))).and_then(|bytes| str::from_utf8(text(bytes)).ok()).unwrap_or_default().lines();
        let paths = lines.filter_map(reference).filter_map(|path| [folder, root.as_str()].into_iter().filter_map(|base| join_within(base, path).ok()).find(exists));
        Ok::<_, !>(paths.collect())
    });
    let install_local = install_project(project, purpose, manifest)?;
    Ok(Packages {
        tool: "pip==26.3.1",
        install: format!("/tools/bin/pip install --require-hashes -r {}", shlex::try_quote(&in_repository(lock.path))?),
        folders: install_local.iter().map(|_| path.clone()).collect(),
        install_local,
        paths: referenced.into_ok().into_keys().collect(),
        ..
    })
}

fn reference(line: &str) -> Option<&str> {
    let mut words = line.split([' ', '\t', '=']).filter(|word| !word.is_empty());
    match words.next()? {
        "-c" | "--constraint" | "-f" | "--find-links" | "-r" | "--requirement" => words.next(),
        word => word.contains(['.', '/']).then_some(word),
    }
}

fn install_project(project: &Project<'_>, purpose: Purpose, manifest: &Table) -> Result<Option<String>, EcosystemError> {
    let editable = match purpose {
        Purpose::Release => "",
        Purpose::Development(_) => "--editable ",
    };
    let folder = in_repository(&project.path);
    let folder = manifest.contains_key("build-system").then(|| shlex::try_quote(&folder)).transpose()?;
    Ok(folder.map(|folder| format!("/tools/bin/pip install --no-deps {editable}{folder}")))
}

fn rewritten(lock: &Marker<'_, Lockfile>, field: &str, rewrite: impl Fn(Table) -> Option<Table>) -> Result<Vec<u8>, EcosystemError> {
    let mut table = lock.read(toml::from_str::<Table>)?;
    let packages = if let Some(Value::Array(packages)) = table.remove(field) { packages } else { Vec::new() };
    let tables = packages.into_iter().filter_map(|package| if let Value::Table(package) = package { Some(package) } else { None });
    table.insert(field.to_owned(), Value::Array(tables.filter_map(rewrite).map(Value::Table).collect()));
    toml::to_string(&table).map(String::into_bytes).map_err(EcosystemError::malformed(lock.path))
}

// --- [UV]

fn uv(project: &Project<'_>, lock: &Marker<'_, Lockfile>, purpose: Purpose, command: Option<&Command>) -> Result<Environment, EcosystemError> {
    let Project { root, path, files } = project;
    let Lock { package: packages } = lock.read(toml::from_str)?;
    let members = packages.iter().enumerate().filter_map(|(index, package)| match &package.source {
        Source::Editable(at) | Source::Virtual(at) => Some((at, index, package)),
        Source::Path(_) | Source::Remote(_) => None,
    });
    let (_, start, app) = members.clone().find(|(at, ..)| join_within(root, at).is_ok_and(|at| at == *path)).ok_or_else(|| project.unlisted())?;
    let by_name = packages.iter().enumerate().into_group_map_by(|(_, package)| package.name.as_str());
    let excluded = match purpose {
        Purpose::Release => Some("dev"),
        Purpose::Development(_) => None,
    };
    let linked = reachable_from([start], |&index| {
        let package = packages.get(index).ok_or_else(|| project.unlisted())?;
        let groups = package.dev_dependencies.iter().filter(|(group, _)| excluded != Some(group.as_str())).map(|(_, table)| table);
        let tables = iter::once(&package.dependencies).chain(package.optional_dependencies.values()).chain(groups);
        let resolved =
            tables.flatten().flat_map(|dependency| by_name.get(dependency.name.as_str()).into_iter().flatten().filter_map(move |&(id, candidate)| dependency.selects(candidate).then_some(id)));
        Ok::<_, EcosystemError>(resolved.collect())
    })?;
    let located = |selects: fn(&Source) -> bool| {
        let selected = members.clone().filter(|(_, index, package)| linked.contains_key(index) && selects(&package.source));
        selected.map(|(at, ..)| join_within(root, at)).collect::<Result<BTreeSet<_>, _>>()
    };
    let (folders, unpackaged) = (located(|source| matches!(source, Source::Editable(_)))?, located(|source| matches!(source, Source::Virtual(_)))?);
    let archives = linked.keys().filter_map(|&index| match &packages.get(index)?.source {
        Source::Path(at) if !at.contains("://") => Some(join_within(root, at)),
        _ => None,
    });
    let archives = archives.collect::<Result<BTreeSet<_>, _>>()?;

    let members = members.filter_map(|(at, ..)| join_within(root, at).ok()).collect::<BTreeSet<_>>();
    let manifests = members.iter().chain([root]).map(|at| join(at, MANIFEST)).filter_map(|path| Some((path.clone(), reduced(files.get(&path)?)))).collect();
    let at_root = |is_read: fn(&Path) -> bool| files.keys().filter(move |file| Path::new(file).parent() == Some(Path::new(root)) && is_read(Path::new(file))).cloned();
    let settings = match files.get_key_value(&join(root, "uv.toml")) {
        Some((file, _)) => table(files, file)?,
        None => table(files, &join(root, MANIFEST))?.get("tool").and_then(|tools| tools.get("uv")?.as_table()).cloned().unwrap_or_default(),
    };
    let wheels = settings.get("find-links").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).filter(|url| !url.contains("://")).map(|folder| join_within(root, folder));
    let sources = &(&folders | &unpackaged) | &archives;
    let pin = project.above(path, &[".python-version", ".python-versions"]).next().map(str::to_owned);
    let paths = at_root(is_setting).chain(pin).chain(archives).map(Ok).chain(wheels).collect::<Result<_, _>>()?;

    let (member, folder) = (project.quoted()?, in_repository(path));
    let program = match &app.source {
        Source::Virtual(_) => Some(copy(&folder, &folder)),
        Source::Editable(_) | Source::Path(_) | Source::Remote(_) => None,
    };
    let groups = match (purpose, command) {
        (Purpose::Release, None) => " --no-dev",
        (Purpose::Release, Some(_)) | (Purpose::Development(_), _) => "",
    };
    let (install_local, package) = match purpose {
        Purpose::Development(_) => ((!folders.is_empty()).then(|| format!("UV_COMPILE_BYTECODE=0 uv sync --project {member} --locked --editable")), None),
        Purpose::Release => {
            let compiling = program.iter().map(|_| format!(" && {}", compiled(&member))).join("");
            let sync = format!(
                "UV_COMPILE_BYTECODE=0 uv sync --project {member} --locked --no-install-local --no-dev \
                 && uv export -q --project {member} --frozen --no-dev --no-hashes --no-editable --only-emit-local -o /tmp/local \
                 && mkdir /local && uv pip install --python /venv --no-deps --prefix /local -r /tmp/local{compiling}"
            );
            (None, Some(sync))
        }
    };
    Ok(Environment {
        downloads: &["/root/.cache/uv"],
        inputs: Inputs { paths, texts: manifests },
        build: Inputs { paths: at_root(is_input).collect(), .. },
        omitted: BuildInputs::omitted(members.iter().map(String::as_str), &sources),
        sources,
        folders,
        install: format!("uv sync --project {member} --frozen --no-install-local{groups}"),
        install_local,
        package,
        program: iter::once(copy("/local", "/venv")).chain(program).collect(),
        ..
    })
}
