use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use futures::{TryStreamExt, stream};
use plist::{Dictionary, Value};
use serde_json::json;
use tempfile::TempDir;
use tokio::time;
use zirbana_document::error::Subject;
use zirbana_document::host::{Os, Scope};
use zirbana_document::names::Name;
use zirbana_supervisor::endpoint::Endpoint;
use zirbana_supervisor::jobs::{self, Act, Status};

use crate::support::{awaited, daemons, settled, unique};

// --- [FIXTURE] ---------------------------------------------------------------------------

const ON: Endpoint<'static> = Endpoint::Here(Os::Macos);

struct Job {
    home: TempDir,
    backend: Name,
    environment: Name,
    label: String,
    domain: String,
}

impl Job {
    fn new(backend: &str) -> io::Result<Self> {
        let uid = rustix::process::getuid().as_raw();
        let console = fs_err::metadata("/dev/console")?.uid();
        let domain = format!("{}/{uid}", match console == uid { true => "gui", false => "user" });
        Ok(Self {
            home: TempDir::new()?,
            backend: Name::try_new(backend).map_err(io::Error::other)?,
            environment: Name::try_new("local").map_err(io::Error::other)?,
            label: format!("zirbana.{backend}.local.sample"),
            domain,
        })
    }

    fn path(&self, folder: &str) -> PathBuf { self.home.path().join(folder).join(format!("{}.plist", self.label)) }

    fn target(&self) -> String { format!("{}/{}", self.domain, self.label) }

    async fn apply(&self, rows: serde_json::Value) -> io::Result<Vec<Act>> {
        let home = self.home.path();
        let prefix = jobs::prefixed(&self.backend, &self.environment);
        let wanted = daemons(Os::Macos, self.backend.as_ref(), &rows)?;
        let observed = jobs::observe(ON, home, &self.backend, &self.environment, &wanted, NonZero::<usize>::MIN)
            .await
            .map_err(|errors| io::Error::other(format!("{errors:?}")))?;
        let stages = jobs::plan(Os::Macos, &prefix, home, &wanted, &observed, &Subject::Local)
            .map_err(|errors| io::Error::other(format!("{errors:?}")))?;
        stream::iter(stages.into_iter().flatten().map(Ok))
            .and_then(async |change| {
                time::timeout(Duration::from_secs(20), change.apply(ON, home)).await?.map_err(io::Error::other)?;
                Ok(change.act)
            })
            .try_collect()
            .await
    }

    async fn bootstrap(&self, file: &Path) -> io::Result<()> {
        succeeded(tokio::process::Command::new("launchctl")
            .args(["bootstrap", &self.domain]).arg(file).output().await?).map(drop)
    }

    async fn status(&self) -> io::Result<Status> {
        Ok(jobs::status(ON, Scope::User, &self.label).await.map_err(io::Error::other)?.status)
    }

    async fn settled(&self, holds: impl Fn(&Status) -> bool) -> io::Result<Status> {
        settled(Os::Macos, Scope::User, &self.label, holds).await
    }

    async fn overridden(&self) -> io::Result<Option<String>> {
        let output = succeeded(tokio::process::Command::new("launchctl").args(["print-disabled", &self.domain]).output().await?)?;
        let key = format!("\"{}\"", self.label);
        Ok(String::from_utf8_lossy(&output).lines()
            .filter_map(|line| line.trim().split_once(" => "))
            .find_map(|(label, setting)| (label == key).then(|| setting.to_owned())))
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let target = self.target();
        let outcome = Command::new("launchctl").args(["bootout", &target]).output().and_then(|output| match output.status.code() {
            Some(0 | 3 | 113) => Ok(()),
            Some(36) => awaited(10, || Command::new("launchctl").args(["print", &target]).output(), |listing| matches!(listing.status.code(), Some(3 | 113))).map(drop),
            _ => succeeded(output).map(drop),
        });
        assert!(outcome.is_ok() || std::thread::panicking(), "cleaning up {target}: {outcome:?}");
    }
}

