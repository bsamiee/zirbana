use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io::{self, ErrorKind};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use plist::{Dictionary, Value};
use serde_json::json;
use tokio::time;
use zirbana::daemon::Scope;
use zirbana::errors::Subject;
use zirbana::host::Os;
use zirbana::names::Name;
use zirbana_service_manager::endpoint::Endpoint;
use zirbana_service_manager::jobs::{self, Act, Plan, Status};

use crate::support::{awaited, daemons, home, settled, unique};

// --- [FIXTURE] ---------------------------------------------------------------------------

const ON: Endpoint<'static> = Endpoint::Here(Os::Macos);

struct Job<'home> {
    home: &'home Path,
    backend: Name,
    environment: Name,
    label: String,
    domain: String,
}

impl<'home> Job<'home> {
    async fn new(home: &'home Path, backend: &str, environment: &str) -> io::Result<Self> {
        let uid = rustix::process::getuid().as_raw();
        let gui = format!("gui/{uid}");
        let observed = launchctl(["print", &gui]).await?;
        let domain = match observed.status.code() {
            Some(112 | 113) => format!("user/{uid}"),
            _ => succeeded(observed).map(|_| gui)?,
        };
        Ok(Self {
            home,
            backend: Name::try_new(backend).map_err(io::Error::other)?,
            environment: Name::try_new(environment).map_err(io::Error::other)?,
            label: format!("zirbana.{backend}.{environment}.sample"),
            domain,
        })
    }

    fn path(&self, folder: &str) -> PathBuf { self.home.join(folder).join(format!("{}.plist", self.label)) }

    fn target(&self) -> String { format!("{}/{}", self.domain, self.label) }

    async fn apply(&self, rows: &serde_json::Value) -> io::Result<Plan> {
        let prefix = jobs::prefixed(&self.backend, &self.environment);
        let wanted = daemons(Os::Macos, self.backend.as_ref(), rows)?;
        let failed = |errors| io::Error::other(format!("{errors:?}"));
        let bound = NonZero::<usize>::MIN;
        let observed = jobs::observe(ON, self.home, &prefix, &wanted, bound).await.map_err(failed)?;
        let plan = jobs::plan(Os::Macos, &prefix, self.home, &wanted, &observed, &Subject::Local).map_err(failed)?;
        time::timeout(Duration::from_secs(20), plan.apply(ON, self.home, bound)).await?.map_err(failed)?;
        Ok(plan)
    }

    async fn bootstrap(&self, file: &Path) -> io::Result<()> { succeeded(launchctl([OsStr::new("bootstrap"), OsStr::new(&self.domain), file.as_os_str()]).await?).map(drop) }

    async fn status(&self) -> io::Result<Status> { Ok(jobs::status(ON, Scope::User, &self.label).await.map_err(io::Error::other)?.status) }

    async fn settled(&self, holds: impl Fn(&Status) -> bool) -> io::Result<Status> { settled(Os::Macos, Scope::User, &self.label, holds).await }

    async fn overridden(&self) -> io::Result<Option<String>> {
        let output = succeeded(launchctl(["print-disabled", &self.domain]).await?)?;
        let key = format!("\"{}\"", self.label);
        Ok(String::from_utf8_lossy(&output).lines().filter_map(|line| line.trim().split_once(" => ")).find_map(|(label, setting)| (label == key).then(|| setting.to_owned())))
    }
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        let target = self.target();
        let outcome = Command::new("launchctl").args(["bootout", &target]).output().and_then(|output| match output.status.code() {
            Some(0 | 3 | 36 | 112 | 113) => awaited(
                10,
                || {
                    let printed = Command::new("launchctl").args(["print", &target]).output()?;
                    match printed.status.code() {
                        Some(3 | 112 | 113) => Ok(true),
                        _ => succeeded(printed).map(|_| false),
                    }
                },
                |unloaded| *unloaded,
            )
            .map(drop),
            _ => succeeded(output).map(drop),
        });
        assert!(outcome.is_ok() || std::thread::panicking(), "cleaning up {target}: {outcome:?}");
    }
}

