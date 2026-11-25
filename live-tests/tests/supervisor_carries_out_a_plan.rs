//! The supervisor driver's half of the daemons slice on launchd: the files and jobs `zirbana_drivers::supervisor::observed` reads, the plan
//! `zirbana_planner::supervisor::planned` gives against them, and each change `zirbana_drivers::supervisor::changed` carries out, until a plan
//! of the same document changes nothing (`docs/DESIGN.md` sections 08.2 and 08.4, decisions 231, 234, 235, 239, 240, 241, 405, and 431).
//!
//! Each case's daemon is of a backend of its own, `zirbana-trial-<case>`, so its label and file are `zirbana.zirbana-trial-<case>.local.<name>`
//! and no case removes another's job, which a plan of its backend would (decision 431). The home every path of a case sits under is a folder of
//! its own, `zirbana-trial-supervisor-...` in the temporary folder, which launchd loads a user's job from as from `~/Library/LaunchAgents`. Each
//! case boots out its job from each user domain and removes that folder on every path out of it.

#![cfg(target_os = "macos")]

use core::assert_matches;
use core::time::Duration;
use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{io, thread};

use serde_json::json;
use tempfile::TempDir;
use zirbana_document::{Daemon, Scope, decoded};
use zirbana_drivers::supervisor::{changed, observed, observed_status};
use zirbana_planner::supervisor::{Act, Change, Status, files, planned, prefixed};
use zirbana_resolver::{Keep, Resources, resolved};
use zirbana_types::{Name, Os};

/// A case's home and the label of its job, booted out of each user domain when it drops, before the folder goes.
struct Home {
    folder: TempDir,
    label: &'static str,
}

impl Drop for Home {
    fn drop(&mut self) {
        // `bootout` of a job that is not loaded exits 3 or 113, so any exit stands, and a run that fails to start is a fault of the case.
        let uid = rustix::process::getuid().as_raw();
        let booted = ["gui", "user"].map(|domain| Command::new("launchctl").args(["bootout", &format!("{domain}/{uid}/{}", self.label)]).status()).into_iter().collect::<io::Result<Vec<_>>>();
        assert!(booted.is_ok() || thread::panicking(), "the case boots out {}: {booted:?}", self.label);
    }
}

/// A home of a case's own, for the job of this label.
fn home(label: &'static str) -> io::Result<Home> { Ok(Home { folder: tempfile::Builder::new().prefix("zirbana-trial-supervisor-").tempdir()?, label }) }

/// The daemons of a document of a backend in `local`, as `resolved` gives them on a Mac.
fn daemons(backend: &str, rows: &serde_json::Value) -> io::Result<Vec<Daemon<Keep, Scope>>> {
    let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "local": { "daemons": rows } });
    let Resources { containers: _, daemons, instances: _ } =
        resolved(&decoded(document.to_string().as_bytes()).map_err(io::Error::other)?, Os::Macos).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    Ok(daemons)
}

/// The one daemon these rows of a backend resolve to, and the property list `files` renders of it under a home, by its path.
fn one(home: &Path, backend: &str, rows: &serde_json::Value) -> io::Result<(PathBuf, BTreeMap<PathBuf, Vec<u8>>)> {
    let [daemon] = <[_; 1]>::try_from(daemons(backend, rows)?).map_err(|daemons| io::Error::other(format!("one daemon resolved, where {} were", daemons.len())))?;
    let rendered = files(Os::Macos, &prefixed(&Name::try_new(backend).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?), &daemon, home)?;
    Ok((rendered.keys().next().cloned().ok_or(io::ErrorKind::NotFound)?, rendered))
}

