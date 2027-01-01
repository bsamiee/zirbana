use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use globset::{Glob, GlobSet};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use serde::Deserialize;
use serde::de::IgnoredAny;
use toml::{Table, Value};

use crate::dockerfile::Instruction;
use crate::ecosystems::recipe::{Inputs, Purpose, Recipe, Step, Toolchain, from_build, shell};
use crate::ecosystems::{Application, Ecosystem, EcosystemError, FileRole, IMAGES, Language, Project, Reading, closure, folder, in_repository, join, join_within, patterns, rust, table, text};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "pyproject.toml";
const REQUIREMENTS: &str = "requirements.txt";
const VERSIONS: [&str; 2] = [".python-version", ".python-versions"];
const OPTIONS: [&str; 2] = ["poetry.toml", "uv.toml"];
const TO_LOCAL: &str = "--no-installer-metadata --python /venv --prefix /local";

const LOCKFILES: [&[(&str, fn(&Environment<'_>) -> Result<Packages, EcosystemError>)]; 2] = [&[("uv.lock", uv), ("poetry.lock", poetry), ("pylock.toml", pylock)], &[(REQUIREMENTS, requirements)]];

pub(super) static LANGUAGE: Language = Language {
    projects: &[MANIFEST, "pylock.toml", REQUIREMENTS],
    roles: LazyLock::new(|| {
        let locks = LOCKFILES.into_iter().flatten().map(|(file, _)| *file);
        let settings = [MANIFEST, "pip.conf", "setup.{cfg,py}", "*{constraints,requirements}*.txt", "*{constraints,requirements}*/*.txt"];
        patterns([(FileRole::Dependency, locks.chain(VERSIONS).chain(OPTIONS).chain(settings).collect())])
    }),
    runnable,
    read: |project| Ok(Reading::Recipe(Box::new(read(project)?))),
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
    Metadata { name: Option<String>, package_mode: Option<bool>, scripts: Table }
    Tool { poetry: Metadata, uv: Uv }
    Uv { cache_keys: Vec<Value>, find_links: Vec<String> }

    UvLock { package: Vec<Package> }
    Package {
        name: String,
        version: Option<String>,
        source: Option<Source>,
        dependencies: Vec<Package>,
        optional_dependencies: BTreeMap<String, Vec<Package>>,
        dev_dependencies: BTreeMap<String, Vec<Package>>,
    }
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
    fn requirements(&self, with_dev: bool) -> impl Iterator<Item = &Self> {
        let groups = self.dev_dependencies.iter().filter(move |(group, _)| with_dev || group.as_str() != "dev").map(|(_, group)| group);
        iter::once(&self.dependencies).chain(self.optional_dependencies.values()).chain(groups).flatten()
    }

    fn selects(&self, package: &Self) -> bool { self.name == package.name && (self.version.is_none() || self.version == package.version) && (self.source.is_none() || self.source == package.source) }
}

// --- [PACKAGES]

struct Packages {
    tool: Option<&'static str> = None,
    inputs: Inputs = Inputs { .. },
    third_party: String,
    sources: Inputs,
    in_image: Option<String>,
    folders: BTreeSet<String>,
    editable: String = String::new(),
    release: Vec<String> = Vec::new(),
}

// --- [ENVIRONMENTS]

struct Environment<'files> {
    project: Project<'files>,
    manifest: Manifest,
    with_dev: bool,
}

impl<'files> Environment<'files> {
    fn read(project: Project<'files>) -> Result<(Self, Packages), EcosystemError> {
        let (project, reader) = project.locked(&LOCKFILES)?;
        let manifest = table(&join(&project.path, MANIFEST), project.files)?;
        let with_dev = project.purpose != Purpose::Release || project.application.command.is_some();
        let environment = Self { project, manifest, with_dev };
        let packages = reader(&environment)?;
        Ok((environment, packages))
    }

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
            let (read, others): (Vec<_>, Vec<_>) = inside.partition(|(_, file)| patterns.is_match(file) || rust::LANGUAGE.role(file).is_some());
            let modules = others.into_iter().filter(|(_, file)| file.extension() == Some(OsStr::new("py"))).map(|(_, file)| {
                let module = file.iter().take(1 + usize::from(file.starts_with("src"))).collect::<PathBuf>().with_extension("");
                join(folder, &module.join("__init__.py").display().to_string())
            });
            Ok((read.into_iter().map(|(path, _)| path.clone()).collect::<Vec<_>>(), modules.collect::<Vec<_>>()))
        });
        let (build_files, modules): (Vec<_>, Vec<_>) = read.collect::<Result<Vec<_>, EcosystemError>>()?.into_iter().unzip();
        let stated = application.inputs.iter().filter(|_| application.command.is_none()).flatten().map(|path| join_within("", path));
        let paths = iter::once(self.project.lockfile.to_owned()).chain(build_files.into_iter().flatten()).map(Ok).chain(stated).collect::<Result<BTreeSet<_>, _>>()?;
        let texts = modules.into_iter().flatten().filter(|module| !paths.contains(module)).map(|module| (module, Vec::new())).collect();
        Ok(Inputs { paths, texts, .. })
    }

    fn places(&self, paths: impl Iterator<Item: AsRef<Path>>) -> Result<BTreeSet<String>, EcosystemError> { paths.map(|path| join_within(&self.project.root, path)).collect() }

    fn installed(&self, (python, install): (Option<&str>, &str), linked: BTreeSet<String>, is_package: bool, lock: Option<(String, Vec<u8>)>) -> Result<Packages, EcosystemError> {
        let Project { root, path, .. } = &self.project;
        let is_pinned = self.project.above(path, &VERSIONS).next().is_some();
        let python = python.filter(|_| !is_pinned).map(shlex::try_quote).transpose()?.map_or_default(|range| format!(" --python {range}"));
        let folders = linked.into_iter().chain(is_package.then(|| path.clone())).collect::<BTreeSet<_>>();
        let sources = self.project.sources(&iter::once(root).chain(&folders).cloned().collect(), [])?;
        let third_party = format!("uv venv --project {}{python} /venv && {install}", self.project.quoted()?);
        Ok(Packages { third_party, sources: Inputs { texts: lock.into_iter().collect(), ..sources }, in_image: Some(in_repository("")), folders, .. })
    }

    fn edited_lock(&self, list: &str, edit: impl Fn(Table) -> Option<Table>) -> Result<Vec<u8>, EcosystemError> {
        let Project { lockfile, files, .. } = &self.project;
        let lock = table::<Table>(lockfile, files)?;
        let packages = lock.get(list).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_table).cloned();
        let packages = Value::Array(packages.filter_map(edit).map(Value::Table).collect());
        let text = toml::to_string(&lock.into_iter().chain([(list.to_owned(), packages)]).collect::<Table>());
        text.map(String::into_bytes).map_err(EcosystemError::malformed(*lockfile))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOCKFILES]

