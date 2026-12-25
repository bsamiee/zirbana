use core::iter;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::definition::{Steps, copy, packaged};
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, in_repository, join, join_within, reachable_from};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "pyproject.toml";
pub(super) const LOCK: &str = "uv.lock";
const FILES: [&str; 5] = [MANIFEST, LOCK, ".python-version", ".python-versions", "uv.toml"];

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
    Editable(PathBuf),
    Virtual(PathBuf),
    #[serde(alias = "registry")]
    Path(PathBuf),
    #[serde(untagged)]
    Remote(IgnoredAny),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_input(path: &Path) -> bool { path.file_name().and_then(OsStr::to_str).is_some_and(|name| FILES.contains(&name)) }

pub(super) fn read(application: &Application, workspace: &Workspace<'_>) -> Result<BuildInputs, EcosystemError> {
    let images = application.images(|| Ok([&IMAGES.uv, &IMAGES.debian]))?;
    let Workspace { root, folder, held, .. } = workspace;
    let (_, lock) = workspace.lock(&[LOCK])?;
    let Lock { package: packages } = toml::from_slice(lock).map_err(EcosystemError::malformed(join(root, LOCK)))?;
    let located = packages.iter().filter_map(|package| match &package.source {
        Source::Editable(at) | Source::Virtual(at) => Some((package, at, at.join(MANIFEST))),
        Source::Path(at) if at.to_str().is_some_and(|text| !text.contains("://")) => Some((package, at, at.clone())),
        Source::Path(_) | Source::Remote(_) => None,
    });
    let local = located.map(|(package, at, manifest)| Ok((package, join_within(root, at)?, join_within(root, manifest)?))).collect::<Result<Vec<_>, EcosystemError>>()?;
    let (app, ..) = local.iter().find(|(_, at, _)| at == folder).ok_or_else(|| workspace.unlisted())?;
    let linked = reachable_from([app.name.as_str()], |&name| {
        let tables = packages.iter().filter(|package| package.name == name).flat_map(|package| {
            let groups = package.dev_dependencies.iter().filter(|(group, _)| *group != "dev").map(|(_, table)| table);
            iter::once(&package.dependencies).chain(package.optional_dependencies.values()).chain(groups)
        });
        Ok::<_, EcosystemError>(tables.flatten().map(|dependency| dependency.name.as_str()).collect())
    })?;
    let sources = local.iter().filter(|(package, ..)| linked.contains(package.name.as_str())).map(|(_, at, _)| at.clone()).collect();
    let steps = steps(application, workspace, matches!(app.source, Source::Virtual(_)))?;
    let manifests = local.into_iter().map(|(.., manifest)| manifest).filter(|path| held.contains_key(path) || !path.ends_with(MANIFEST)).collect();
    Ok(BuildInputs { root: root.clone(), files: workspace.present(&FILES), manifests, sources, images, steps, .. })
}

fn steps(application: &Application, workspace: &Workspace<'_>, unpackaged: bool) -> Result<Steps, EcosystemError> {
    const PYTHON: &str = "/python";
    const VENV: &str = "/venv";
    const STORE: &str = "/root/.cache/uv";
    let (project, output) = (workspace.quoted()?, in_repository(&workspace.folder));
    let path = format!("ENV PATH={VENV}/bin:$PATH");
    let compiled = |folder: &str| format!(" && {{ python -I -m compileall -qfj0 --invalidation-mode unchecked-hash {folder} || :; }}");
    let (compiling, copied) = if unpackaged { (compiled(&project), Some(packaged(&output))) } else { (String::new(), None) };
    let sync = format!(
        "UV_COMPILE_BYTECODE=0 uv sync --project {project} --locked --no-install-local --no-dev \
         && uv export -q --project {project} --frozen --no-dev --no-hashes --no-editable --only-emit-local -o /tmp/local \
         && mkdir /local && uv pip install --python {VENV} --no-deps --prefix /local -r /tmp/local{compiling}"
    );
    let (groups, build, package) = match application.custom() {
        Some(build) => ("", build, Some(sync)),
        None => (" --no-dev", sync, None),
    };
    Ok(Steps {
        prelude: Some(format!(
            "{path} PYC_INVALIDATION_MODE=UNCHECKED_HASH UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_NO_INSTALLER_METADATA=1 UV_PROJECT_ENVIRONMENT={VENV} \
             UV_PYTHON_CACHE_DIR={STORE}/python UV_PYTHON_INSTALL_DIR={PYTHON} UV_PYTHON_PREFERENCE=only-managed"
        )),
        install: Some(format!("uv sync --project {project} --frozen --no-install-local{groups}{}", compiled(PYTHON))),
        stores: &[STORE],
        build,
        package,
        output,
        runtime: [copy("build", PYTHON, PYTHON), copy("build", VENV, VENV), copy("build", "/local", VENV), path].into_iter().chain(copied).chain(application.trusted("/etc/ssl/cert.pem")).join("\n"),
        ..
    })
}