fn succeeded(output: Output) -> io::Result<Vec<u8>> {
    match output.status.success() {
        true => Ok(output.stdout),
        false => Err(io::Error::other(format!("launchctl exited {}: {}", output.status, String::from_utf8_lossy(&output.stderr)))),
    }
}

fn plist(path: &Path) -> io::Result<Dictionary> {
    plist::from_file(path).map_err(io::Error::other)
}

fn arguments(list: &Dictionary) -> Option<Vec<&str>> {
    list.get("ProgramArguments")?.as_array()?.iter().map(Value::as_string).collect()
}

// --- [CASES] -----------------------------------------------------------------------------

#[tokio::test]
async fn a_login_daemon_reloads_after_a_plist_edit_and_leaves_no_override() -> io::Result<()> {
    let job = Job::new(&unique("trial-login"))?;
    let file = job.path("Library/LaunchAgents");
    let command = ["/bin/sleep", "600"];
    let rows = json!([{ "id": "daemon:sample", "command": command }]);

    assert_eq!(job.overridden().await?, None);
    let first = job.apply(rows.clone()).await?;
    assert!(matches!(first.as_slice(), [Act::Load(_)]), "{first:?}");
    let running = job.settled(|state| matches!(state, Status::Running { .. })).await?;
    let mut list = plist(&file)?;
    assert_eq!(arguments(&list).as_deref(), Some(command.as_slice()));
    assert_eq!(fs_err::metadata(&file)?.mode() & 0o777, 0o600);
    assert_eq!(job.apply(rows.clone()).await?, [Act::Unchanged]);
    assert_eq!(job.status().await?, running, "a repeat apply preserves the live process");

    list.insert("ProgramArguments".to_owned(), Value::Array(vec!["/bin/sleep".into(), "5".into()]));
    plist::to_file_xml(&file, &list).map_err(io::Error::other)?;
    let revision = job.apply(rows.clone()).await?;
    assert!(matches!(revision.as_slice(), [Act::Reload(_)]), "{revision:?}");
    let reloaded = job.settled(|state| matches!(state, Status::Running { .. }) && *state != running).await?;
    assert_eq!(arguments(&plist(&file)?).as_deref(), Some(command.as_slice()));
    assert_eq!(job.apply(rows).await?, [Act::Unchanged]);
    assert_eq!(job.status().await?, reloaded);

    let removal = job.apply(json!([])).await?;
    assert!(matches!(removal.as_slice(), [Act::Remove(paths)] if paths.len() == 1 && paths.contains(&file)), "{removal:?}");
    job.settled(|state| *state == Status::Unloaded).await?;
    assert!(!fs_err::exists(&file)?);
    assert!(job.apply(json!([])).await?.is_empty());
    assert_eq!(job.overridden().await?, None, "apply leaves the native override database alone");
    Ok(())
}

#[tokio::test]
async fn a_manually_started_daemon_stays_loaded_on_edit_and_is_unloaded_on_removal() -> io::Result<()> {
    let job = Job::new(&unique("trial-manual"))?;
    let file = job.path(".zirbana/daemons");
    let initial = json!([{ "id": "daemon:sample", "command": ["/bin/sleep", "600"], "keep": { "start": "manual" } }]);
    let revised = json!([{ "id": "daemon:sample", "command": ["/bin/sh", "-c", "exit 23"], "keep": { "start": "manual", "restart": "never" } }]);

    assert_eq!(job.overridden().await?, None);
    let written = job.apply(initial.clone()).await?;
    assert!(matches!(written.as_slice(), [Act::Write(_)]), "{written:?}");
    assert_eq!(job.status().await?, Status::Unloaded);
    assert_eq!(arguments(&plist(&file)?).as_deref(), Some(["/bin/sleep", "600"].as_slice()));
    assert_eq!(fs_err::metadata(&file)?.mode() & 0o777, 0o600);
    assert_eq!(job.apply(initial).await?, [Act::Unchanged]);
    assert_eq!(job.status().await?, Status::Unloaded);

    job.bootstrap(&file).await?;
    job.settled(|state| matches!(state, Status::Running { .. })).await?;
    let revision = job.apply(revised.clone()).await?;
    assert!(matches!(revision.as_slice(), [Act::Reload(_)]), "{revision:?}");
    job.settled(|state| *state == Status::Exited { code: 23 }).await?;
    assert_eq!(job.apply(revised).await?, [Act::Unchanged]);
    assert_eq!(job.status().await?, Status::Exited { code: 23 });

    job.apply(json!([])).await?;
    job.settled(|state| *state == Status::Unloaded).await?;
    assert!(!fs_err::exists(&file)?);
    assert_eq!(job.overridden().await?, None);
    Ok(())
}