/// Observes the host, plans the daemons of these rows of a backend against it, and carries out each change, returning the plan.
async fn applied(home: &Path, backend: &str, rows: &serde_json::Value) -> io::Result<Vec<Change>> {
    let (named, environment, wanted) = (Name::try_new(backend).map_err(io::Error::other)?, Name::try_new("local").map_err(io::Error::other)?, daemons(backend, rows)?);
    let (held, loaded) = observed(Os::Macos, home, &named, &environment, &wanted).await.map_err(io::Error::other)?;
    let plan = planned(Os::Macos, &prefixed(&named, &environment), home, &wanted, &held, &loaded)?;
    for change in &plan {
        changed(Os::Macos, home, change).await.map_err(io::Error::other)?;
    }
    Ok(plan)
}

/// The first status of the job that `holds` accepts, read once a second for at most ten seconds, or a failure naming the last one read.
async fn awaited(label: &str, holds: impl Fn(&Status) -> bool) -> io::Result<Status> {
    for _ in 0..10 {
        let status = observed_status(Os::Macos, Scope::User, label).await.map_err(io::Error::other)?;
        if holds(&status) {
            return Ok(status);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let last = observed_status(Os::Macos, Scope::User, label).await.map_err(io::Error::other)?;
    if holds(&last) { Ok(last) } else { Err(io::Error::new(io::ErrorKind::TimedOut, format!("{label} reached no awaited status in ten seconds, last {last:?}"))) }
}

/// The user's domain as the driver takes it: `gui/<uid>` where the user owns `/dev/console`, and `user/<uid>` otherwise (decision 231).
async fn domain() -> io::Result<String> {
    let uid = rustix::process::getuid().as_raw();
    Ok(format!("{}/{uid}", if fs_err::tokio::metadata("/dev/console").await?.uid() == uid { "gui" } else { "user" }))
}

/// The line of a label's entry in launchd's database of overrides, as `launchctl print-disabled` of the user's domain prints it, if any.
async fn overridden(label: &str) -> io::Result<Option<String>> {
    let printed = tokio::process::Command::new("launchctl").arg("print-disabled").arg(domain().await?).output().await?;
    Ok(String::from_utf8_lossy(&printed.stdout).lines().find(|line| line.contains(&format!("\"{label}\""))).map(str::to_owned))
}

/// A user's change of a job of this label.
fn change(label: &str, act: Act) -> Change { Change { name: label.to_owned(), scope: Scope::User, act, upload: None } }

/// A login daemon's list sits in the user's agents and loads with no entry of launchd's database of overrides, since its label was never disabled
/// (section 08.2 row 01, open row [161]).
#[tokio::test]
async fn a_daemon_is_loaded_left_reloaded_after_a_hand_edit_and_removed_with_its_row() -> io::Result<()> {
    // A label no earlier run left in launchd's database of overrides, where each run before open row [161] closed left an `enabled` entry.
    const BACKEND: &str = "zirbana-trial-supervisor-login";
    const LABEL: &str = "zirbana.zirbana-trial-supervisor-login.local.sleeper";
    let home = home(LABEL)?;
    let path = home.folder.path();
    let rows = json!([{ "id": "daemon:sleeper", "command": ["/bin/sleep", "600"] }]);
    let (file, files) = one(path, BACKEND, &rows)?;
    assert_eq!(file, path.join(format!("Library/LaunchAgents/{LABEL}.plist")), "DESIGN 08.3[03]: a login daemon's list sits in the user's agents");
    assert_eq!(overridden(LABEL).await?, None, "the case's label holds no entry of launchd's database of overrides before it runs");

    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Load(files.clone()))], "a first plan loads the job");
    let running = awaited(LABEL, |status| matches!(status, Status::Running { pid: _ })).await?;
    assert_eq!(fs_err::tokio::metadata(&file).await?.permissions().mode() & 0o777, 0o600, "decision 239: the property list is written at mode 0600");
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Unchanged)], "a second plan of the same document changes nothing");

    fs_err::tokio::write(&file, b"<edited by hand>").await?;
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Reload(files.clone()))], "decision 235: a hand edit is seen by its bytes and reloaded");
    let reloaded = awaited(LABEL, |status| matches!(status, Status::Running { pid: _ }) && *status != running).await?;
    assert_ne!(reloaded, running, "the reloaded job runs as a process of its own");
    assert_eq!(fs_err::tokio::read(&file).await?, files.get(&file).cloned().unwrap_or_default(), "the reload wrote the wanted bytes back");
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Unchanged)], "the reloaded job is as wanted");
    assert_eq!(overridden(LABEL).await?, None, "open row [161]: neither the load nor the reload of a label never disabled writes an entry of the database");

    let removal = change(LABEL, Act::Remove(files.keys().cloned().collect()));
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![removal], "decision 240: a job no row wants is removed with its file");
    assert_eq!(awaited(LABEL, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed job is unloaded");
    assert!(!fs_err::tokio::try_exists(&file).await?, "the removed job's file is gone");
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

/// A manual daemon's list sits in the engine's `daemons` folder, which no domain loads at login, and is written unloaded; a person's start of it
/// is reloaded under new bytes by `bootstrap` alone; and neither leaves an entry in launchd's database of overrides (decision 405, section 08.2
/// row 01).
#[tokio::test]
async fn a_manual_daemon_is_written_unloaded_reloaded_once_started_by_hand_and_removed_with_its_row() -> io::Result<()> {
    // A label no earlier run left in launchd's database of overrides, where a `disabled` entry refuses a person's `bootstrap` with exit 5.
    const BACKEND: &str = "zirbana-trial-supervisor-by-hand";
    const LABEL: &str = "zirbana.zirbana-trial-supervisor-by-hand.local.idler";
    let home = home(LABEL)?;
    let path = home.folder.path();
    let rows = json!([{ "id": "daemon:idler", "command": ["/bin/sleep", "600"], "keep": { "start": "manual" } }]);
    let (file, files) = one(path, BACKEND, &rows)?;
    assert_eq!(file, path.join(format!(".zirbana/daemons/{LABEL}.plist")), "DESIGN 08.2[01]: a manual daemon's list sits where no domain loads it");
    let domain = domain().await?;
    assert_eq!(overridden(LABEL).await?, None, "the case's label holds no entry of launchd's database of overrides before it runs");

    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Write(files.clone()))], "a manual daemon is written");
    assert_eq!(observed_status(Os::Macos, Scope::User, LABEL).await.map_err(io::Error::other)?, Status::Unloaded, "and its job is not loaded");
    assert_eq!(
        (fs_err::tokio::read(&file).await?, fs_err::tokio::metadata(&file).await?.permissions().mode() & 0o777),
        (files.get(&file).cloned().unwrap_or_default(), 0o600),
        "its bytes at mode 0600"
    );
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Unchanged)], "a second plan changes nothing");

    let started = tokio::process::Command::new("launchctl").arg("bootstrap").arg(&domain).arg(&file).status().await?;
    assert!(started.success(), "a person starts the manual job from its list: {started}");
    let running = awaited(LABEL, |status| matches!(status, Status::Running { pid: _ })).await?;
    fs_err::tokio::write(&file, b"<edited by hand>").await?;
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Reload(files.clone()))], "decision 405: a started manual job is reloaded");
    let reloaded = awaited(LABEL, |status| matches!(status, Status::Running { pid: _ }) && *status != running).await?;
    assert_ne!(reloaded, running, "the reloaded manual job runs as a process of its own");
    assert_eq!(overridden(LABEL).await?, None, "decision 405: neither the write nor the reload enables or disables the manual job");

    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![change(LABEL, Act::Remove(files.keys().cloned().collect()))], "its row's removal removes its file");
    assert_eq!(awaited(LABEL, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed manual job is unloaded");
    assert!(!fs_err::tokio::try_exists(&file).await?, "the removed manual job's file is gone");
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

/// A job a person left running with its list deleted is listed by launchd, and a plan whose rows want none boots it out (decision 431).
#[tokio::test]
async fn a_running_job_whose_list_a_person_deleted_is_booted_out_by_a_plan_that_wants_none() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-supervisor-orphan";
    const LABEL: &str = "zirbana.zirbana-trial-supervisor-orphan.local.stray";
    let home = home(LABEL)?;
    let path = home.folder.path();
    let rows = json!([{ "id": "daemon:stray", "command": ["/bin/sleep", "600"] }]);
    let (file, files) = one(path, BACKEND, &rows)?;
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Load(files))], "a first plan loads the job");
    assert_matches!(awaited(LABEL, |status| matches!(status, Status::Running { pid: _ })).await?, Status::Running { pid: _ }, "the loaded job runs");
    fs_err::tokio::remove_file(&file).await?;
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![change(LABEL, Act::Remove([].into()))], "decision 431: a listed job no file holds is removed");
    assert_eq!(awaited(LABEL, |status| *status == Status::Unloaded).await?, Status::Unloaded, "decision 431: the removal boots out its job");
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

