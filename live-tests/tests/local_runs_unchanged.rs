#![cfg(target_os = "macos")]

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{self, Output, Stdio};
use std::{io, thread};

use cargo_metadata::Message;
use serde_json::json;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::time::Instant;
use zirbana_document::Scope;
use zirbana_drivers::docker::reached;
use zirbana_drivers::supervisor::{On, observed_status};
use zirbana_planner::access::endpoint;
use zirbana_planner::supervisor::Status;
use zirbana_types::Os;

const DAEMON: &str = "zirbana.zirbana-trial-local.local.sleeper";

struct Home(TempDir);

impl Home {
    fn folder(&self) -> PathBuf { self.0.path().join(".zirbana") }
}

impl Drop for Home {
    fn drop(&mut self) {
        let uid = rustix::process::getuid().as_raw();
        let booted = ["gui", "user"].map(|domain| process::Command::new("launchctl").args(["bootout", &format!("{domain}/{uid}/{DAEMON}")]).stdout(Stdio::null()).stderr(Stdio::null()).status());
        let limactl = self.folder().join("bin/limactl");
        let deleted = fs_err::exists(self.folder().join("lima/zirbana")).and_then(|made| {
            if !made {
                return Ok(None);
            }
            process::Command::new(&limactl)
                .args(["delete", "--force", "zirbana"])
                .env("LIMA_HOME", self.folder().join("lima"))
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .stdin(Stdio::null())
                .output()
                .map(|output| Some(output.status))
        });
        assert!(
            thread::panicking() || (booted.iter().all(Result::is_ok) && deleted.as_ref().is_ok_and(|status| status.is_none_or(|status| status.success()))),
            "the case boots out {DAEMON} and deletes its guest: {booted:?}, {deleted:?}"
        );
    }
}

