//! One sweep of `zirbana tend` on real Docker, run by the property list `zirbana_planner::supervisor::timer` gives, loaded under launchd and
//! started at once (`docs/DESIGN.md` sections 08.5 and 11, decisions 226, 241, 250 to 252, and 432).
//!
//! The case makes six containers named `zirbana-trial-tend-...`: an expiring one past its label's deadline, which goes, and an expiring one past
//! its label but renewed by its deadline file, an expiring one whose label is ahead, a stable one with a past deadline label, a probe helper made
//! now, and one with no label, which stay. Under a home of its own it holds two own copies, the engine at its version, which the timer's file
//! names and which stays, and one of another version, which goes.
//!
//! The timer's bytes are loaded as the job `zirbana-trial-tend` with `--home` naming the case's home, so no file of the owner's home is read, from
//! that home's `Library/LaunchAgents`, beside the timer's own file, which stays unloaded and names the copy. `launchctl kickstart` starts the job
//! in place of the next quarter hour. The job is booted out and every container removed on every path out. A sweep reads every object of every
//! project on this Docker, so the case runs only where Docker holds no object a sweep reads but its own.

#![cfg(target_os = "macos")]

use core::iter;
use core::time::Duration;
use std::collections::HashMap;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::PathBuf;
use std::process::Output;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions};
use cargo_metadata::Message;
use futures::TryStreamExt as _;
use jiff::{Timestamp, ToSpan as _};
use tokio::process::Command;
use tokio::time::{self, Instant};
use zirbana_document::Scope;
use zirbana_drivers::docker::reached;
use zirbana_planner::access::endpoint;
use zirbana_planner::deadline::Record;
use zirbana_planner::docker::{DEADLINE, LIFETIME, PROBE, PROJECT, RENEW, SESSION, TIME};
use zirbana_planner::supervisor::{Own, ParseStatusError, Status, kept, status, timer};
use zirbana_planner::tend::listed;
use zirbana_resolver::Os;
use zirbana_types::Lifetime;

/// The label of the job the case loads.
const LABEL: &str = "zirbana-trial-tend";

/// What the case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error(transparent)]
    Docker(#[from] Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error("Docker holds objects a sweep reads that are not this case's, which `tend` would judge: {0:?}")]
    Foreign(Vec<String>),
}

/// The job's domain, booted out of it when this drops: `gui/<uid>` where the user owns the console, as the supervisor driver loads a user's job.
struct Job {
    domain: String,
}

impl Drop for Job {
    fn drop(&mut self) {
        // `bootout` of a job that is not loaded exits 3 or 113, so any exit stands, and a run that fails to start is a fault of the case.
        let booted = std::process::Command::new("launchctl").args(["bootout", &format!("{}/{LABEL}", self.domain)]).status();
        assert!(booted.is_ok() || std::thread::panicking(), "the case boots out {LABEL}: {booted:?}");
    }
}

