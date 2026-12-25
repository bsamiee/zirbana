use std::collections::BTreeMap;
use std::path::Path;

use itertools::Itertools;
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::definition::Steps;
use crate::ecosystems::node::{Project, WITHOUT_SCRIPTS};
use crate::ecosystems::{Application, BuildInputs, EcosystemError, Workspace, decode, in_repository};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LOCK: &str = "package-lock.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Lock {
    packages: BTreeMap<String, IgnoredAny>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(application: &Application, workspace: &Workspace<'_>, lockfile: &str, locked: &[u8]) -> Result<BuildInputs, EcosystemError> {
    let Lock { packages } = decode(lockfile, locked)?;
    let project = Project::new(application, workspace, packages.keys().filter(|at| !Path::new(at).iter().any(|folder| folder == "node_modules")))?;
    let release = project.release("npm", None).ok();
    let member = if workspace.member.is_empty() { String::new() } else { format!(" --workspace {}", workspace.quoted()?) };
    let selected = format!("--no-audit --no-fund --include-workspace-root{member}");
    let build = project.dependencies_first()?.into_iter().map(|folder| format!("npm --prefix {folder} run --if-present build")).join(" && ");
    let steps = Steps {
        prelude: release.as_ref().map(|release| project.installed("npm", release)),
        install: Some(format!("{WITHOUT_SCRIPTS} && npm ci {selected}")),
        prepare: Some(format!("npm install {selected}")),
        stores: &["/root/.npm"],
        build: application.custom().or(Some(build)),
        package: Some(format!("mkdir -p node_modules && npm prune --omit=dev --ignore-scripts {selected}")),
        output: in_repository(&workspace.folder),
        runtime: project.in_place()?,
        ..
    };
    project.inputs(release, steps)
}
