use std::env;
use std::fs::Metadata;
use std::path::{Path, PathBuf};

use heck::ToSnakeCase;
use tokio::process::Command;
use zirbana_filesystem::existing;

use super::{Installer, Runtime};
use crate::DeploymentError;
use crate::definition::starter::{Parts, Starter, Syntax};
use crate::host::Host;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RUNTIME: Runtime = Runtime { file: "backend.py", program: "python3", sdk_variable: "PYTHONPATH", evaluator, starter, installer, install_locks, .. };

// --- [OPERATIONS] ----------------------------------------------------------------------

fn evaluator(output: &Path) -> Command {
    let mut python = Command::new(RUNTIME.program);
    python.env_remove("PYTHONSAFEPATH").env_remove("PYTHONINSPECT").args(["-m", "zirbana.evaluation"]).arg(output).arg(RUNTIME.file);
    python
}

fn starter(starter: &Starter, _: &Path) -> String {
    let syntax = Syntax { name: str::to_snake_case, options: ("", "=", ""), web: ("{\"web\": {", "}}"), field: ("\"", "\": "), .. };
    let Parts { imports, server, backend, declared } = syntax.parts(starter);
    let server = server.map_or_default(|server| format!("server = {server}\n\n"));
    format!("from zirbana import {imports}\n\n{server}project = backend(\n    {backend},\n{declared})\n")
}

fn installer(project: &Path) -> Result<Option<Installer>, DeploymentError> {
    let lockfile = existing(fs_err::metadata(project.join("uv.lock")))?.filter(Metadata::is_file);
    Ok(lockfile.map(|_| {
        let mut command = Command::new("uv");
        command.env_remove("UV_PROJECT_ENVIRONMENT").args(["sync", "--locked"]);
        Installer { command, programs: Some(project.join(".venv/bin")) }
    }))
}

fn install_locks(host: &Host) -> Vec<PathBuf> {
    let mut programs = env::split_paths(&host.path).map(|folder| host.root.join(folder).join(RUNTIME.program));
    let is_file = |path: &Path| fs_err::metadata(path).is_ok_and(|found| found.is_file());
    let interpreter = programs.find(|program| is_file(program));
    let environment = interpreter.as_deref().and_then(|program| program.ancestors().nth(2)).filter(|environment| is_file(&environment.join("pyvenv.cfg")));
    environment.map(|environment| environment.join(".lock")).into_iter().collect()
}
