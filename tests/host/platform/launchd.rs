use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use zirbana::literal;
use zirbana::names::Name;
use zirbana_deployment::host::ownership::project;
use zirbana_deployment::machines::daemons::{manager, service, service_prefix};
use zirbana_machine::Machine;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::NativeNames;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{ProcessState, ServiceManager};
use zirbana_terminal::process::ExitStatus;

use super::until;
use crate::support::services::decoded;
use crate::support::{home, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Job<'home> {
    home: &'home Path,
    services: ServiceManager,
    backend: Name,
    prefix: String,
}

impl<'home> Job<'home> {
    fn new(home: &'home Path) -> io::Result<Self> {
        let backend = Name::try_new(unique("trial-upload")).map_err(io::Error::other)?;
        let prefix = service_prefix(&project(&backend, &literal!(Name, "local")));
        Ok(Self { home, services: manager(Machine::Local, home), backend, prefix })
    }

    fn label(&self) -> String { format!("{}sample", self.prefix) }

    async fn apply(&self, rows: &Value) -> io::Result<()> {
        let document = decoded(&json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend, "local": { "daemons": rows } }))?;
        let resources = resolved(&document, Os::Macos, &NativeNames::default()).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
        let services = resources.daemons.iter().map(|daemon| service(&self.prefix, daemon, self.home, self.home)).collect::<Vec<_>>();
        self.services.reconcile(&self.prefix, &services, NonZero::<usize>::MIN).await.map_err(|failures| io::Error::other(format!("{failures:?}")))
    }

    async fn settled(&self, holds: impl Fn(&ProcessState) -> bool) -> io::Result<ProcessState> {
        let status = async || Ok::<_, io::Error>(self.services.status(Scope::User, &self.label()).await.map_err(io::Error::other)?.unwrap_or_default().process);
        until(Duration::from_secs(10), async || status().await.map(|state| Some(state).filter(&holds))).await
    }
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        const LEAVE: &str = r#"launchctl bootout --wait "gui/$(id -u)/$0" || launchctl bootout --wait "user/$(id -u)/$0""#;
        drop(Command::new("/bin/sh").args(["-c", LEAVE, &self.label()]).output());
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_daemon_runs_each_uploaded_binary_revision_and_clears_the_copy_on_switch() -> io::Result<()> {
    let home = home()?;
    let job = Job::new(home.path())?;
    let source = job.home.join("sample");
    let folder = job.home.join(".zirbana/daemons").join(job.label());
    let copy = folder.join("sample");
    let rows = json!([{ "id": "daemon:sample", "command": ["sample"], "binary": { "file": source }, "keep": { "restart": "never" } }]);

    let initial = b"#!/bin/sh\nexit 17\n";
    let revised = b"#!/bin/sh\nexit 29\n";
    fs_err::write(&source, initial)?;
    job.apply(&rows).await?;
    job.settled(|status| *status == ProcessState::Ended(ExitStatus::Exited(17))).await?;
    assert_eq!(fs_err::metadata(&copy)?.permissions().mode() & 0o777, 0o755);
    let executable = fs_err::File::open(&copy)?;
    job.apply(&rows).await?;
    assert_eq!(fs_err::metadata(&copy)?.ino(), executable.metadata()?.ino());

    fs_err::write(&source, revised)?;
    job.apply(&rows).await?;
    job.settled(|status| *status == ProcessState::Ended(ExitStatus::Exited(29))).await?;
    assert_eq!(fs_err::read(&copy)?, revised);

    job.apply(&json!([{ "id": "daemon:sample", "command": ["/usr/bin/tail", "-f", "/dev/null"] }])).await?;
    job.settled(|status| matches!(status, ProcessState::Running { .. })).await?;
    assert!(!fs_err::exists(&folder)?);

    job.apply(&json!([])).await?;
    job.settled(|status| *status == ProcessState::NotLoaded).await?;
    assert!(!fs_err::exists(job.home.join("Library/LaunchAgents").join(format!("{}.plist", job.label())))?);
    assert_eq!(fs_err::read(&source)?, revised);
    Ok(())
}