async fn launchctl(arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> io::Result<Output> {
    let mut command = tokio::process::Command::new("launchctl");
    time::timeout(Duration::from_secs(10), command.args(arguments).stdin(Stdio::null()).kill_on_drop(true).output()).await?
}

fn succeeded(output: Output) -> io::Result<Vec<u8>> {
    match output.status.success() {
        true => Ok(output.stdout),
        false => Err(io::Error::other(format!("launchctl exited {}: {}", output.status, String::from_utf8_lossy(&output.stderr)))),
    }
}

fn plist(path: &Path) -> io::Result<Dictionary> { plist::from_file(path).map_err(io::Error::other) }

fn arguments(list: &Dictionary) -> Option<Vec<&str>> { list.get("ProgramArguments")?.as_array()?.iter().map(Value::as_string).collect() }

// --- [CASES] -----------------------------------------------------------------------------

#[tokio::test]
async fn a_login_daemon_reloads_after_a_plist_edit_and_leaves_no_override() -> io::Result<()> {
    let home = home()?;
    let job = Job::new(home.path(), &unique("trial-login"), "local").await?;
    let file = job.path("Library/LaunchAgents");
    let marker = home.path().join("started");
    let marker_path = marker.to_str().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, marker.display().to_string()))?;
    let nonce = unique("declared");
    let program = r#"printf '%s' "$1" > "$2.tmp" && /bin/mv "$2.tmp" "$2" && exec /bin/sleep 600"#;
    let command = ["/bin/sh", "-c", program, "daemon", &nonce, marker_path];
    let emitted = async || {
        time::timeout(Duration::from_secs(10), async {
            loop {
                match fs_err::tokio::read_to_string(&marker).await {
                    Err(error) if error.kind() == ErrorKind::NotFound => time::sleep(Duration::from_millis(100)).await,
                    result => break result,
                }
            }
        })
        .await
        .map_err(|_| io::Error::new(ErrorKind::TimedOut, format!("{} did not write its startup marker", job.label)))?
    };
    let rows = json!([{ "id": "daemon:sample", "command": command }]);

    assert_eq!(job.overridden().await?, None);
    job.apply(&rows).await?;
    let running = job.settled(|state| matches!(state, Status::Running { .. })).await?;
    assert_eq!(emitted().await?, nonce);
    let installed = fs_err::read(&file)?;
    job.apply(&rows).await?;
    assert_eq!(job.status().await?, running, "a repeat apply preserves the live process");
    assert_eq!(fs_err::read(&file)?, installed);

    let mut list = plist(&file)?;
    let edited = ["/bin/sh", "-c", program, "daemon", "drifted", marker_path];
    list.insert("ProgramArguments".to_owned(), Value::Array(edited.into_iter().map(Value::from).collect()));
    plist::to_file_xml(&file, &list).map_err(io::Error::other)?;
    fs_err::set_permissions(&file, Permissions::from_mode(0o644))?;
    fs_err::remove_file(&marker)?;
    job.apply(&rows).await?;
    let reloaded = job.settled(|state| matches!(state, Status::Running { .. }) && *state != running).await?;
    assert_eq!(emitted().await?, nonce, "launchd ran the restored arguments");
    assert_eq!(fs_err::read(&file)?, installed);
    assert_eq!(fs_err::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    job.apply(&rows).await?;
    assert_eq!(job.status().await?, reloaded);

    let absent = json!([]);
    job.apply(&absent).await?;
    job.settled(|state| *state == Status::Unloaded).await?;
    assert!(!fs_err::exists(&file)?);
    assert_eq!(job.apply(&absent).await?.stages().flatten().count(), 0);
    assert_eq!(job.overridden().await?, None, "apply leaves the native override database alone");
    Ok(())
}

#[tokio::test]
async fn a_manually_started_daemon_stays_loaded_on_edit_and_is_unloaded_on_removal() -> io::Result<()> {
    let home = home()?;
    let job = Job::new(home.path(), &unique("trial-manual"), "local").await?;
    let file = job.path(".zirbana/daemons");
    let initial = json!([{ "id": "daemon:sample", "command": ["/bin/sleep", "600"], "keep": { "start": "manual" } }]);
    let revised = json!([{ "id": "daemon:sample", "command": ["/bin/sh", "-c", "exit 23"], "keep": { "start": "manual", "restart": "never" } }]);

    assert_eq!(job.overridden().await?, None);
    job.apply(&initial).await?;
    assert_eq!(job.status().await?, Status::Unloaded);
    assert_eq!(arguments(&plist(&file)?).as_deref(), Some(["/bin/sleep", "600"].as_slice()));
    assert!(!fs_err::exists(job.path("Library/LaunchAgents"))?);
    job.apply(&initial).await?;
    assert_eq!(job.status().await?, Status::Unloaded);

    job.bootstrap(&file).await?;
    job.settled(|state| matches!(state, Status::Running { .. })).await?;
    job.apply(&revised).await?;
    job.settled(|state| *state == Status::Exited { code: 23 }).await?;
    let unchanged = job.apply(&revised).await?;
    assert!(matches!(unchanged.stages().flatten().map(|change| &change.act).collect::<Vec<_>>().as_slice(), [Act::Unchanged]), "{unchanged:?}");
    assert_eq!(job.status().await?, Status::Exited { code: 23 });

    job.apply(&json!([])).await?;
    job.settled(|state| *state == Status::Unloaded).await?;
    assert!(!fs_err::exists(&file)?);
    assert_eq!(job.overridden().await?, None);
    Ok(())
}

