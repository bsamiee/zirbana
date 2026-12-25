use std::collections::BTreeMap;

use serde::Deserialize;

use crate::definition::{Steps, copy, escaped};
use crate::ecosystems::node::Project;
use crate::ecosystems::{Application, BuildInputs, Ecosystem, EcosystemError, Workspace, in_repository, join};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LOCK: &str = "pnpm-lock.yaml";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default)]
struct Lock {
    #[serde(alias = "importers")]
    projects: BTreeMap<String, Importer>,
    overrides: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Importer {
    package_manager_dependencies: BTreeMap<String, Installed>,
}

#[derive(Deserialize)]
struct Installed {
    version: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(application: &Application, workspace: &Workspace<'_>, lockfile: &str, locked: &[u8]) -> Result<BuildInputs, EcosystemError> {
    let mut documents = serde_saphyr::from_slice_multiple_with_options::<Lock>(locked, serde_saphyr::options! { budget: None }).map_err(EcosystemError::malformed(lockfile))?;
    let Lock { projects, overrides } = documents.pop().ok_or_else(|| workspace.unlisted())?;
    let mut project = Project::new(application, workspace, projects.keys())?;
    project.members.entry(workspace.root.clone()).or_default().overrides.extend(overrides);
    let recorded = documents.first().and_then(|first| Some(first.projects.get(".")?.package_manager_dependencies.get("pnpm")?.version.as_str()));
    let release = project.release("pnpm", recorded)?;
    let member = format!("./{}", workspace.member);
    let closure = shlex::try_quote(&format!("{{{member}}}..."))?.into_owned();
    let is_root_installed = workspace.member.is_empty() || matches!(application.ecosystem, Ecosystem::Node { include_workspace_root: true, .. });
    let root = is_root_installed.then_some("--filter '{.}' ");
    let selected = format!("{}--filter {closure}", root.unwrap_or_default());
    let trusted = escaped(&join(&in_repository(&workspace.root), ".npmrc"));
    let (package, packaged) = if workspace.member.is_empty() {
        ("pnpm prune --prod --ignore-scripts --config.confirm-modules-purge=false".to_owned(), in_repository(&workspace.root))
    } else {
        let deploy = "--prod --config.deploy-all-files=true --config.inject-workspace-packages=true deploy /out --prefer-offline";
        (format!("pnpm --filter {} {deploy}", shlex::try_quote(&member)?), "/out".to_owned())
    };
    let steps = Steps {
        lockfile_only: true,
        prelude: Some(format!("{}\nENV PNPM_CONFIG_VIRTUAL_STORE_TYPE=project PNPM_CONFIG_NPMRC_AUTH_FILE={trusted}", project.installed("pnpm", &release))),
        install: root.map(|_| format!("pnpm fetch {selected}")),
        prepare: Some(format!("pnpm install {selected} --prefer-offline --frozen-lockfile")),
        stores: &["/root/.local/share/pnpm/store"],
        build: application.custom().unwrap_or_else(|| format!("pnpm --filter {closure} run --if-present build")),
        package: Some(package),
        output: in_repository(&workspace.folder),
        runtime: project.placed(&copy("build", &packaged, ".")),
        ..
    };
    project.inputs(Some(release), steps)
}
