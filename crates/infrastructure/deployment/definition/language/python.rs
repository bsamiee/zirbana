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

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Python;

impl Runtime for Python {
    fn file(&self) -> &'static str { "backend.py" }

    fn program(&self) -> &'static str { "python3" }

    fn sdk_variable(&self) -> &'static str { "PYTHONPATH" }

    fn evaluator(&self, output: &Path) -> Command {
        let mut python = Command::new(self.program());
        python.env_remove("PYTHONSAFEPATH").env_remove("PYTHONINSPECT").args(["-m", "zirbana.evaluation"]).arg(output).arg(self.file());
        python
    }

    fn starter(&self, starter: &Starter, _: &Path) -> String {
        let syntax = Syntax { name: str::to_snake_case, options: ("", "=", ""), web: ("{\"web\": {", "}}"), field: ("\"", "\": "), .. };
        let Parts { imports, server, backend, declared } = syntax.parts(starter);
        let server = server.map_or_default(|server| format!("server = {server}\n\n"));
        format!("from zirbana import {imports}\n\n{server}project = backend(\n    {backend},\n{declared})\n")
    }

    fn installer(&self, project: &Path) -> Result<Option<Installer>, DeploymentError> {
        let lockfile = existing(fs_err::metadata(project.join("uv.lock")))?.filter(Metadata::is_file);
        Ok(lockfile.map(|_| {
            let mut command = Command::new("uv");
            command.env_remove("UV_PROJECT_ENVIRONMENT").args(["sync", "--locked"]);
            Installer { command, programs: Some(project.join(".venv/bin")) }
        }))
    }

    fn install_locks(&self, host: &Host) -> Vec<PathBuf> {
        let mut programs = env::split_paths(&host.path).map(|folder| host.root.join(folder).join(self.program()));
        let is_file = |path: &Path| fs_err::metadata(path).is_ok_and(|found| found.is_file());
        let interpreter = programs.find(|program| is_file(program));
        let environment = interpreter.as_deref().and_then(|program| program.ancestors().nth(2)).filter(|environment| is_file(&environment.join("pyvenv.cfg")));
        environment.map(|environment| environment.join(".lock")).into_iter().collect()
    }
}
