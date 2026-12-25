use std::collections::BTreeMap;

use itertools::Itertools;
use jsonc_parser::ParseOptions;
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::definition::{Steps, copy};
use crate::ecosystems::node::{Project, WITHOUT_SCRIPTS};
use crate::ecosystems::{Application, BuildInputs, EcosystemError, Workspace, in_repository};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LOCK: &str = "bun.lock";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Lock {
    workspaces: BTreeMap<String, IgnoredAny>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(application: &Application, workspace: &Workspace<'_>, lockfile: &str, locked: &[u8]) -> Result<BuildInputs, EcosystemError> {
    let text = str::from_utf8(locked).map_err(EcosystemError::malformed(lockfile))?;
    let Lock { workspaces } = jsonc_parser::parse_to_serde_value(text, &ParseOptions::default()).map_err(EcosystemError::malformed(lockfile))?;
    let project = Project::new(application, workspace, workspaces.keys())?;
    let release = project.release("bun", None)?;
    let program = "/usr/local/bin/bun";
    let folders = project.dependencies_first()?;
    let install = format!("bun install --frozen-lockfile --filter ./ --filter {}", folders.iter().join(" --filter "));
    let build = folders.iter().map(|folder| format!("bun --cwd={folder} run --if-present build")).join(" && ");
    let steps = Steps {
        prelude: Some(project.installed("bun", &release)),
        install: Some(format!("{WITHOUT_SCRIPTS} && {install}")),
        prepare: Some(install),
        stores: &["/root/.bun/install/cache"],
        build: application.custom().or(Some(build)),
        package: Some("mkdir -p node_modules && bun prune --production".to_owned()),
        output: in_repository(&workspace.folder),
        runtime: format!("{}\n{}", copy("build", program, program), project.in_place()?),
        ..
    };
    project.inputs(Some(release), steps)
}