fn uv(environment: &Environment<'_>) -> Result<Packages, EcosystemError> {
    let Environment { project, with_dev, .. } = environment;
    let Project { application, root, path, files, lockfile, .. } = project;
    let UvLock { package: packages } = table(lockfile, files)?;
    let place = |package: &Package| join_within(root, package.source.as_ref()?.folder()?).ok();
    let app = packages.iter().position(|package| place(package).as_ref() == Some(path)).ok_or_else(|| project.unlisted())?;
    let required_by = |&index: &usize| {
        let requirements = packages.get(index).into_iter().flat_map(|package| package.requirements(*with_dev));
        requirements.flat_map(|requirement| packages.iter().positions(|package| requirement.selects(package))).collect::<Vec<_>>()
    };
    let used = closure([app], required_by, Vec::clone);
    let used = |named: fn(&Source) -> Option<&String>| environment.places(used.keys().filter_map(|&index| named(packages.get(index)?.source.as_ref()?)));
    let (folders, members) = (used(Source::installed)?, packages.iter().filter_map(place).collect::<BTreeSet<_>>());
    let sources = used(Source::folder)?.into_iter().chain(project.above(root, &[MANIFEST]).map(str::to_owned)).collect();

    let member = project.quoted()?;
    let sync = format!("uv sync --project {member}");
    let export = format!("uv export -q --project {member} --frozen --no-dev --no-hashes --no-editable --only-emit-local -o /tmp/local");
    Ok(Packages {
        inputs: environment.inputs(used(Source::archive)?.into_iter().chain([(*lockfile).to_owned()]), members.iter().filter_map(|member| without_scripts(join(member, MANIFEST), files)))?,
        third_party: format!("{sync} --frozen --no-install-local{}", if *with_dev { "" } else { " --no-dev" }),
        sources: project.sources(&sources, members.iter().map(String::as_str))?,
        in_image: (application.command.is_some() || !folders.contains(path)).then(|| in_repository(path)),
        folders,
        editable: format!("{sync} --locked --editable"),
        release: vec![format!("{sync} --locked --no-install-local --no-dev"), export, format!("uv pip install --no-deps {TO_LOCAL} -r /tmp/local")],
        ..
    })
}