/// A daemon whose binary is uploaded runs its copy in the engine's `daemons` folder, written at mode 0755 from the source `file(...)` names,
/// which a change of the source reloads and a removal of its row removes with its folder (decision 241).
#[tokio::test]
async fn an_uploaded_binary_is_copied_reloaded_when_its_source_changes_and_removed_with_its_row() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-supervisor-upload";
    const LABEL: &str = "zirbana.zirbana-trial-supervisor-upload.local.napper";
    let home = home(LABEL)?;
    let path = home.folder.path();
    let source = path.join("bin/napper");
    fs_err::tokio::create_dir_all(path.join("bin")).await?;
    fs_err::tokio::write(&source, b"#!/bin/sh\nexec /bin/sleep 600\n").await?;
    fs_err::tokio::set_permissions(&source, std::fs::Permissions::from_mode(0o755)).await?;
    let rows = json!([{ "id": "daemon:napper", "command": ["napper"], "binary": { "file": source } }]);
    let (_, files) = one(path, BACKEND, &rows)?;
    let (folder, copy) = (path.join(format!(".zirbana/daemons/{LABEL}")), path.join(format!(".zirbana/daemons/{LABEL}/napper")));
    let uploaded = |act| Change { name: LABEL.to_owned(), scope: Scope::User, act, upload: Some((copy.clone(), source.clone())) };

    assert_eq!(applied(path, BACKEND, &rows).await?, vec![uploaded(Act::Load(files.clone()))], "a first plan loads the job with its upload");
    let running = awaited(LABEL, |status| matches!(status, Status::Running { pid: _ })).await?;
    assert_eq!(
        (fs_err::tokio::read(&copy).await?, fs_err::tokio::metadata(&copy).await?.permissions().mode() & 0o777),
        (b"#!/bin/sh\nexec /bin/sleep 600\n".to_vec(), 0o755),
        "decision 241: the copy holds the source's bytes at mode 0755"
    );
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Unchanged)], "a copy that holds its source's bytes changes nothing");

    fs_err::tokio::write(&source, b"#!/bin/sh\n# the next release\nexec /bin/sleep 600\n").await?;
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![uploaded(Act::Reload(files.clone()))], "a changed source reloads the job with its upload");
    let reloaded = awaited(LABEL, |status| matches!(status, Status::Running { pid: _ }) && *status != running).await?;
    assert_ne!(reloaded, running, "the reloaded job runs the new copy as a process of its own");
    assert_eq!(fs_err::tokio::read(&copy).await?, b"#!/bin/sh\n# the next release\nexec /bin/sleep 600\n".to_vec(), "the copy holds the new source's bytes");

    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![change(LABEL, Act::Remove(files.keys().cloned().collect()))], "its row's removal removes its job");
    assert_eq!(awaited(LABEL, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed job is unloaded");
    assert!(!fs_err::tokio::try_exists(&folder).await?, "decision 241: the removal takes its folder of uploads with it");
    Ok(())
}
