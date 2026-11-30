#![cfg(target_os = "macos")]

use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::SystemTime;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions};
use futures::TryStreamExt as _;
use jiff::{Timestamp, ToSpan as _};
use serde_json::json;
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_document::{Name, Os, Scope, decoded};
use zirbana_drivers::docker::reached;
use zirbana_drivers::supervisor::{On, changed, contents, digested, placed, shown, timed};
use zirbana_plan::folder::{EngineHome, Own, Subfolder, kept};
use zirbana_plan::{Resources, resolved};
use zirbana_planner::PlannerError;
use zirbana_planner::docker::deadline::Record;
use zirbana_planner::docker::{Label, Project, endpoint};
use zirbana_planner::plan::installed;
use zirbana_planner::supervisor::{Act, Change, File, Status, tend, timer};
use zirbana_planner::tend::filters;

use crate::support::built;
use crate::support::endpoint::guested;

const LABEL: &str = "zirbana-trial-tend";
const WRITER: &str = "zirbana.zirbana-trial-tend.local.writer";

#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error(transparent)]
    Docker(#[from] Error),
    #[error(transparent)]
    Driver(#[from] zirbana_drivers::DriverError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Plan(#[from] PlannerError),
    #[error("Docker holds objects a sweep reads that are not this case's, which `tend` would judge: {0:?}")]
    Foreign(Vec<String>),
}

struct Jobs {
    domain: String,
}

impl Drop for Jobs {
    fn drop(&mut self) {
        let booted = [LABEL, WRITER].map(|label| std::process::Command::new("launchctl").args(["bootout", &format!("{}/{label}", self.domain)]).status());
        assert!(booted.iter().all(Result::is_ok) || std::thread::panicking(), "the case boots out its jobs: {booted:?}");
    }
}

#[tokio::test]
async fn timer_runs_one_sweep_that_removes_what_expired_rotates_a_log_as_it_is_written_and_leaves_the_rest() -> Result<(), Untried> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    fn expiring(deadline: &str) -> Vec<(Label, &str)> { vec![(Label::Project, LABEL), (Label::Lifetime, "expiring"), (Label::Deadline, deadline)] }
    let entries = async |folder: &PathBuf| {
        let (mut read, mut found) = (fs_err::tokio::read_dir(folder).await?, Vec::new());
        while let Some(entry) = read.next_entry().await? {
            found.extend(entry.file_name().to_str().filter(|name| !name.starts_with('.')).map(str::to_owned));
        }
        found.sort();
        io::Result::Ok(found)
    };
    let failed = |what: &str, output: &Output| io::Error::other(format!("{what} ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr)));
    let ran = async |program: &str, arguments: &[&str]| {
        let output = Command::new(program).args(arguments).output().await?;
        output.status.success().ok_or_else(|| failed(program, &output))?;
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let socket = guested().await?;
    let docker = reached(&socket)?;
    let held = async |name: &str| match docker.inspect_container(name, None).await {
        Ok(_) => Ok(true),
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(false),
        Err(error) => Err(error),
    };
    let names = ["expired", "renewed", "ahead", "stable", "probe", "plain", "active"].map(|name| format!("{LABEL}-{name}"));
    let missing = |removal: Result<(), Error>| match removal {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        removal => removal,
    };
    let cleared = async || {
        let forced = Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
        for name in &names {
            missing(docker.remove_container(name, forced.clone()).await)?;
        }
        Ok::<_, Error>(())
    };
    cleared().await?;
    let mut foreign = Vec::new();
    for filter in filters() {
        let containers =
            docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(HashMap::from([("label".to_owned(), vec![filter])])), ..ListContainersOptions::default() })).await?;
        foreign.extend(containers.into_iter().flat_map(|container| container.names.unwrap_or_default()));
    }
    let session = Some(HashMap::from([("label".to_owned(), vec![Label::Session.to_string()])]));
    foreign.extend(docker.list_networks(Some(ListNetworksOptions { filters: session.clone() })).await?.into_iter().filter_map(|network| network.name));
    foreign.extend(docker.list_volumes(Some(ListVolumesOptions { filters: session })).await?.volumes.into_iter().flatten().map(|volume| volume.name));
    if !foreign.is_empty() {
        return Err(Untried::Foreign(foreign));
    }
    let engine = built("zirbana", &["--package", "zirbana-cli"], []).await?;
    let home = tempfile::tempdir()?;
    let path = home.path();
    let timer_log = format!("{}.log", tend(EngineHome::User(path)));
    let (copy, other) = (kept(EngineHome::User(path), Own::Engine { version: VERSION }), kept(EngineHome::User(path), Own::Engine { version: "0.0.1-trial" }));
    let endpoint = endpoint(Os::Macos, EngineHome::User(path));
    let logs = kept(EngineHome::User(path), Own::Log { name: WRITER }).parent().map(PathBuf::from).ok_or_else(|| io::Error::other("a log with no folder"))?;
    for file in [&other, &endpoint, &logs.join("session.log")] {
        fs_err::tokio::create_dir_all(file.parent().ok_or_else(|| io::Error::other("a path with no folder"))?).await?;
    }
    fs_err::tokio::write(&other, b"an engine no job names").await?;
    fs_err::tokio::symlink(&socket, &endpoint).await?;
    for (file, text) in [("session.log", "the session process\n"), ("zirbana.zirbana-trial-tend.local.gone.log", "gone\n"), ("zirbana.zirbana-trial-tend.local.gone.log.2", "gone\n")] {
        fs_err::tokio::write(logs.join(file), text).await?;
    }
    let now = Timestamp::now();
    let (past, ahead) = (now.checked_sub(1.hour())?.to_string(), now.checked_add(1.hour())?.to_string());
    let deadlines = kept(EngineHome::User(path), Own::In(Subfolder::Deadlines));
    fs_err::tokio::create_dir_all(&deadlines).await?;
    fs_err::tokio::write(other.parent().and_then(|version| version.parent()).ok_or_else(|| io::Error::other("a copy with no folder"))?.join(".DS_Store"), b"").await?;
    let snapshots = kept(EngineHome::User(path), Own::In(Subfolder::Snapshots));
    let worktree = |folder: &Path| format!("[core]\n\tbare = false\n\tworktree = {}\n", folder.display());
    let staging = || Some("[core]\n\tbare = true\n".to_owned());
    for (entry, config) in [("walked", Some(worktree(path))), ("moved", Some(worktree(&path.join("moved")))), (".tmpstaged", staging()), (".tmpempty", None), (".tmpbuilding", staging())] {
        fs_err::tokio::create_dir_all(snapshots.join(entry)).await?;
        if let Some(config) = config {
            fs_err::tokio::write(snapshots.join(entry).join("config"), config).await?;
        }
    }
    let stale = SystemTime::try_from(Timestamp::now().checked_sub(1.hour()).map_err(io::Error::other)?).map_err(io::Error::other)?;
    for entry in [".tmpstaged", ".tmpempty"] {
        fs_err::tokio::File::open(snapshots.join(entry)).await?.file().set_modified(stale).await?;
    }
    let active = [expiring(&ahead), vec![(Label::Renew, "activity"), (Label::Time, "1h")]].concat();
    let helper = Project::Helper.to_string();
    let labels = [expiring(&past), expiring(&past), expiring(&ahead), vec![(Label::Lifetime, "stable"), (Label::Deadline, &past)], vec![(Label::Project, helper.as_str())], vec![], active];
    let uid = rustix::process::getuid().as_raw();
    let jobs = Jobs { domain: format!("{}/{uid}", if fs_err::tokio::metadata("/dev/console").await?.uid() == uid { "gui" } else { "user" }) };
    let run = Box::pin(async {
        docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
        let mut ids = Vec::new();
        for (name, pairs) in iter::zip(&names, &labels) {
            let labelled = pairs.iter().map(|(key, value)| (key.to_string(), (*value).to_owned())).collect();
            let body = ContainerCreateBody { image: Some(BASE.to_owned()), cmd: Some(vec!["sleep".to_owned(), "600".to_owned()]), labels: Some(labelled), ..ContainerCreateBody::default() };
            ids.push(docker.create_container(Some(CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() }), body).await?.id);
        }
        let unread = || io::Error::other("Docker gave no ID of a created container");
        let (renewed, renewing) = (ids.get(1).ok_or_else(unread)?.clone(), ids.get(6).ok_or_else(unread)?.clone());
        for file in [kept(EngineHome::User(path), Own::Deadline { id: &renewed }), kept(EngineHome::User(path), Own::Deadline { id: &format!("{LABEL}-gone") })] {
            fs_err::tokio::write(file, serde_json::to_vec(&Record { deadline: now.checked_add(1.hour())?, received: 0 })?).await?;
        }
        fs_err::tokio::write(deadlines.join(".tmpstray"), b"half a record").await?;
        docker.start_container(&names[6], None).await?;
        let files = timer(Os::Macos, EngineHome::User(path))?;
        let install = async || {
            let outdated = digested(On::Here(Os::Macos), engine.as_std_path()).await? != digested(On::Here(Os::Macos), &copy).await?;
            let job = timed(On::Here(Os::Macos), Scope::User, &tend(EngineHome::User(path))).await?;
            Ok::<_, Untried>(installed(EngineHome::User(path), outdated, files.clone(), &contents(On::Here(Os::Macos), files.keys().map(PathBuf::as_path)).await?, job))
        };
        let first = install().await?;
        placed(On::Here(Os::Macos), Scope::User, &(copy.clone(), engine.as_std_path().to_owned())).await?;
        for (file, filed) in &files {
            fs_err::tokio::create_dir_all(file.parent().ok_or_else(|| io::Error::other("a timer with no folder"))?).await?;
            fs_err::tokio::write(file, &filed.bytes).await?;
        }
        let second = install().await?;
        let document = json!({ "schema": VERSION, "backend": "zirbana-trial-tend", "local": { "daemons": [{
            "id": "daemon:writer", "command": ["/bin/sh", "-c", "i=0; while :; do i=$((i+1)); echo $i; sleep 0.02; done"], "logs": { "maxSize": "1KiB" }, "keep": { "start": "manual" }
        }] } });
        let Resources { containers: _, daemons, instances: _ } =
            resolved(&decoded(document.to_string().as_bytes()).map_err(io::Error::other)?, Os::Macos).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
        let daemon = daemons.first().ok_or_else(|| io::Error::other("no daemon resolved"))?;
        let rendered = zirbana_planner::supervisor::files(
            Os::Macos,
            &zirbana_planner::supervisor::prefixed(&Name::try_new("zirbana-trial-tend").map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?),
            daemon,
            path,
        )?;
        changed(On::Here(Os::Macos), path, &Change { name: WRITER.to_owned(), scope: Scope::User, act: Act::Load(rendered), upload: None, ready: None }).await?;
        ran("launchctl", &["kickstart", &format!("{}/{WRITER}", jobs.domain)]).await?;
        let log = kept(EngineHome::User(path), Own::Log { name: WRITER });
        let started = Instant::now();
        while match fs_err::tokio::metadata(&log).await {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => 0,
            metadata => metadata?.len(),
        } <= 1024
            && started.elapsed() < Duration::from_secs(30)
        {
            time::sleep(Duration::from_millis(100)).await;
        }
        let unit = files.values().next().ok_or_else(|| io::Error::other("the timer gave no file"))?;
        let trial = String::from_utf8(unit.bytes.clone()).map_err(io::Error::other)?.replace(&format!("<string>{}</string>", tend(EngineHome::User(path))), &format!("<string>{LABEL}</string>"));
        let job = BTreeMap::from([(kept(EngineHome::User(path), Own::Job { name: LABEL }), File { kind: unit.kind, bytes: trial.into_bytes() })]);
        changed(On::Here(Os::Macos), path, &Change { name: LABEL.to_owned(), scope: Scope::User, act: Act::Load(job), upload: None, ready: None }).await?;
        let kicked = Instant::now();
        ran("launchctl", &["kickstart", &format!("{}/{LABEL}", jobs.domain)]).await?;
        let ended = loop {
            let read = shown(On::Here(Os::Macos), Scope::User, LABEL).await?.status;
            let gone = !held(&names[0]).await?;
            match read {
                Status::Exited { code: _ } | Status::Signalled { signal: _ } if gone || read != (Status::Exited { code: 0 }) => break Some(read),
                Status::Unloaded | Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ } if kicked.elapsed() > Duration::from_secs(60) => break None,
                Status::Unloaded | Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ } => time::sleep(Duration::from_millis(500)).await,
            }
        };
        time::sleep(Duration::from_millis(500)).await;
        ran("launchctl", &["bootout", &format!("{}/{WRITER}", jobs.domain)]).await?;
        let mut left = Vec::new();
        for name in &names {
            left.push(held(name).await?);
        }
        let mut owned = [renewing, renewed];
        owned.sort();
        let swept = (entries(&deadlines).await?, owned);
        let written = [fs_err::tokio::read(log.with_added_extension("1")).await?, fs_err::tokio::read(&log).await?];
        let other = other.parent().ok_or_else(|| io::Error::other("a copy with no folder"))?;
        let crashed = fs_err::tokio::try_exists(snapshots.join(".tmpstaged")).await? || fs_err::tokio::try_exists(snapshots.join(".tmpempty")).await?;
        let staged = (crashed, fs_err::tokio::try_exists(snapshots.join(".tmpbuilding")).await?);
        let repositories = (entries(&snapshots).await?, staged);
        let copies = (digested(On::Here(Os::Macos), engine.as_std_path()).await? == digested(On::Here(Os::Macos), &copy).await?, fs_err::tokio::try_exists(other).await?);
        Ok::<_, Untried>((first, second, ended, left, swept, written, entries(&logs).await?, copies, repositories))
    })
    .await;
    let removed = cleared().await;
    let (first, second, ended, left, (recorded, owned), [rotated, live], kept_logs, (copy_kept, other_kept), (walked, staged)) = run?;
    drop(jobs);
    removed?;
    drop(home);
    assert_eq!((first.differs, second.differs), (true, false), "the plan writes a copy where none is, and none once it holds this engine");
    assert_matches!((&first.timer.act, &second.timer.act), (Act::Load(_), Act::Load(_)), "an unloaded timer is loaded, its files absent or written");
    assert_eq!(ended, Some(Status::Exited { code: 0 }), "the job of the timer's bytes ran `zirbana tend` to a clean exit");
    assert_eq!(left, [false, true, true, true, true, true, true], "expired, renewed by its file, ahead, stable, a fresh probe, no label, active");
    assert_eq!(recorded, owned, "a first sweep records the active container's file by its ID, the renewed one's stays, and the file of no container goes");
    assert!(copy_kept, "the copy the timer's file names stays, holding this engine");
    assert!(!other_kept, "the copy no job names goes");
    assert_eq!(walked, ["walked"], "a snapshot whose `core.worktree` folder exists stays, and one whose folder moved goes");
    assert_eq!(staged, (false, true), "a staging folder with no `core.worktree` or no `config` goes once an hour old, and one staged this run stays");
    assert_eq!(
        kept_logs,
        ["session.log", timer_log.as_str(), "zirbana.zirbana-trial-tend.local.writer.log", "zirbana.zirbana-trial-tend.local.writer.log.1"],
        "the logs of a daemon no file names go, the session's and the timer's own stay, and the writer's log rotated once"
    );
    let numbers = [&rotated, &live].map(|bytes| String::from_utf8_lossy(bytes).lines().map(str::parse::<u64>).collect::<Result<Vec<_>, _>>());
    let [Ok(before), Ok(after)] = numbers else { return Err(io::Error::other(format!("a line that is no number, a byte of a hole among them: {numbers:?}")).into()) };
    let whole = iter::chain(&before, &after).copied().collect::<Vec<_>>();
    assert!(rotated.len() > 1024 && !after.is_empty(), "`.1` holds the log past its limit, {} bytes, and the live file what came after, {} lines", rotated.len(), after.len());
    assert_eq!(whole, (1_u64..).take(whole.len()).collect::<Vec<_>>(), "every line the daemon wrote is found once, in order, across `.1` and the live file");
    Ok(())
}