#[tokio::test]
async fn removing_a_running_orphan_preserves_the_neighboring_project() -> io::Result<()> {
    let backend = unique("trial-orphan");
    let orphan = Job::new(&backend)?;
    let neighbor = Job::new(&format!("{backend}-neighbor"))?;
    let rows = json!([{ "id": "daemon:sample", "command": ["/bin/sleep", "600"] }]);
    orphan.apply(rows.clone()).await?;
    neighbor.apply(rows).await?;
    orphan.settled(|state| matches!(state, Status::Running { .. })).await?;
    let unaffected = neighbor.settled(|state| matches!(state, Status::Running { .. })).await?;
    fs_err::remove_file(orphan.path("Library/LaunchAgents"))?;

    let removal = orphan.apply(json!([])).await?;
    assert!(matches!(removal.as_slice(), [Act::Remove(paths)] if paths.is_empty()), "{removal:?}");
    orphan.settled(|state| *state == Status::Unloaded).await?;
    assert!(orphan.apply(json!([])).await?.is_empty());
    assert_eq!(neighbor.status().await?, unaffected);
    assert!(fs_err::exists(neighbor.path("Library/LaunchAgents"))?);
    Ok(())
}

#[tokio::test]
async fn a_daemon_runs_each_uploaded_binary_revision_and_clears_the_copy_on_switch() -> io::Result<()> {
    let job = Job::new(&unique("trial-upload"))?;
    let source = job.home.path().join("sample");
    let folder = job.home.path().join(".zirbana/daemons").join(&job.label);
    let copy = folder.join("sample");
    let rows = json!([{ "id": "daemon:sample", "command": ["sample"], "binary": { "file": source }, "keep": { "restart": "never" } }]);

    fs_err::write(&source, b"#!/bin/sh\nexit 17\n")?;
    job.apply(rows.clone()).await?;
    job.settled(|status| *status == Status::Exited { code: 17 }).await?;
    assert_eq!(fs_err::metadata(&copy)?.permissions().mode() & 0o777, 0o755);
    assert_eq!(job.apply(rows.clone()).await?, [Act::Unchanged]);

    fs_err::write(&source, b"#!/bin/sh\nexit 29\n")?;
    let revision = job.apply(rows).await?;
    assert!(matches!(revision.as_slice(), [Act::Reload(_)]), "{revision:?}");
    job.settled(|status| *status == Status::Exited { code: 29 }).await?;
    assert_eq!(fs_err::read(&copy)?, b"#!/bin/sh\nexit 29\n");

    job.apply(json!([{ "id": "daemon:sample", "command": ["/bin/sleep", "600"] }])).await?;
    job.settled(|status| matches!(status, Status::Running { .. })).await?;
    assert!(!fs_err::exists(&folder)?);

    job.apply(json!([])).await?;
    job.settled(|status| *status == Status::Unloaded).await?;
    assert!(!fs_err::exists(job.path("Library/LaunchAgents"))?);
    assert_eq!(fs_err::read(&source)?, b"#!/bin/sh\nexit 29\n");
    Ok(())
}
