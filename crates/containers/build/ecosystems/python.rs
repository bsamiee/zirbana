use core::iter;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    path::Path,
};

use itertools::Itertools;
use serde::{Deserialize, de::IgnoredAny};

use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Marker, REPOSITORY, Workspace, in_repository, join, join_within, reachable_from, text};
use crate::image::dockerfile::{Steps, copy, escaped, packaged};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const MANIFEST: &str = "pyproject.toml";
pub(super) const LOCKFILES: [(&str, Lockfile); 4] = [("uv.lock", Lockfile::Uv), ("poetry.lock", Lockfile::Poetry), ("pylock.toml", Lockfile::Pip), ("requirements.txt", Lockfile::Requirements)];
const ENVIRONMENT: &str = "ENV PATH=/venv/bin:$PATH PYC_INVALIDATION_MODE=UNCHECKED_HASH UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_NO_INSTALLER_METADATA=1 \
    UV_PROJECT_ENVIRONMENT=/venv UV_PYTHON_CACHE_DIR=/root/.cache/uv/python UV_PYTHON_INSTALL_DIR=/python UV_PYTHON_PREFERENCE=only-managed";
const COPIED_RUNTIME: [(&str, &str); 2] = [("/python", "/python"), ("/venv", "/venv")];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) enum Lockfile {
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
}

#[derive(Deserialize)]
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

#[derive(Default, Deserialize)]
struct Distributions {
    #[serde(default, alias = "package")]
    packages: Vec<Distribution>,
    #[serde(rename = "requires-python")]
    requires_python: Option<String>,
}

#[derive(Deserialize)]
struct Distribution {
    source: Option<Location>,
    directory: Option<Location>,
    archive: Option<Location>,
    sdist: Option<Location>,
    #[serde(default)]
    wheels: Vec<Location>,
}

#[derive(Deserialize)]
struct Location {
    path: Option<String>,
    r#type: Option<String>,
    url: Option<String>,
}