#[tokio::test]
#[ignore = "its apply loads a job in the owner's own launchd domain, and its expected plans predate decision 488's rows, until a pass over this case runs it (open row [195])"]
async fn a_plan_changes_nothing_and_a_second_apply_of_one_definition_changes_nothing() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-local";
    const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    const CONTAINER: &str = "zirbana.zirbana-trial-local.local.web";
    const NETWORK: &str = "zirbana.zirbana-trial-local.local";
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let failed = |output: &Output| io::Error::other(format!("cargo build of the engine ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr)));
    let cargo =
        Command::new(env!("CARGO")).args(["build", "--package", "zirbana-cli", "--message-format", "json-render-diagnostics"]).current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/..")).output().await?;
    cargo.status.success().ok_or_else(|| failed(&cargo))?;
    let built = Message::parse_stream(cargo.stdout.as_slice()).map(|message| {
        message.map(|message| match message {
            Message::CompilerArtifact(artifact) if artifact.target.name == "zirbana" => artifact.executable,
            _ => None,
        })
    });
    let engine = built.collect::<io::Result<Vec<_>>>()?.into_iter().flatten().next_back().ok_or_else(|| io::Error::other("cargo named no engine it built"))?;
    let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, Home(tempfile::Builder::new().prefix("zirbana-trial-local-").tempdir_in("/tmp")?));
    let (container, daemon) = (format!(r#"{{ id: "container:web", image: "{BASE}", command: ["sleep", "3600"] }}"#), r#"{ id: "daemon:sleeper", command: ["/bin/sleep", "600"] }"#);
    let definition = format!(r#"export default {{ schema: "{VERSION}", backend: "{BACKEND}", local: {{ containers: [{container}], daemons: [{daemon}] }} }};"#);
    fs_err::tokio::write(root.path().join("backend.ts"), definition).await?;
    let (folder, path) = (home.folder(), home.0.path());
    let timer = zirbana_planner::supervisor::tend(Scope::User, path);
    let (socket, file) = (endpoint(Os::Macos, &folder), path.join(format!("Library/LaunchAgents/{DAEMON}.plist")));
    let run = async |arguments: &[&str]| {
        let began = Instant::now();
        let output = Command::new(engine.as_std_path()).args(arguments).current_dir(root.path()).env("HOME", path).stdin(Stdio::null()).output().await?;
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned());
        let report = format!("zirbana {} ended with {} in {:.1} s\n--- stdout\n{stdout}--- stderr\n{stderr}---\n", arguments.join(" "), output.status, began.elapsed().as_secs_f64());
        tokio::io::stdout().write_all(report.as_bytes()).await?;
        io::Result::Ok((output.status.code(), stdout, stderr))
    };
    let held = async || {
        let inspected = reached(&socket).map_err(io::Error::other)?.inspect_container(CONTAINER, None).await.map_err(io::Error::other)?;
        let status = observed_status(On::Here, Os::Macos, Scope::User, DAEMON).await.map_err(io::Error::other)?;
        io::Result::Ok((inspected.id, inspected.state.and_then(|state| state.running), status))
    };

    let first_plan = run(&["plan"]).await?;
    let planned_nothing = (fs_err::tokio::try_exists(&socket).await?, fs_err::tokio::try_exists(&file).await?);
    let first_apply = run(&["apply"]).await?;
    let (made, running, loaded) = held().await?;
    let second_plan = run(&["plan"]).await?;
    let as_json = run(&["plan", "--json"]).await?;
    let second_apply = run(&["apply"]).await?;
    let (kept, still, unchanged) = held().await?;

    assert_eq!(
        first_plan,
        (Some(0), format!("guest: start\nengine {VERSION}: write\ntimer {timer}: load\ncontainers: planned once Docker answers\ndaemon {DAEMON}: load\n"), String::new()),
        "decisions 208, 424, 425, and 488: a first plan starts the guest, installs the engine's copy and its timer, plans its containers once it runs, and loads the daemon"
    );
    assert_eq!(planned_nothing, (false, false), "a plan starts no guest and writes no daemon's file");
    let applied = format!("guest: start\nengine {VERSION}: write\ntimer {timer}: load\nimage {BASE}: pull\nnetwork {NETWORK}: create\ncontainer {CONTAINER}: create\ndaemon {DAEMON}: load\n");
    assert_eq!(
        (first_apply.0, first_apply.1),
        (Some(0), applied),
        "decisions 399, 400, and 488: the guest, the engine's copy and its timer, then the pull, the network, the container, and the daemon"
    );
    assert_eq!(running, Some(true), "decision 405: a container whose `start` is `'boot'` runs once applied");
    assert!(matches!(loaded, Status::Running { pid: _ }), "the loaded daemon runs its program, where its status is {loaded:?}");
    let nothing = format!("guest: unchanged\nengine {VERSION}: unchanged\ntimer {timer}: unchanged\ncontainer {CONTAINER}: unchanged\ndaemon {DAEMON}: unchanged\n");
    assert_eq!(second_plan, (Some(0), nothing.clone(), String::new()), "decision 425: a plan after the apply has nothing to do and exits 0");
    let (status, printed, stderr) = as_json;
    let rows = serde_path_to_error::deserialize::<_, serde_json::Value>(&mut serde_json::Deserializer::from_str(&printed)).map_err(io::Error::other)?;
    assert_eq!(
        (status, rows, stderr),
        (
            Some(0),
            json!({
                "guest": "unchanged",
                "restarted": [],
                "engine": [{ "thing": "engine", "name": VERSION, "change": "unchanged" }, { "thing": "timer", "name": timer, "change": "unchanged" }],
                "containers": [{ "thing": "container", "name": CONTAINER, "change": "unchanged" }],
                "daemons": [{ "thing": "daemon", "name": DAEMON, "change": "unchanged" }],
            }),
            String::new()
        ),
        "decision 424: the same plan as JSON under `--json`"
    );
    assert_eq!(second_apply, (Some(0), nothing, String::new()), "a second apply of the same definition is a plan with nothing to do, and logs no warning");
    let permissions = fs_err::tokio::metadata(&file).await?.permissions().mode() & 0o777;
    assert_eq!(permissions, 0o600, "decision 239: the daemon's property list is its user's alone");
    assert_eq!((kept, still), (made, Some(true)), "the second apply leaves the container the first made, running");
    assert_eq!(unchanged, loaded, "the second apply leaves the daemon's job running as the same process");
    Ok(())
}
