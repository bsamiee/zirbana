use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::Deserialize;

use crate::definition::{Steps, copy, packaged};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, decode, from_repository, in_repository, reachable_from};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "pyproject.toml";
pub(super) const LOCK: &str = "uv.lock";
const FILES: [&str; 5] = [MANIFEST, LOCK, ".python-version", ".python-versions", "uv.toml"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Metadata {
    members: Vec<Member>,
    resolution: BTreeMap<String, Node>,
}

#[derive(Deserialize)]
struct Member {
    path: PathBuf,
    id: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Node {
    source: Source,
    dependencies: Vec<Dependency>,
    dependency_groups: Vec<Group>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Source {
    #[serde(alias = "editable")]
    directory: Option<PathBuf>,
    r#virtual: Option<PathBuf>,
    path: Option<PathBuf>,
    registry: Registry,
}

impl Source {
    fn folder(&self) -> Option<&PathBuf> { self.directory.as_ref().or(self.r#virtual.as_ref()) }

    fn archives(&self) -> Option<&PathBuf> { self.path.as_ref().or(self.registry.path.as_ref()) }
}

#[derive(Default, Deserialize)]
struct Registry {
    path: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Dependency {
    id: String,
}

#[derive(Deserialize)]
struct Group {
    name: String,
    id: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_input(path: &Path) -> bool { path.file_name().and_then(OsStr::to_str).is_some_and(|name| FILES.contains(&name)) }

pub(super) async fn read<E: From<EcosystemError>>(application: &Application, workspace: &Workspace<'_>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E> {
    let images = application.images(|| Ok([&IMAGES.uv, &IMAGES.debian]))?;
    let Workspace { root, folder, held, .. } = workspace;
    workspace.lock(&[LOCK])?;
    let files = workspace.present(&FILES);
    let reads = |path: &Path| path.starts_with(root) && (path.ends_with(MANIFEST) || files.iter().any(|file| path == Path::new(file)));
    let printed = workspace.ask(run, &images.builder.reference, reads, "uv workspace metadata --frozen", []).await?;
    let Metadata { members, resolution } = decode("`uv workspace metadata`", &printed)?;
    let at = PathBuf::from(in_repository(folder));
    let (id, app) = members.iter().find(|member| member.path == at).and_then(|member| resolution.get_key_value(&member.id)).ok_or_else(|| workspace.unlisted())?;
    let groups = app.dependency_groups.iter().filter(|group| group.name != "dev").map(|group| &group.id);
    let linked = reachable_from(iter::once(id).chain(groups), |&package| {
        Ok::<_, EcosystemError>(resolution.get(package).map_or_default(|node| node.dependencies.iter().map(|dependency| &dependency.id).collect()))
    })?;
    let located = linked.into_iter().filter_map(|package| resolution.get(package)).filter_map(|node| node.source.folder().or(node.source.archives()));
    let sources = located.map(|path| from_repository(path)).collect::<Result<_, _>>()?;
    let locked = resolution.values().filter_map(|node| node.source.folder().map(|local| local.join(MANIFEST)).or_else(|| node.source.archives().cloned()));
    let locked = locked.map(|path| from_repository(&path)).collect::<Result<BTreeSet<_>, _>>()?;
    let manifests = locked.into_iter().filter(|path| !files.contains(path) && (held.contains_key(path) || !Path::new(path).ends_with(MANIFEST))).collect();
    let installed = app.source.r#virtual.is_none();
    Ok(BuildInputs { root: root.clone(), files, manifests, sources, installed, images, steps: steps(application, workspace, installed)?, .. })
}

fn steps(application: &Application, workspace: &Workspace<'_>, installed: bool) -> Result<Steps, EcosystemError> {
    const PYTHON: &str = "/python";
    const VENV: &str = "/venv";
    const STORE: &str = "/root/.cache/uv";
    let (project, output) = (workspace.quoted()?, in_repository(&workspace.folder));
    let path = format!("ENV PATH={VENV}/bin:$PATH");
    let environment = format!(
        "ENV PYC_INVALIDATION_MODE=UNCHECKED_HASH UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_NO_INSTALLER_METADATA=1 UV_PROJECT_ENVIRONMENT={VENV} UV_PYTHON_CACHE_DIR={STORE}/python \
         UV_PYTHON_INSTALL_DIR={PYTHON} UV_PYTHON_PREFERENCE=only-managed"
    );
    let compiled = if installed { String::new() } else { format!(" && {{ python -I -m compileall -qq --invalidation-mode unchecked-hash {project} || :; }}") };
    let sync = format!("uv sync --project {project} --locked --no-editable --no-dev{compiled}");
    let (groups, build, package) = match application.custom() {
        Some(build) => ("", build, Some(sync)),
        None => (" --no-dev", sync, None),
    };
    let runtime = [copy("build", PYTHON, PYTHON), copy("build", VENV, VENV), path.clone()].into_iter().chain((!installed).then(|| packaged(&output))).join("\n");
    Ok(Steps {
        prelude: Some(format!("{environment}\n{path}")),
        install: Some(format!("uv sync --project {project} --frozen --no-install-local{groups} && uv python install --no-bin $(cd {PYTHON} && echo *.*.*)")),
        stores: &[STORE],
        build,
        package,
        output,
        runtime,
        ..
    })
}
