use std::path::{Path, PathBuf};

use heck::ToLowerCamelCase;
use tokio::process::Command;
use zirbana_build::ecosystems::PackageManager;

use super::{Installer, Runtime, repository_folders};
use crate::DeploymentError;
use crate::definition::starter::{Parts, Starter, Syntax};
use crate::host::Host;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct TypeScript;

impl Runtime for TypeScript {
    fn file(&self) -> &'static str { "backend.ts" }

    fn program(&self) -> &'static str { "node" }

    fn sdk_variable(&self) -> &'static str { "ZIRBANA_EVALUATOR" }

    fn evaluator(&self, output: &Path) -> Command {
        const LOAD: &str = r#"import { pathToFileURL } from "node:url";
const evaluator = process.env.ZIRBANA_EVALUATOR ?? "zirbana/evaluation";
const file = ["/", "./", "../"].some(prefix => evaluator.startsWith(prefix));
await import(file ? pathToFileURL(evaluator) : evaluator);"#;
        let mut node = Command::new(self.program());
        node.env_remove("NODE_OPTIONS").args(["--permission-audit", "--input-type=module", "--eval", LOAD]).arg(output).arg(self.file());
        node
    }

    fn starter(&self, starter: &Starter, _: &Path) -> String {
        let syntax = Syntax { name: str::to_lower_camel_case, options: ("{ ", ": ", " }"), web: ("{ web: { ", " } }"), .. };
        let Parts { imports, server, backend, declared } = syntax.parts(starter);
        let server = server.map_or_default(|server| format!("const server = {server};\n\n"));
        format!("import {{ {imports} }} from 'zirbana';\n\n{server}export default backend(\n    {backend},\n{declared});\n")
    }

    fn installer(&self, project: &Path) -> Result<Option<Installer>, DeploymentError> {
        let installer = |manager: PackageManager| {
            let mut command = Command::new(manager.to_string());
            command.env("YARN_NODE_LINKER", "node-modules").env_remove("NODE_ENV").args(manager.frozen_install());
            Installer { command, .. }
        };
        Ok(PackageManager::of(project)?.map(installer))
    }

    fn install_state(&self, host: &Host) -> Vec<PathBuf> { PackageManager::install_state(&repository_folders(&host.root)) }

    fn install_locks(&self, host: &Host) -> Vec<PathBuf> { PackageManager::install_locks(&repository_folders(&host.root)) }
}