impl Distribution {
    fn local_paths(self) -> impl Iterator<Item = String> {
        let poetry = self.source.filter(|source| matches!(source.r#type.as_deref(), Some("directory" | "file"))).and_then(|source| source.url);
        let pip = [self.directory, self.archive, self.sdist].into_iter().flatten().chain(self.wheels).filter_map(|file| file.path);
        poetry.into_iter().chain(pip)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_input(path: &Path) -> bool {
    path.file_name().and_then(OsStr::to_str).is_some_and(|name| {
        matches!(name, MANIFEST | ".python-version" | ".python-versions" | "uv.toml" | "poetry.toml" | "pip.conf" | "setup.py" | "setup.cfg") || LOCKFILES.iter().any(|(lockfile, _)| *lockfile == name)
    })
}

pub(super) fn manifest(path: &str, bytes: Option<&[u8]>) -> Result<toml::Table, EcosystemError> {
    let input = str::from_utf8(text(bytes.unwrap_or_default())).map_err(EcosystemError::malformed(path))?;
    toml::from_str(input).map_err(EcosystemError::malformed(path))
}

pub(super) fn lock<'held>(project: &Path, held: &'held BTreeMap<String, Vec<u8>>) -> Result<(Workspace<'held>, Marker<'held, Lockfile>), EcosystemError> {
    let (workspace, lock) = Workspace::with_fallback(project, &LOCKFILES[..3], Some(LOCKFILES[3]), held)?;
    let lock = lock.ok_or_else(|| EcosystemError::Unlocked { folder: workspace.folder.clone().into(), lockfiles: LOCKFILES.iter().map(|&(name, _)| name).collect() })?;
    Ok((workspace, lock))
}

pub(super) fn read(application: &Application, project: &Path, held: &BTreeMap<String, Vec<u8>>) -> Result<BuildInputs, EcosystemError> {
    let (workspace, lock) = lock(project, held)?;
    let pyproject = join(&workspace.folder, MANIFEST);
    let metadata = manifest(&pyproject, held.get(&pyproject).map(Vec::as_slice))?;
    let (tool, distributions, install) = match lock.tool {
        Lockfile::Uv => return uv(application, &workspace, &lock, metadata),
        Lockfile::Poetry => ("poetry==2.5.3", lock.read(toml::from_str)?, "/tools/bin/poetry sync --only main".to_owned()),
        Lockfile::Pip | Lockfile::Requirements => {
            let packaged = metadata.contains_key("build-system");
            let pip = "/tools/bin/pip --python /venv install";
            let (options, distributions) = if matches!(lock.tool, Lockfile::Pip) { ("--no-deps", lock.read(toml::from_str)?) } else { ("--require-hashes", Distributions::default()) };
            let dependencies = format!("{pip} {options} -r {}", shlex::try_quote(&in_repository(lock.path))?);
            let local = packaged.then(|| shlex::try_quote(&in_repository(&workspace.folder)).map(|folder| format!("{pip} --no-deps {folder}"))).transpose()?;
            ("pip==26.3.1", distributions, iter::once(dependencies).chain(local).join(" && "))
        }
    };
    let Workspace { root, folder, .. } = &workspace;
    let pin = workspace.above(folder, &[".python-version", ".python-versions"]).next();
    let requires = metadata.get("project").and_then(|package| package.get("requires-python")).and_then(toml::Value::as_str);
    let python = distributions
        .requires_python
        .as_deref()
        .or(requires)
        .filter(|_| pin.is_none())
        .map(|range| shlex::try_quote(range).map(|quoted| format!(" --python {quoted}")))
        .transpose()?
        .unwrap_or_default();
    let setup = format!("uv venv --project {}{python} /venv && UV_PYTHON_INSTALL_DIR=/tools/python uv tool install --python 3.15 {tool} && {install}", workspace.quoted()?);
    let (prepare, build) = match application.custom() {
        Some(build) => (Some(setup), build),
        None => (None, setup),
    };
    let runtime = COPIED_RUNTIME.into_iter().chain([(REPOSITORY, REPOSITORY)]).map(|(from, to)| copy("build", from, to));
    let runtime = runtime.chain([format!("ENV PATH=/venv/bin:$PATH\nWORKDIR {}", escaped(&in_repository(folder)))]).chain(application.trusted("/etc/ssl/cert.pem")).join("\n");
    let linked = distributions.packages.into_iter().flat_map(Distribution::local_paths).map(|path| join_within(root, path));
    let pip = workspace.above(folder, &["pip.conf"]).next();
    let config = pip.map_or_default(|file| format!(" PIP_CONFIG_FILE={}", escaped(&in_repository(file))));
    let prelude = Some(format!("{ENVIRONMENT} VIRTUAL_ENV=/venv PIP_DISABLE_PIP_VERSION_CHECK=1 UV_TOOL_BIN_DIR=/tools/bin POETRY_INSTALLER_RE_RESOLVE=false{config}"));
    Ok(BuildInputs {
        root: root.clone(),
        files: pin.into_iter().chain(pip).chain(workspace.above(root, &["uv.toml"])).map(str::to_owned).collect(),
        manifests: BTreeSet::new(),
        sources: iter::once(Ok(root.clone())).chain(linked).collect::<Result<_, _>>()?,
        images: application.images(|| Ok([&IMAGES.uv, &IMAGES.debian]))?,
        steps: Steps { prelude, prepare, stores: &["/root/.cache/uv", "/root/.cache/pip", "/root/.cache/pypoetry"], build, runtime, .. },
        ..
    })
}

fn uv(application: &Application, workspace: &Workspace<'_>, lock: &Marker<'_, Lockfile>, metadata: toml::Table) -> Result<BuildInputs, EcosystemError> {
    let held = workspace.held;
    let root = &workspace.root;
    let Lock { package: packages } = lock.read(toml::from_str)?;
    let local = packages.iter().filter_map(|package| match &package.source {
        Source::Editable(at) | Source::Virtual(at) | Source::Path(at) if !at.contains("://") => Some(join_within(root, at).map(|at| (at, package))),
        Source::Editable(_) | Source::Virtual(_) | Source::Path(_) | Source::Remote(_) => None,
    });
    let local = local.collect::<Result<Vec<_>, _>>()?;
    let (_, app) = local.iter().find(|(at, _)| *at == workspace.folder).ok_or_else(|| workspace.unlisted())?;
    let linked = reachable_from([app.name.as_str()], |&name| {
        let tables = packages.iter().filter(|package| package.name == name).flat_map(|package| {
            let groups = package.dev_dependencies.iter().filter(|(group, _)| *group != "dev").map(|(_, table)| table);
            iter::once(&package.dependencies).chain(package.optional_dependencies.values()).chain(groups)
        });
        Ok::<_, EcosystemError>(tables.flatten().map(|dependency| dependency.name.as_str()).collect())
    })?;
    let manifests = local.iter().filter_map(|(at, package)| match package.source {
        Source::Path(_) => linked.contains(package.name.as_str()).then(|| at.clone()),
        Source::Editable(_) | Source::Virtual(_) | Source::Remote(_) => Some(join(at, MANIFEST)).filter(|path| held.contains_key(path)),
    });
    let file = join(root, "uv.toml");
    let settings = match held.get(&file) {
        Some(config) => manifest(&file, Some(config))?,
        None => {
            let project = join(root, MANIFEST);
            let config = if workspace.member.is_empty() { metadata } else { manifest(&project, held.get(&project).map(Vec::as_slice))? };
            config.get("tool").and_then(|tool| tool.get("uv")).and_then(toml::Value::as_table).cloned().unwrap_or_default()
        }
    };
    let wheels =
        settings.get("find-links").and_then(toml::Value::as_array).into_iter().flatten().filter_map(toml::Value::as_str).filter(|url| !url.contains("://")).map(|folder| join_within(root, folder));
    Ok(BuildInputs {
        root: root.clone(),
        files: held.keys().filter(|path| is_input(Path::new(path)) && Path::new(path).parent() == Some(Path::new(root))).cloned().collect(),
        manifests: manifests.map(Ok).chain(wheels).collect::<Result<_, _>>()?,
        sources: local.iter().filter(|(_, package)| linked.contains(package.name.as_str())).map(|(at, _)| at.clone()).collect(),
        images: application.images(|| Ok([&IMAGES.uv, &IMAGES.debian]))?,
        steps: steps(application, workspace, matches!(app.source, Source::Virtual(_)))?,
        ..
    })
}

fn steps(application: &Application, workspace: &Workspace<'_>, unpackaged: bool) -> Result<Steps, EcosystemError> {
    let (project, path) = (workspace.quoted()?, "ENV PATH=/venv/bin:$PATH");
    let compiled = |folder: &str| format!(" && {{ python -I -m compileall -qfj0 --invalidation-mode unchecked-hash {folder} || :; }}");
    let (compiling, copied) = if unpackaged { (compiled(&project), Some(packaged(&in_repository(&workspace.folder)))) } else { (String::new(), None) };
    let sync = format!(
        "UV_COMPILE_BYTECODE=0 uv sync --project {project} --locked --no-install-local --no-dev \
         && uv export -q --project {project} --frozen --no-dev --no-hashes --no-editable --only-emit-local -o /tmp/local \
         && mkdir /local && uv pip install --python /venv --no-deps --prefix /local -r /tmp/local{compiling}"
    );
    let (groups, build, package) = match application.custom() {
        Some(build) => ("", build, Some(sync)),
        None => (" --no-dev", sync, None),
    };
    let installed = COPIED_RUNTIME.into_iter().chain([("/local", "/venv")]).map(|(from, to)| copy("build", from, to));
    Ok(Steps {
        prelude: Some(ENVIRONMENT.to_owned()),
        install: Some(format!("uv sync --project {project} --frozen --no-install-local{groups}{}", compiled("/python"))),
        stores: &["/root/.cache/uv"],
        build,
        package,
        runtime: installed.into_iter().chain([path.to_owned()]).chain(copied).chain(application.trusted("/etc/ssl/cert.pem")).join("\n"),
        ..
    })
}
