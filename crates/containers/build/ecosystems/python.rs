use std::collections::BTreeSet;
use std::path::Path;

use gix::bstr::ByteSlice;
use itertools::Itertools;
use serde::Deserialize;

use crate::definition::{Steps, copy, packaged};
use crate::ecosystems::evaluation::Evaluation;
use crate::ecosystems::{Application, BuildInputs, EcosystemError, IMAGES, Workspace, from_repository, in_repository, join, join_within};

// --- [VALUES] --------------------------------------------------------------------------

const MANIFEST: &str = "pyproject.toml";
pub(super) const LOCK: &str = "uv.lock";
const VERSIONS: [&str; 2] = [".python-version", ".python-versions"];
pub(super) const FILES: [&str; 5] = [MANIFEST, LOCK, VERSIONS[0], VERSIONS[1], "uv.toml"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Pyproject {
    project: Project,
}

#[derive(Deserialize)]
struct Project {
    name: String,
}

#[derive(Deserialize)]
struct Pylock {
    #[serde(default)]
    packages: Vec<Locked>,
}

#[derive(Deserialize)]
struct Locked {
    directory: Option<Located>,
    archive: Option<Located>,
    sdist: Option<Located>,
    #[serde(default)]
    wheels: Vec<Located>,
}

#[derive(Deserialize)]
struct Located {
    path: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read<E: From<EcosystemError>>(application: &Application, workspace: &Workspace<'_>, run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>) -> Result<BuildInputs, E> {
    const SCRIPT: &str = r#"uv workspace list --paths > "$tmp/members"
cat "$tmp/members"
if grep -Fxq -- "$1" "$tmp/members"; then
    uv export --package "$2" --frozen --no-dev --no-hashes --only-emit-local --format pylock.toml > "$tmp/pylock.toml"
    printf '\0'
    cat "$tmp/pylock.toml"
fi"#;
    let images = application.images(|| Ok([IMAGES.uv, IMAGES.debian]))?;
    let Workspace { root, folder, held, .. } = workspace;
    let manifest = join(folder, MANIFEST);
    let stated = held.get(&manifest).ok_or_else(|| workspace.unlisted())?;
    let Pyproject { project: Project { name } } = toml::from_slice(stated).map_err(EcosystemError::malformed(manifest))?;
    let version =
        Path::new(folder).ancestors().take_while(|above| above.starts_with(root)).flat_map(|above| VERSIONS.map(|file| above.join(file).display().to_string())).find(|path| held.contains_key(path));
    let files = workspace.present(&FILES).into_iter().chain(version).collect::<BTreeSet<_>>();
    let read =
        held.iter().filter(|(path, _)| Path::new(path).starts_with(root) && (files.contains(*path) || Path::new(path).ends_with(MANIFEST))).map(|(path, bytes)| (path.as_str(), bytes.as_slice()));
    let printed = run(Evaluation::script(&images.builder, read, in_repository(root), SCRIPT, [in_repository(folder), name.clone()])).await?;
    let (listed, exported) = printed.split_once_str("\0").map_or((printed.as_slice(), None), |(listed, exported)| (listed, Some(exported)));
    let members = str::from_utf8(listed).map_err(EcosystemError::malformed("`uv workspace list`"))?.lines().map(|line| from_repository(Path::new(line))).collect::<Result<BTreeSet<_>, _>>()?;
    let exported = exported.filter(|_| members.contains(folder)).ok_or_else(|| workspace.unlisted())?;
    let Pylock { packages } = toml::from_slice(exported).map_err(EcosystemError::malformed(format!("`uv export --package {name}`")))?;
    let local = packages.into_iter().flat_map(|Locked { directory, archive, sdist, wheels }| [directory, archive, sdist].into_iter().flatten().chain(wheels));
    let mut sources = local.map(|Located { path }| join_within(root, &path)).collect::<Result<BTreeSet<_>, _>>()?;
    let installed = !sources.insert(folder.clone());
    let manifests = members.iter().filter(|member| *member != root).map(|member| join(member, MANIFEST)).collect();
    Ok(BuildInputs { root: root.clone(), files, manifests, sources, installed, images, steps: steps(application, workspace, installed)?, .. })
}

fn steps(application: &Application, workspace: &Workspace<'_>, installed: bool) -> Result<Steps, EcosystemError> {
    const PYTHON: &str = "/python";
    let (project, output) = (workspace.quoted()?, in_repository(&workspace.folder));
    let venv = format!("{}/.venv", in_repository(&workspace.root));
    let search = venv.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$");
    let runtime = [copy("build", PYTHON, PYTHON), copy("build", &venv, &venv), format!("ENV PATH=\"{search}/bin:$PATH\"")];
    let runtime = runtime.into_iter().chain((!installed).then(|| packaged(&output))).join("\n");
    Ok(Steps {
        prelude: Some(format!("ENV UV_COMPILE_BYTECODE=1 UV_LINK_MODE=copy UV_PYTHON_INSTALL_DIR={PYTHON} UV_PYTHON_PREFERENCE=only-managed")),
        install: Some(format!("uv sync --project {project} --frozen --no-install-local{}", if application.command.is_some() { "" } else { " --no-dev" })),
        stores: &["/root/.cache/uv"],
        build: application.custom(),
        package: Some(format!("uv sync --project {project} --locked --no-editable --no-dev")),
        output,
        runtime,
        ..
    })
}