#[tokio::test]
async fn removing_a_running_orphan_preserves_other_projects_and_environments() -> io::Result<()> {
    let home = home()?;
    let backend = unique("trial-orphan");
    let orphan = Job::new(home.path(), &backend, "local").await?;
    let preview = Job::new(home.path(), &backend, "local-preview").await?;
    let neighbor = Job::new(home.path(), &format!("{backend}-preview"), "local").await?;
    let rows = json!([{ "id": "daemon:sample", "command": ["/bin/sleep", "600"] }]);
    orphan.apply(&rows).await?;
    preview.apply(&rows).await?;
    neighbor.apply(&rows).await?;
    orphan.settled(|state| matches!(state, Status::Running { .. })).await?;
    let running = |state: &Status| matches!(state, Status::Running { .. });
    let unaffected = [preview.settled(running).await?, neighbor.settled(running).await?];
    let adjacent = [&preview, &neighbor].map(|job| job.path("Library/LaunchAgents"));
    let content = [fs_err::read(&adjacent[0])?, fs_err::read(&adjacent[1])?];
    fs_err::remove_file(orphan.path("Library/LaunchAgents"))?;

    let absent = json!([]);
    let removal = orphan.apply(&absent).await?;
    assert!(matches!(removal.stages().flatten().map(|change| &change.act).collect::<Vec<_>>().as_slice(), [Act::Remove(paths)] if paths.is_empty()), "{removal:?}");
    orphan.settled(|state| *state == Status::Unloaded).await?;
    assert_eq!(orphan.apply(&absent).await?.stages().flatten().count(), 0);
    assert_eq!([preview.status().await?, neighbor.status().await?], unaffected);
    assert_eq!([fs_err::read(&adjacent[0])?, fs_err::read(&adjacent[1])?], content);
    Ok(())
}

#[tokio::test]
async fn a_daemon_runs_each_uploaded_binary_revision_and_clears_the_copy_on_switch() -> io::Result<()> {
    let home = home()?;
    let job = Job::new(home.path(), &unique("trial-upload"), "local").await?;
    let source = job.home.join("sample");
    let folder = job.home.join(".zirbana/daemons").join(&job.label);
    let copy = folder.join("sample");
    let rows = json!([{ "id": "daemon:sample", "command": ["sample"], "binary": { "file": source }, "keep": { "restart": "never" } }]);

    let initial = b"#!/bin/sh\nexit 17\n";
    let revised = b"#!/bin/sh\nexit 29\n";
    fs_err::write(&source, initial)?;
    job.apply(&rows).await?;
    job.settled(|status| *status == Status::Exited { code: 17 }).await?;
    assert_eq!(fs_err::metadata(&copy)?.permissions().mode() & 0o777, 0o755);
    let executable = fs_err::File::open(&copy)?;
    job.apply(&rows).await?;
    assert_eq!(fs_err::metadata(&copy)?.ino(), executable.metadata()?.ino());

    fs_err::write(&source, revised)?;
    job.apply(&rows).await?;
    job.settled(|status| *status == Status::Exited { code: 29 }).await?;
    assert_eq!(fs_err::read(&copy)?, revised);

    job.apply(&json!([{ "id": "daemon:sample", "command": ["/bin/sleep", "600"] }])).await?;
    job.settled(|status| matches!(status, Status::Running { .. })).await?;
    assert!(!fs_err::exists(&folder)?);

    job.apply(&json!([])).await?;
    job.settled(|status| *status == Status::Unloaded).await?;
    assert!(!fs_err::exists(job.path("Library/LaunchAgents"))?);
    assert_eq!(fs_err::read(&source)?, revised);
    Ok(())
}
