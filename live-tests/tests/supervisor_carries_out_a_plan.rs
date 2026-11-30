#![cfg(target_os = "macos")]

use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{io, thread};

use serde_json::json;
use tempfile::TempDir;
use zirbana_document::{Name, Os, Scope, Subject};
use zirbana_drivers::supervisor::{On, changed, observed, shown};
use zirbana_planner::supervisor::{Act, Change, File, Status, files, planned, prefixed};

use crate::support::{daemon, daemons, settled};

struct Home {
    folder: TempDir,
    label: &'static str,
}

impl Drop for Home {
    fn drop(&mut self) {
        let uid = rustix::process::getuid().as_raw();
        let booted = ["gui", "user"].map(|domain| Command::new("launchctl").args(["bootout", &format!("{domain}/{uid}/{}", self.label)]).status()).into_iter().collect::<io::Result<Vec<_>>>();
        assert!(booted.is_ok() || thread::panicking(), "the case boots out {}: {booted:?}", self.label);
    }
}

fn home(label: &'static str) -> io::Result<Home> { Ok(Home { folder: tempfile::Builder::new().prefix("zirbana-trial-supervisor-").tempdir()?, label }) }

fn one(home: &Path, backend: &str, rows: &serde_json::Value) -> io::Result<(PathBuf, BTreeMap<PathBuf, File>)> {
    let rendered = files(Os::Macos, &prefixed(&Name::try_new(backend).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?), &daemon(Os::Macos, backend, rows)?, home)
        .map_err(io::Error::other)?;
    Ok((rendered.keys().next().cloned().ok_or(io::ErrorKind::NotFound)?, rendered))
}

async fn applied(home: &Path, backend: &str, rows: &serde_json::Value) -> io::Result<Vec<Change>> {
    let (named, environment, wanted) = (Name::try_new(backend).map_err(io::Error::other)?, Name::try_new("local").map_err(io::Error::other)?, daemons(Os::Macos, backend, rows)?);
    let observation = observed(On::Here(Os::Macos), home, &named, &environment, &wanted, NonZero::<usize>::MIN).await;
    let observation = observation.map_err(|failed| io::Error::other(format!("{failed:?}")))?;
    let stages = planned(Os::Macos, &prefixed(&named, &environment), home, &wanted, &observation, &Subject::Local);
    let plan = stages.map_err(|failed| io::Error::other(format!("{failed:?}")))?.into_iter().flatten().collect::<Vec<_>>();
    for change in &plan {
        changed(On::Here(Os::Macos), home, change).await.map_err(io::Error::other)?;
    }
    Ok(plan)
}

async fn domain() -> io::Result<String> {
    let uid = rustix::process::getuid().as_raw();
    Ok(format!("{}/{uid}", if fs_err::tokio::metadata("/dev/console").await?.uid() == uid { "gui" } else { "user" }))
}

async fn overridden(label: &str) -> io::Result<Option<String>> {
    let printed = tokio::process::Command::new("launchctl").arg("print-disabled").arg(domain().await?).output().await?;
    Ok(String::from_utf8_lossy(&printed.stdout).lines().find(|line| line.contains(&format!("\"{label}\""))).map(str::to_owned))
}

const STOP: Duration = Duration::from_secs(11);

fn reloaded(files: &BTreeMap<PathBuf, File>) -> Act { Act::Reload { files: files.clone(), within: STOP } }

fn removed(files: &BTreeMap<PathBuf, File>) -> Act { Act::Remove { paths: files.keys().cloned().collect(), within: STOP } }

fn change(label: &str, act: Act) -> Change { Change { name: label.to_owned(), scope: Scope::User, act, upload: None, ready: None } }

#[tokio::test]
async fn a_daemon_is_loaded_left_reloaded_after_a_hand_edit_and_removed_with_its_row() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-supervisor-login";
    const LABEL: &str = "zirbana.zirbana-trial-supervisor-login.local.sleeper";
    let home = home(LABEL)?;
    let path = home.folder.path();
    let rows = json!([{ "id": "daemon:sleeper", "command": ["/bin/sleep", "600"] }]);
    let (file, files) = one(path, BACKEND, &rows)?;
    assert_eq!(file, path.join(format!("Library/LaunchAgents/{LABEL}.plist")), "a login daemon's list sits in the user's agents");
    assert_eq!(overridden(LABEL).await?, None, "the case's label holds no entry of launchd's database of overrides before it runs");

    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Load(files.clone()))], "a first plan loads the job");
    let running = settled(Os::Macos, Scope::User, LABEL, |status| matches!(status, Status::Running { pid: _ })).await?;
    assert_eq!(fs_err::tokio::metadata(&file).await?.permissions().mode() & 0o777, 0o600, "the property list is written at mode 0600");
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Unchanged)], "a second plan of the same document changes nothing");

    fs_err::tokio::write(&file, b"<edited by hand>").await?;
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, reloaded(&files))], "a hand edit is seen by its bytes and reloaded");
    let reloaded = settled(Os::Macos, Scope::User, LABEL, |status| matches!(status, Status::Running { pid: _ }) && *status != running).await?;
    assert_ne!(reloaded, running, "the reloaded job runs as a process of its own");
    assert_eq!(Some(fs_err::tokio::read(&file).await?), files.get(&file).map(|held| held.bytes.clone()), "the reload wrote the wanted bytes back");
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Unchanged)], "the reloaded job is as wanted");
    assert_eq!(overridden(LABEL).await?, None, "neither the load nor the reload of a label never disabled writes an entry of the database");

    let removal = change(LABEL, removed(&files));
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![removal], "a job no row wants is removed with its file");
    assert_eq!(settled(Os::Macos, Scope::User, LABEL, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed job is unloaded");
    assert!(!fs_err::tokio::try_exists(&file).await?, "the removed job's file is gone");
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

#[tokio::test]
async fn a_manual_daemon_is_written_unloaded_reloaded_once_started_by_hand_and_removed_with_its_row() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-supervisor-by-hand";
    const LABEL: &str = "zirbana.zirbana-trial-supervisor-by-hand.local.idler";
    let home = home(LABEL)?;
    let path = home.folder.path();
    let rows = json!([{ "id": "daemon:idler", "command": ["/bin/sleep", "600"], "keep": { "start": "manual" } }]);
    let (file, files) = one(path, BACKEND, &rows)?;
    assert_eq!(file, path.join(format!(".zirbana/daemons/{LABEL}.plist")), "a manual daemon's list sits where no domain loads it");
    let domain = domain().await?;
    assert_eq!(overridden(LABEL).await?, None, "the case's label holds no entry of launchd's database of overrides before it runs");

    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Write(files.clone()))], "a manual daemon is written");
    assert_eq!(shown(On::Here(Os::Macos), Scope::User, LABEL).await.map_err(io::Error::other)?.status, Status::Unloaded, "and its job is not loaded");
    assert_eq!(
        (Some(fs_err::tokio::read(&file).await?), fs_err::tokio::metadata(&file).await?.permissions().mode() & 0o777),
        (files.get(&file).map(|held| held.bytes.clone()), 0o600),
        "its bytes at mode 0600"
    );
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Unchanged)], "a second plan changes nothing");

    let started = tokio::process::Command::new("launchctl").arg("bootstrap").arg(&domain).arg(&file).status().await?;
    assert!(started.success(), "a person starts the manual job from its list: {started}");
    let running = settled(Os::Macos, Scope::User, LABEL, |status| matches!(status, Status::Running { pid: _ })).await?;
    fs_err::tokio::write(&file, b"<edited by hand>").await?;
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, reloaded(&files))], "a started manual job is reloaded");
    let reloaded = settled(Os::Macos, Scope::User, LABEL, |status| matches!(status, Status::Running { pid: _ }) && *status != running).await?;
    assert_ne!(reloaded, running, "the reloaded manual job runs as a process of its own");
    assert_eq!(overridden(LABEL).await?, None, "neither the write nor the reload enables or disables the manual job");

    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![change(LABEL, removed(&files))], "its row's removal removes its file");
    assert_eq!(settled(Os::Macos, Scope::User, LABEL, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed manual job is unloaded");
    assert!(!fs_err::tokio::try_exists(&file).await?, "the removed manual job's file is gone");
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

#[tokio::test]
async fn a_running_job_whose_list_a_person_deleted_is_booted_out_by_a_plan_that_wants_none() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-supervisor-orphan";
    const LABEL: &str = "zirbana.zirbana-trial-supervisor-orphan.local.stray";
    let home = home(LABEL)?;
    let path = home.folder.path();
    let rows = json!([{ "id": "daemon:stray", "command": ["/bin/sleep", "600"] }]);
    let (file, files) = one(path, BACKEND, &rows)?;
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Load(files))], "a first plan loads the job");
    assert_matches!(settled(Os::Macos, Scope::User, LABEL, |status| matches!(status, Status::Running { pid: _ })).await?, Status::Running { pid: _ }, "the loaded job runs");
    fs_err::tokio::remove_file(&file).await?;
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![change(LABEL, Act::Remove { paths: [].into(), within: STOP })], "a listed job no file holds is removed");
    assert_eq!(settled(Os::Macos, Scope::User, LABEL, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removal boots out its job");
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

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
    let uploaded = |act| Change { name: LABEL.to_owned(), scope: Scope::User, act, upload: Some((copy.clone(), source.clone())), ready: None };

    assert_eq!(applied(path, BACKEND, &rows).await?, vec![uploaded(Act::Load(files.clone()))], "a first plan loads the job with its upload");
    let running = settled(Os::Macos, Scope::User, LABEL, |status| matches!(status, Status::Running { pid: _ })).await?;
    assert_eq!(
        (fs_err::tokio::read(&copy).await?, fs_err::tokio::metadata(&copy).await?.permissions().mode() & 0o777),
        (b"#!/bin/sh\nexec /bin/sleep 600\n".to_vec(), 0o755),
        "the copy holds the source's bytes at mode 0755"
    );
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![change(LABEL, Act::Unchanged)], "a copy that holds its source's bytes changes nothing");

    fs_err::tokio::write(&source, b"#!/bin/sh\n# the next release\nexec /bin/sleep 600\n").await?;
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![uploaded(reloaded(&files))], "a changed source reloads the job with its upload");
    let rerun = settled(Os::Macos, Scope::User, LABEL, |status| matches!(status, Status::Running { pid: _ }) && *status != running).await?;
    assert_ne!(rerun, running, "the reloaded job runs the new copy as a process of its own");
    assert_eq!(fs_err::tokio::read(&copy).await?, b"#!/bin/sh\n# the next release\nexec /bin/sleep 600\n".to_vec(), "the copy holds the new source's bytes");

    let present = json!([{ "id": "daemon:napper", "command": ["/bin/sleep", "600"] }]);
    let (_, moved) = one(path, BACKEND, &present)?;
    assert_eq!(applied(path, BACKEND, &present).await?, vec![change(LABEL, reloaded(&moved))], "a row moved to a present program reloads its job");
    assert!(!fs_err::tokio::try_exists(&folder).await?, "the reload takes the folder of a copy no row uploads");

    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![change(LABEL, removed(&files))], "its row's removal removes its job");
    assert_eq!(settled(Os::Macos, Scope::User, LABEL, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed job is unloaded");
    assert!(!fs_err::tokio::try_exists(&folder).await?, "the removal takes its folder of uploads with it");
    Ok(())
}
