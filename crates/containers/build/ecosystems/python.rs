use core::iter;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;

use itertools::Itertools;
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::definition::{Steps, copy, packaged};
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, in_repository, join, join_within, reachable_from};

// --- [TYPES] ---------------------------------------------------------------------------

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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_input(path: &Path) -> bool { matches!(path.file_name().and_then(OsStr::to_str), Some("pyproject.toml" | "uv.lock" | ".python-version" | ".python-versions" | "uv.toml")) }

pub(super) fn read(application: &Application, project: &Path, held: &BTreeMap<String, Vec<u8>>) -> Result<BuildInputs, EcosystemError> {
    let (workspace, lock) = Workspace::locked(project, &[("uv.lock", ())], held)?;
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
        Source::Path(_) => Some(at.clone()),
        Source::Editable(_) | Source::Virtual(_) | Source::Remote(_) => Some(join(at, "pyproject.toml")).filter(|path| held.contains_key(path)),
    });
    Ok(BuildInputs {
        root: root.clone(),
        files: held.keys().filter(|path| is_input(Path::new(path)) && Path::new(path).parent() == Some(Path::new(root))).cloned().collect(),
        manifests: manifests.collect(),
        sources: local.iter().filter(|(_, package)| linked.contains(package.name.as_str())).map(|(at, _)| at.clone()).collect(),
        images: application.images(|| Ok([&IMAGES.uv, &IMAGES.debian]))?,
        steps: steps(application, &workspace, matches!(app.source, Source::Virtual(_)))?,
        ..
    })
}

fn steps(application: &Application, workspace: &Workspace<'_>, unpackaged: bool) -> Result<Steps, EcosystemError> {
    let (project, output, path) = (workspace.quoted()?, in_repository(&workspace.folder), "ENV PATH=/venv/bin:$PATH");
    let compiled = |folder: &str| format!(" && {{ python -I -m compileall -qfj0 --invalidation-mode unchecked-hash {folder} || :; }}");
    let (compiling, copied) = if unpackaged { (compiled(&project), Some(packaged(&output))) } else { (String::new(), None) };
    let sync = format!(
        "UV_COMPILE_BYTECODE=0 uv sync --project {project} --locked --no-install-local --no-dev \
         && uv export -q --project {project} --frozen --no-dev --no-hashes --no-editable --only-emit-local -o /tmp/local \
         && mkdir /local && uv pip install --python /venv --no-deps --prefix /local -r /tmp/local{compiling}"
    );
    let (groups, build, package) = match application.custom() {
        Some(build) => ("", build, Some(sync)),
        None => (" --no-dev", sync, None),
    };
    let installed = [("/python", "/python"), ("/venv", "/venv"), ("/local", "/venv")].map(|(from, to)| copy("build", from, to));
    Ok(Steps {
        prelude: Some(format!(
            "{path} PYC_INVALIDATION_MODE=UNCHECKED_HASH UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_NO_INSTALLER_METADATA=1 UV_PROJECT_ENVIRONMENT=/venv \
             UV_PYTHON_CACHE_DIR=/root/.cache/uv/python UV_PYTHON_INSTALL_DIR=/python UV_PYTHON_PREFERENCE=only-managed"
        )),
        install: Some(format!("uv sync --project {project} --frozen --no-install-local{groups}{}", compiled("/python"))),
        stores: &["/root/.cache/uv"],
        build,
        package,
        output,
        runtime: installed.into_iter().chain([path.to_owned()]).chain(copied).chain(application.trusted("/etc/ssl/cert.pem")).join("\n"),
        ..
    })
}