#[tokio::test]
async fn timer_runs_one_sweep_that_removes_what_expired_and_unnamed_copies_and_leaves_the_rest() -> Result<(), Untried> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    /// An image pinned by digest.
    const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    /// The labels of an expiring container of the case's project whose label holds this deadline.
    fn expiring(deadline: &str) -> Vec<(&str, &str)> { vec![(PROJECT, LABEL), (LIFETIME, Lifetime::EXPIRING), (DEADLINE, deadline)] }
    // A failure naming what ran and what it wrote to its error stream.
    let failed = |what: &str, output: &Output| io::Error::other(format!("{what} ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr)));
    // Runs a program and fails where it exits other than 0, returning what it printed.
    let ran = async |program: &str, arguments: &[&str]| {
        let output = Command::new(program).args(arguments).output().await?;
        output.status.success().ok_or_else(|| failed(program, &output))?;
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let host = ran("docker", &["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).await?;
    let socket = PathBuf::from(host.trim_end().strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?);
    let docker = reached(&socket)?;
    // Whether Docker holds a container of this name.
    let held = async |name: &str| match docker.inspect_container(name, None).await {
        Ok(_) => Ok(true),
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(false),
        Err(error) => Err(error),
    };
    let names = ["expired", "renewed", "ahead", "stable", "probe", "plain", "active"].map(|name| format!("{LABEL}-{name}"));
    // Removes each container of the case, gone already where Docker answers 404.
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
    // Every object a sweep reads by its labels, by name, past this case's own.
    let mut foreign = Vec::new();
    for filter in listed() {
        let containers =
            docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(HashMap::from([("label".to_owned(), vec![filter])])), ..ListContainersOptions::default() })).await?;
        foreign.extend(containers.into_iter().flat_map(|container| container.names.unwrap_or_default()));
    }
    let session = Some(HashMap::from([("label".to_owned(), vec![SESSION.to_owned()])]));
    foreign.extend(docker.list_networks(Some(ListNetworksOptions { filters: session.clone() })).await?.into_iter().filter_map(|network| network.name));
    foreign.extend(docker.list_volumes(Some(ListVolumesOptions { filters: session })).await?.volumes.into_iter().flatten().map(|volume| volume.name));
    if !foreign.is_empty() {
        return Err(Untried::Foreign(foreign));
    }
    // The engine as Cargo builds it, copied to its own copy's path under a home of the case's own.
    let cargo =
        Command::new(env!("CARGO")).args(["build", "--package", "zirbana-cli", "--message-format", "json-render-diagnostics"]).current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/..")).output().await?;
    cargo.status.success().ok_or_else(|| failed("cargo build of the engine", &cargo))?;
    let built = Message::parse_stream(cargo.stdout.as_slice()).map(|message| {
        message.map(|message| match message {
            Message::CompilerArtifact(artifact) if artifact.target.name == "zirbana" => artifact.executable,
            _ => None,
        })
    });
    let engine = built.collect::<io::Result<Vec<_>>>()?.into_iter().flatten().next_back().ok_or_else(|| io::Error::other("cargo named no engine it built"))?;
    // A home in the system's temporary folder with a short name, since the engine's endpoint under it is a socket path of at most 104 bytes.
    let home = tempfile::tempdir()?;
    let path = home.path();
    let (copy, other) = (kept(Scope::User, path, Own::Engine { version: VERSION }), kept(Scope::User, path, Own::Engine { version: "0.0.1-trial" }));
    let endpoint = endpoint(Os::Macos, &kept(Scope::User, path, Own::Folder));
    for file in [&copy, &other, &endpoint] {
        fs_err::tokio::create_dir_all(file.parent().ok_or_else(|| io::Error::other("a path with no folder"))?).await?;
    }
    fs_err::tokio::copy(&engine, &copy).await?;
    fs_err::tokio::write(&other, b"an engine no job names").await?;
    fs_err::tokio::symlink(&socket, &endpoint).await?;
    let now = Timestamp::now();
    let (past, ahead) = (now.checked_sub(1.hour())?.to_string(), now.checked_add(1.hour())?.to_string());
    let renewed = kept(Scope::User, path, Own::Deadline { name: &names[1] });
    fs_err::tokio::create_dir_all(renewed.parent().ok_or_else(|| io::Error::other("a deadline with no folder"))?).await?;
    fs_err::tokio::write(&renewed, serde_json::to_vec(&Record { deadline: now.checked_add(1.hour())?, received: 0 })?).await?;
    // What a crashed write by rename leaves, and a folder's own file, which a sweep reads past.
    fs_err::tokio::write(renewed.with_file_name(".tmpstray"), b"half a record").await?;
    fs_err::tokio::write(copy.parent().and_then(|version| version.parent()).ok_or_else(|| io::Error::other("a copy with no folder"))?.join(".DS_Store"), b"").await?;
    // A container traffic renews, ahead of its deadline, whose first sweep records its deadline in a file (decision 228).
    let active = [expiring(&ahead), vec![(RENEW, "activity"), (TIME, "1h")]].concat();
    let labels = [expiring(&past), expiring(&past), expiring(&ahead), vec![(LIFETIME, "stable"), (DEADLINE, &past)], vec![(PROJECT, PROBE)], vec![], active];
    let run = Box::pin(async {
        docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
        for (name, pairs) in iter::zip(&names, &labels) {
            let labelled = pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
            let body = ContainerCreateBody { image: Some(BASE.to_owned()), cmd: Some(vec!["sleep".to_owned(), "600".to_owned()]), labels: Some(labelled), ..ContainerCreateBody::default() };
            docker.create_container(Some(CreateContainerOptions { name: Some(name.clone()), ..CreateContainerOptions::default() }), body).await?;
        }
        // Traffic is read of a running container's networks.
        docker.start_container(&names[6], None).await?;
        // The timer's own file names the copy, and the job loaded from its bytes reads the case's home.
        let files = timer(Os::Macos, Scope::User, path, VERSION)?;
        let (file, bytes) = files.iter().next().ok_or_else(|| io::Error::other("the timer gave no file"))?;
        fs_err::tokio::create_dir_all(file.parent().ok_or_else(|| io::Error::other("a timer with no folder"))?).await?;
        fs_err::tokio::write(file, bytes).await?;
        let trial = String::from_utf8(bytes.clone())
            .map_err(io::Error::other)?
            .replace("<string>zirbana.tend</string>", &format!("<string>{LABEL}</string>"))
            .replace("<string>tend</string>", &format!("<string>tend</string>\n\t\t<string>--home</string>\n\t\t<string>{}</string>", path.display()));
        let job = file.with_file_name(format!("{LABEL}.plist"));
        fs_err::tokio::write(&job, trial).await?;
        let uid = rustix::process::getuid().as_raw();
        let console = fs_err::tokio::metadata("/dev/console").await?.uid();
        let domain = Job { domain: format!("{}/{uid}", if console == uid { "gui" } else { "user" }) };
        ran("launchctl", &["bootstrap", &domain.domain, &job.display().to_string()]).await?;
        let started = Instant::now();
        ran("launchctl", &["kickstart", &format!("{}/{LABEL}", domain.domain)]).await?;
        // The run has ended once its job holds no process and either the expired container is gone or the run failed, read each half second for a
        // minute.
        let ended = loop {
            let listing = Command::new("launchctl").args(["list", LABEL]).output().await?;
            let read = status(Os::Macos, LABEL, listing.status.code().unwrap_or(-1), &String::from_utf8_lossy(&listing.stdout));
            let gone = !held(&names[0]).await?;
            match read {
                Ok(read @ (Status::Exited { .. } | Status::Signalled { .. })) if gone || read != (Status::Exited { code: 0 }) => break Some(read),
                // A job loaded and never run prints neither key, which reads as no status.
                Ok(Status::Unloaded | Status::Running { .. } | Status::Exited { .. } | Status::Signalled { .. }) | Err(ParseStatusError { .. }) if started.elapsed() > Duration::from_secs(60) =>
                    break None,
                Ok(Status::Unloaded | Status::Running { .. } | Status::Exited { .. } | Status::Signalled { .. }) | Err(ParseStatusError { .. }) => time::sleep(Duration::from_millis(500)).await,
            }
        };
        let mut left = Vec::new();
        for name in &names {
            left.push(held(name).await?);
        }
        let recorded = fs_err::tokio::try_exists(kept(Scope::User, path, Own::Deadline { name: &names[6] })).await?;
        let other = other.parent().ok_or_else(|| io::Error::other("a copy with no folder"))?;
        Ok::<_, Untried>((ended, left, recorded, fs_err::tokio::try_exists(&copy).await?, fs_err::tokio::try_exists(other).await?, domain))
    })
    .await;
    let removed = cleared().await;
    let (ended, left, recorded, copy_kept, other_kept, job) = run?;
    drop(job);
    removed?;
    drop(home);
    assert_eq!(ended, Some(Status::Exited { code: 0 }), "DESIGN 08.5: the job of the timer's bytes ran `zirbana tend` to a clean exit");
    assert_eq!(left, [false, true, true, true, true, true, true], "DESIGN [252], 11, [226]: expired, renewed by its file, ahead, stable, a fresh probe, no label, active");
    assert!(recorded, "DESIGN [228]: a first sweep records the deadline of a container traffic renews");
    assert!(copy_kept, "DESIGN [241]: the copy the timer's file names stays");
    assert!(!other_kept, "DESIGN [241]: the copy no job names goes");
    Ok(())
}
