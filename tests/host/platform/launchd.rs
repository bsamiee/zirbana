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
use zirbana::names::Name;
use zirbana_deployment::machines::daemons::{manager, service, service_prefix};
use zirbana_deployment::ownership::project;
use zirbana_machine::Machine;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::NativeNames;
use zirbana_service_manager::plan::{Action, Plan};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{ProcessState, ServiceManager};
use zirbana_terminal::process::ExitStatus;

use crate::support::services::decoded;
use crate::support::{home, unique};

// --- [FIXTURE] -------------------------------------------------------------------------

struct Job<'home> {
    home: &'home Path,
    services: ServiceManager,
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
            services: manager(Machine::Local, home),
            backend: Name::try_new(backend).map_err(io::Error::other)?,
            environment: Name::try_new(environment).map_err(io::Error::other)?,
            label: format!("zirbana.{backend}.{environment}.sample"),
            domain,
        })
    }

    fn path(&self, folder: &str) -> PathBuf { self.home.join(folder).join(format!("{}.plist", self.label)) }

    fn target(&self) -> String { format!("{}/{}", self.domain, self.label) }

    async fn apply(&self, rows: &serde_json::Value) -> io::Result<Plan> {
        let prefix = service_prefix(&project(&self.backend, &self.environment));
        let document = decoded(&json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend, "local": { "daemons": rows } }))?;
        let resources = resolved(&document, Os::Macos, &NativeNames::default()).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
        let wanted = resources.daemons.iter().map(|daemon| service(&prefix, daemon, self.home, self.home)).collect::<Vec<_>>();
        let failed = |errors| io::Error::other(format!("{errors:?}"));
        let observed = self.services.observe(&prefix, &wanted).await.map_err(failed)?;
        let plan = self.services.plan(&prefix, &wanted, &observed).map_err(failed)?;
        time::timeout(Duration::from_secs(20), self.services.apply(&plan, NonZero::<usize>::MIN)).await?.map_err(failed)?;
        Ok(plan)
    }

    async fn bootstrap(&self, file: &Path) -> io::Result<()> { succeeded(launchctl([OsStr::new("bootstrap"), OsStr::new(&self.domain), file.as_os_str()]).await?).map(drop) }

    async fn status(&self) -> io::Result<ProcessState> { Ok(self.services.status(Scope::User, &self.label).await.map_err(io::Error::other)?.unwrap_or_default().process) }

    async fn settled(&self, holds: impl Fn(&ProcessState) -> bool) -> io::Result<ProcessState> {
        let mut last = self.status().await?;
        let settling = async {
            while !holds(&last) {
                time::sleep(Duration::from_millis(100)).await;
                last = self.status().await?;
            }
            Ok::<_, io::Error>(())
        };
        let settled = time::timeout(Duration::from_secs(10), settling).await;
        settled.map_err(|_| io::Error::new(ErrorKind::TimedOut, format!("{} stays {last:?}", self.label)))?.map(|()| last)
    }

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
            Some(0 | 3 | 36 | 112 | 113) => {
                let is_loaded = || Command::new("launchctl").args(["print", &target]).output().map(|printed| printed.status.success());
                while is_loaded()? {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Ok(())
            }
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
    let refused = output.status.exit_ok().map_err(|status| io::Error::other(format!("launchctl exited {status}: {}", String::from_utf8_lossy(&output.stderr))));
    refused.map(|()| output.stdout)
}

fn plist(path: &Path) -> io::Result<Dictionary> { plist::from_file(path).map_err(io::Error::other) }

fn arguments(list: &Dictionary) -> Option<Vec<&str>> { list.get("ProgramArguments")?.as_array()?.iter().map(Value::as_string).collect() }

// --- [CASES] ---------------------------------------------------------------------------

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
    let running = job.settled(|state| matches!(state, ProcessState::Running { .. })).await?;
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
    let reloaded = job.settled(|state| matches!(state, ProcessState::Running { .. }) && *state != running).await?;
    assert_eq!(emitted().await?, nonce, "launchd ran the restored arguments");
    assert_eq!(fs_err::read(&file)?, installed);
    assert_eq!(fs_err::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    job.apply(&rows).await?;
    assert_eq!(job.status().await?, reloaded);

    let absent = json!([]);
    job.apply(&absent).await?;
    job.settled(|state| *state == ProcessState::NotLoaded).await?;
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
    assert_eq!(job.status().await?, ProcessState::NotLoaded);
    assert_eq!(arguments(&plist(&file)?).as_deref(), Some(["/bin/sleep", "600"].as_slice()));
    assert!(!fs_err::exists(job.path("Library/LaunchAgents"))?);
    job.apply(&initial).await?;
    assert_eq!(job.status().await?, ProcessState::NotLoaded);

    job.bootstrap(&file).await?;
    job.settled(|state| matches!(state, ProcessState::Running { .. })).await?;
    job.apply(&revised).await?;
    job.settled(|state| *state == ProcessState::Ended(ExitStatus::Exited(23))).await?;
    let unchanged = job.apply(&revised).await?;
    assert!(matches!(unchanged.stages().flatten().map(|change| &change.action).collect::<Vec<_>>().as_slice(), [Action::Unchanged]), "{unchanged:?}");
    assert_eq!(job.status().await?, ProcessState::Ended(ExitStatus::Exited(23)));

    job.apply(&json!([])).await?;
    job.settled(|state| *state == ProcessState::NotLoaded).await?;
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
    orphan.settled(|state| matches!(state, ProcessState::Running { .. })).await?;
    let running = |state: &ProcessState| matches!(state, ProcessState::Running { .. });
    let unaffected = [preview.settled(running).await?, neighbor.settled(running).await?];
    let adjacent = [&preview, &neighbor].map(|job| job.path("Library/LaunchAgents"));
    let content = [fs_err::read(&adjacent[0])?, fs_err::read(&adjacent[1])?];
    fs_err::remove_file(orphan.path("Library/LaunchAgents"))?;

    let absent = json!([]);
    let removal = orphan.apply(&absent).await?;
    assert!(matches!(removal.stages().flatten().map(|change| &change.action).collect::<Vec<_>>().as_slice(), [Action::Remove(paths)] if paths.is_empty()), "{removal:?}");
    orphan.settled(|state| *state == ProcessState::NotLoaded).await?;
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
    job.settled(|status| *status == ProcessState::Ended(ExitStatus::Exited(17))).await?;
    assert_eq!(fs_err::metadata(&copy)?.permissions().mode() & 0o777, 0o755);
    let executable = fs_err::File::open(&copy)?;
    job.apply(&rows).await?;
    assert_eq!(fs_err::metadata(&copy)?.ino(), executable.metadata()?.ino());

    fs_err::write(&source, revised)?;
    job.apply(&rows).await?;
    job.settled(|status| *status == ProcessState::Ended(ExitStatus::Exited(29))).await?;
    assert_eq!(fs_err::read(&copy)?, revised);

    job.apply(&json!([{ "id": "daemon:sample", "command": ["/bin/sleep", "600"] }])).await?;
    job.settled(|status| matches!(status, ProcessState::Running { .. })).await?;
    assert!(!fs_err::exists(&folder)?);

    job.apply(&json!([])).await?;
    job.settled(|status| *status == ProcessState::NotLoaded).await?;
    assert!(!fs_err::exists(job.path("Library/LaunchAgents"))?);
    assert_eq!(fs_err::read(&source)?, revised);
    Ok(())
}
