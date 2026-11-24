//! The supervisor driver's half of the daemons slice on launchd: the files and jobs `zirbana_drivers::supervisor::observed` reads, the plan
//! `zirbana_planner::supervisor::planned` gives against them, and each change `zirbana_drivers::supervisor::changed` carries out, until a plan
//! of the same document changes nothing (`docs/DESIGN.md` section 08.4, decisions 231, 234, 235, 239, 240, and 405).
//!
//! Each case's daemon is of a backend of its own, `zirbana-trial-<case>`, so its label and file are `zirbana.zirbana-trial-<case>.local.<name>`
//! and no case removes another's job, which a plan of its backend would (decision 431). The home every path of a case sits under is a folder of
//! its own, `zirbana-trial-supervisor-...` in the temporary folder, which launchd loads a user's job from as from `~/Library/LaunchAgents`. Each
//! case boots out its job from each user domain and removes that folder on every path out of it.

#![cfg(target_os = "macos")]

use core::assert_matches;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;
use std::{io, thread};

use serde_json::json;
use tempfile::TempDir;
use zirbana_document::{Daemon, Scope, decoded};
use zirbana_drivers::supervisor::{changed, observed, observed_status};
use zirbana_planner::supervisor::{Change, Rendered, Status, planned, property_list};
use zirbana_resolver::{Keep, Os, Resources, resolved};
use zirbana_types::Name;

/// A case's home and the label of its job, booted out of each user domain when it drops, before the folder goes.
struct Home {
    folder: TempDir,
    label: &'static str,
}

impl Drop for Home {
    fn drop(&mut self) {
        // `bootout` of a job that is not loaded exits 3 or 113, so any exit stands, and a run that fails to start is a fault of the case.
        let booted = Command::new("id").arg("-u").output().and_then(|output| {
            let uid = String::from_utf8(output.stdout).map_err(io::Error::other)?;
            ["gui", "user"].map(|domain| Command::new("launchctl").args(["bootout", &format!("{domain}/{}/{}", uid.trim_end(), self.label)]).status()).into_iter().collect::<io::Result<Vec<_>>>()
        });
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

/// Observes the host, plans the daemons of these rows of a backend against it, and carries out each change, returning the plan.
async fn applied(home: &Path, backend: &str, rows: &serde_json::Value) -> io::Result<Vec<Change>> {
    let (named, environment) = (Name::try_new(backend).map_err(io::Error::other)?, Name::try_new("local").map_err(io::Error::other)?);
    let (held, loaded) = observed(Os::Macos, home, &named, &environment).await.map_err(io::Error::other)?;
    let mut jobs = Vec::new();
    for daemon in daemons(backend, rows)? {
        let name = format!("zirbana.{backend}.local.{}", daemon.id.name);
        let status = observed_status(Os::Macos, daemon.scope, &name).await.map_err(io::Error::other)?;
        let bytes = property_list(&named, &environment, &daemon, home)?;
        jobs.push((daemon, Rendered::Launchd(bytes), status));
    }
    let plan = planned(&named, &environment, home, &jobs, &held, &loaded);
    for change in &plan {
        changed(Os::Macos, home, change).await.map_err(io::Error::other)?;
    }
    Ok(plan)
}

/// The first status of the job that `holds` accepts, read once a second for at most ten seconds, or the last one where none does.
async fn awaited(label: &str, holds: impl Fn(&Status) -> bool) -> io::Result<Status> {
    let mut last = observed_status(Os::Macos, Scope::User, label).await.map_err(io::Error::other)?;
    for _ in 0..10 {
        if holds(&last) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        last = observed_status(Os::Macos, Scope::User, label).await.map_err(io::Error::other)?;
    }
    Ok(last)
}

#[tokio::test]
async fn a_daemon_is_loaded_left_reloaded_after_a_hand_edit_and_removed_with_its_row() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-supervisor";
    const LABEL: &str = "zirbana.zirbana-trial-supervisor.local.sleeper";
    let home = home(LABEL)?;
    let path = home.folder.path();
    let file = path.join(format!("Library/LaunchAgents/{LABEL}.plist"));
    let rows = json!([{ "id": "daemon:sleeper", "command": ["/bin/sleep", "600"] }]);
    let [daemon] = <[_; 1]>::try_from(daemons(BACKEND, &rows)?).map_err(|daemons| io::Error::other(format!("one daemon resolved, where {} were", daemons.len())))?;
    let bytes = property_list(&Name::try_new(BACKEND).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?, &daemon, path)?;
    let files = BTreeMap::from([(file.clone(), bytes)]);

    assert_eq!(applied(path, BACKEND, &rows).await?, vec![Change::Load { name: LABEL.to_owned(), files: files.clone() }], "a first plan loads the job");
    let running = awaited(LABEL, |status| matches!(status, Status::Running { pid: _ })).await?;
    assert_matches!(running, Status::Running { pid: _ }, "the loaded job runs its program");
    let mode = fs_err::metadata(&file)?.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "decision 239: the property list is written at mode 0600");
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![Change::Unchanged { name: LABEL.to_owned() }], "a second plan of the same document changes nothing");

    fs_err::write(&file, b"<edited by hand>")?;
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![Change::Reload { name: LABEL.to_owned(), files }], "decision 235: a hand edit is seen by its bytes and reloaded");
    let reloaded = awaited(LABEL, |status| matches!(status, Status::Running { pid: _ })).await?;
    assert_ne!(reloaded, running, "the reloaded job runs as a process of its own");
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![Change::Unchanged { name: LABEL.to_owned() }], "the reloaded job is as wanted");

    let removal = Change::Remove { name: LABEL.to_owned(), files: BTreeSet::from([file.clone()]) };
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![removal], "decision 240: a job no row wants is removed with its file");
    assert_eq!(awaited(LABEL, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed job is unloaded");
    assert!(!fs_err::exists(&file)?, "the removed job's file is gone");
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

/// A manual daemon is written and left unloaded, and its row's removal removes its file (decision 405).
#[tokio::test]
async fn a_manual_daemon_is_written_unloaded_and_removed_with_its_row() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-supervisor-manual";
    const LABEL: &str = "zirbana.zirbana-trial-supervisor-manual.local.idler";
    let home = home(LABEL)?;
    let path = home.folder.path();
    let file = path.join(format!("Library/LaunchAgents/{LABEL}.plist"));
    let rows = json!([{ "id": "daemon:idler", "command": ["/bin/sleep", "600"], "keep": { "start": "manual" } }]);
    let plan = applied(path, BACKEND, &rows).await?;
    assert_matches!(plan.as_slice(), [Change::Write { name, files: _ }] if name == LABEL, "a manual daemon is written");
    assert_eq!(awaited(LABEL, |_| true).await?, Status::Unloaded, "and its job is not loaded");
    assert_eq!(applied(path, BACKEND, &rows).await?, vec![Change::Unchanged { name: LABEL.to_owned() }], "a second plan changes nothing");
    assert_eq!(applied(path, BACKEND, &json!([])).await?, vec![Change::Remove { name: LABEL.to_owned(), files: BTreeSet::from([file]) }], "its row's removal removes its file");
    Ok(())
}
