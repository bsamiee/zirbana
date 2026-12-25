use std::io;
use std::process::Stdio;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use zirbana::names::Name;
use zirbana_deployment::ownership::checkout;
use zirbana_docker::{Docker, Project};

use super::{ENGINE, endpoint, home, own_home, own_project, unique};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Checkout {
    pub(crate) root: TempDir,
    pub(crate) home: TempDir,
    pub(crate) backend: Name,
    pub(crate) project: Project,
}

impl Checkout {
    pub(crate) fn new(docker: &Docker, purpose: &str) -> io::Result<Self> {
        let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, home()?);
        let backend = Name::try_new(unique(purpose)).map_err(io::Error::other)?;
        let project = checkout(&backend, &fs_err::canonicalize(root.path())?);
        own_project(docker, &project.name)?;
        own_home(docker, home.path())?;
        Ok(Self { root, home, backend, project })
    }

    pub(crate) fn define(&self, stated: &Value) -> io::Result<()> {
        let mut document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend });
        document.as_object_mut().into_iter().for_each(|fields| fields.extend(stated.as_object().cloned().unwrap_or_default()));
        fs_err::write(self.root.path().join("backend.ts"), format!("export default {document};\n"))
    }

    pub(crate) fn engine(&self, arguments: &[&str]) -> io::Result<Command> {
        let mut command = Command::new(ENGINE);
        command
            .args(arguments)
            .current_dir(self.root.path())
            .env_clear()
            .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
            .env("HOME", self.home.path())
            .env("DOCKER_HOST", endpoint::docker_host()?)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Ok(command)
    }
}