fn poetry(environment: &Environment<'_>) -> Result<Packages, EcosystemError> {
    const SYNC: &str = "POETRY_CACHE_DIR=/root/.cache/uv/poetry poetry sync";
    let Environment { project: Project { files, lockfile, .. }, manifest, with_dev } = environment;
    let PoetryLock { package: packages } = table(lockfile, files)?;
    let local = |kind: &str| environment.places(packages.iter().map(|package| &package.source).filter(|source| source.r#type == kind).map(|source| &source.url));
    let editable = environment.edited_lock("package", |mut package| {
        let is_folder = package.get("source").and_then(|source| source.get("type")?.as_str()) == Some("directory");
        package.extend(is_folder.then(|| ("develop".to_owned(), Value::Boolean(true))));
        Some(package)
    })?;
    let install = format!("{SYNC} --no-root --no-directory{}", if *with_dev { "" } else { " --only main" });
    let is_package = manifest.tool.poetry.package_mode.unwrap_or(true);
    Ok(Packages {
        tool: Some("UV_PYTHON_INSTALL_DIR=/tools UV_TOOL_BIN_DIR=/usr/local/bin uv tool install poetry==2.5.4"),
        inputs: environment.inputs(local("file")?.into_iter().chain([(*lockfile).to_owned()]), [])?,
        editable: SYNC.to_owned(),
        release: vec![format!("{SYNC} --only main")],
        ..environment.installed((None, &install), local("directory")?, is_package, Some(((*lockfile).to_owned(), editable)))?
    })
}

fn pylock(environment: &Environment<'_>) -> Result<Packages, EcosystemError> {
    const THIRD_PARTY: &str = "pylock.third-party.toml";
    let Environment { project: Project { root, files, lockfile, .. }, with_dev, .. } = environment;
    let Pylock { packages, requires_python } = table(lockfile, files)?;
    let folders = packages.iter().filter_map(|package| package.directory.as_ref()).filter_map(|folder| Some(folder.path.as_ref()?.join(&folder.subdirectory)));
    let archives = packages.iter().flat_map(|package| iter::chain(&package.archive, &package.sdist).chain(&package.wheels)).filter_map(|file| file.path.as_ref());
    let third_party = environment.edited_lock("packages", |package| (!package.contains_key("directory")).then_some(package))?;
    let linked = environment.edited_lock("packages", |mut package| {
        package.get_mut("directory")?.as_table_mut()?.insert("editable".to_owned(), Value::Boolean(true));
        Some(package)
    })?;
    let inputs = environment.inputs(environment.places(archives)?, [(join(root, THIRD_PARTY), third_party)])?;
    pip(environment, (THIRD_PARTY, if *with_dev { "--group dev" } else { "" }), requires_python.as_deref(), inputs, Some((environment.places(folders)?, linked)))
}

fn requirements(environment: &Environment<'_>) -> Result<Packages, EcosystemError> {
    let Project { root, files, lockfile, .. } = &environment.project;
    let exists = |path: &String| files.contains_key(path) || files.range(join(path, "")..).next().is_some_and(|(file, _)| Path::new(file).starts_with(path));
    let references = |file: &String| {
        let paths = text(file, files).unwrap_or_default().lines().filter_map(reference);
        paths.filter_map(|path| [folder(file), root.as_str()].into_iter().filter_map(|base| join_within(base, path).ok()).find(exists)).collect::<Vec<_>>()
    };
    let inputs = environment.inputs(closure([(*lockfile).to_owned()], references, Vec::clone).into_keys(), [])?;
    pip(environment, (REQUIREMENTS, "--require-hashes"), None, inputs, None)
}

fn pip(environment: &Environment<'_>, (lock, options): (&str, &str), python: Option<&str>, inputs: Inputs, linked: Option<(BTreeSet<String>, Vec<u8>)>) -> Result<Packages, EcosystemError> {
    const LINKED: &str = "pylock.local.toml";
    let Environment { project, manifest, with_dev } = environment;
    let Project { application: Application { variables, .. }, path, root, files, .. } = project;
    let names_index = |file: &&str| {
        let options = text(file, files).unwrap_or_default().lines().filter_map(|line| line.split_once(['=', ':']));
        options.map(|(name, _)| name.trim().to_ascii_lowercase().replace('_', "-")).any(|name| matches!(name.as_str(), "extra-index-url" | "find-links" | "index-url" | "no-index"))
    };
    let settings = project.above(path, &["pip.conf"]).filter(names_index).map(str::to_owned);
    let variables = variables.keys().map(ToString::to_string).filter(|name| name.starts_with("PIP_"));
    settings.chain(variables).next().map_or(Ok(()), |setting| Err(EcosystemError::PipSetting { setting }))?;

    let (linked, text) = linked.unzip();
    let place = in_repository(path);
    let own = manifest.build_system.is_some().then(|| shlex::try_quote(&place)).transpose()?;
    let installs = |of_lock: &str, of_own: &str| {
        let linked = text.as_ref().map(|_| format!("uv pip install {of_lock} -r {LINKED}"));
        linked.into_iter().chain(own.as_ref().map(|folder| format!("uv pip install --no-deps {of_own} {folder}"))).collect::<Vec<_>>()
    };
    let editable = installs("--group dev", "--editable").join(" && ");
    let restored = with_dev.then(|| format!("uv pip sync --allow-empty-requirements {lock}"));
    let release = restored.into_iter().chain(installs(&format!("--no-editable {TO_LOCAL}"), TO_LOCAL)).collect();
    let install = format!("uv pip install {options} -r {lock}");
    let (is_package, text) = (own.is_some(), text.map(|text| (join(root, LINKED), text)));
    Ok(Packages { inputs, editable, release, ..environment.installed((python, &install), linked.unwrap_or_default(), is_package, text)? })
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
    let environment = is_runnable.then(|| Project::new(&application, Purpose::Release, files).and_then(Environment::read)).transpose()?;
    let Some((_, Packages { folders, in_image, .. })) = environment else { return Ok(None) };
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
    let (environment, Packages { tool, inputs, third_party, sources, in_image, folders, editable, release }) = Environment::read(project)?;
    let Environment { project, with_dev, .. } = &environment;
    let toolchain = Toolchain::new(project, project.images(|| Ok([&IMAGES.uv, &IMAGES.debian]))?, None, &["/root/.cache/uv"])?;
    let programs = Instruction::search_path("/venv/bin");
    let third_party = format!("{third_party} && {}", compiled(if *with_dev { "checked" } else { "unchecked" }, "/python /venv"));
    let installation = if *with_dev && !folders.is_empty() { Step { inputs: environment.installation(&folders)?, instructions: toolchain.build(&shell(&editable)) } } else { Step { .. } };
    let compiled = compiled("unchecked", &shlex::try_join(iter::once("/local").chain(in_image.as_deref()))?);
    let packaging = iter::once("mkdir /local".to_owned()).chain(release).chain([compiled]).join(" && ");
    let copies = [("/python", "/python"), ("/venv", "/venv"), ("/local", "/venv")].into_iter().chain(in_image.as_deref().map(|folder| (folder, folder)));
    let files = copies.map(|(folder, place)| from_build(folder, place)).collect();
    Ok(Recipe {
        setup: iter::once(Instruction::environment(ENVIRONMENT)).chain(tool.map(|line| toolchain.run(line))).chain([programs.clone()]).collect(),
        dependencies: Step { inputs, instructions: vec![toolchain.run(&third_party)] },
        installation,
        build: Step { inputs: sources, instructions: project.command().map_or_default(|command| toolchain.build(&command)) },
        packaging: toolchain.build(&shell(&packaging)),
        toolchain,
        environment: iter::once(programs).chain(project.authorities("/etc/ssl/cert.pem")).collect(),
        files: (project.purpose == Purpose::Release).then_some(files),
        ..
    })
}

fn compiled(hashes: &str, folders: &str) -> String { format!("{{ python -I -m compileall -qqfj0 --invalidation-mode {hashes}-hash {folders} || :; }}") }

// --- [CONTENTS]

fn reference(line: &str) -> Option<&str> {
    let mut words = line.split([' ', '\t', '=']).filter(|word| !word.is_empty());
    match words.next()? {
        "-c" | "--constraint" | "-f" | "--find-links" | "-r" | "--requirement" => words.next(),
        word => word.contains(['.', '/']).then_some(word),
    }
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
