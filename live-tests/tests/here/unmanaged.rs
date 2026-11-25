//! The supervisor driver on a Mac, which runs no systemd, so `/run/user/<uid>/systemd/private` is absent and a user's manager reads as not
//! running: the search of a `PATH` for each unqualified program (decisions 232 and 419), and the files a change of Linux's writes and removes
//! where no manager of its scope runs, as on a Mac, a container, or a shell with no user session (decision 239, open row [195]). The search
//! runs as a user that is not root, since root's `access(2)` passes a file of any execute bit.

#![cfg(target_os = "macos")]

use core::iter;
use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use serde_json::json;
use zirbana_document::Scope;
use zirbana_drivers::supervisor::{On, changed, found};
use zirbana_planner::supervisor::{Act, Change, files, prefixed, tend, timer};
use zirbana_types::{Name, Os};

use crate::support::{daemon, daemons};

/// Each unqualified program is the first file of its name along the `PATH` that its daemon's scope runs: this user's by `access(2)`, root's by
/// any execute bit, past a folder this user may not search, a folder of the program's name, and a file of no execute bit.
#[tokio::test]
async fn each_unqualified_program_is_the_first_file_its_scope_runs() -> io::Result<()> {
    let root = tempfile::Builder::new().prefix("zirbana-trial-path-").tempdir()?;
    let at = |folder: &str| root.path().join(folder);
    for (folder, mode) in [("locked", 0o755), ("nested/syncd", 0o755), ("plain", 0o755), ("others", 0o755), ("bin", 0o755)] {
        fs_err::tokio::create_dir_all(at(folder)).await?;
        fs_err::tokio::set_permissions(at(folder), Permissions::from_mode(mode)).await?;
    }
    // Execute bits of the group and of others alone: root runs it, and its owner does not.
    for (file, mode) in [("locked/syncd", 0o755), ("plain/syncd", 0o644), ("others/syncd", 0o011), ("bin/syncd", 0o755)] {
        fs_err::tokio::write(at(file), "#!/bin/sh\n").await?;
        fs_err::tokio::set_permissions(at(file), Permissions::from_mode(mode)).await?;
    }
    fs_err::tokio::set_permissions(at("locked"), Permissions::from_mode(0o000)).await?;
    let folders = ["locked", "nested", "plain", "others", "bin"].map(|folder| at(folder).display().to_string()).join(":");
    let rows = json!([
        { "id": "daemon:sync", "command": ["syncd"] },
        { "id": "daemon:root", "command": ["syncd"], "scope": "system" },
        { "id": "daemon:net", "command": ["netd"] },
        { "id": "daemon:uploaded", "command": ["syncd"], "binary": { "file": "./bin/syncd" } },
        { "id": "daemon:stated", "command": [at("bin/syncd")] },
    ]);
    let searched = found(On::Here, &folders, &daemons(Os::Macos, "zirbana-trial-path", &rows)?).await.map_err(io::Error::other);
    fs_err::tokio::set_permissions(at("locked"), Permissions::from_mode(0o755)).await?;
    let want = BTreeMap::from([((Scope::User, "syncd".to_owned()), at("bin/syncd").display().to_string()), ((Scope::System, "syncd".to_owned()), at("others/syncd").display().to_string())]);
    assert_eq!(searched?, want, "DESIGN [232], [419]: `PATH` {folders}");
    Ok(())
}

/// With no manager running, a write of the `tend` timer and of a manual daemon writes their files alone, a unit and a timer at 0644 and an
/// environment file at 0600 beside the engine's `logs` folder, and a removal removes them alone, each staged file gone (decision 239, open row
/// [195]).
#[tokio::test]
async fn a_write_and_a_removal_with_no_manager_change_the_files_alone() -> io::Result<()> {
    let home = tempfile::Builder::new().prefix("zirbana-trial-unmanaged-").tempdir()?;
    let path = home.path();
    let manual = daemon(Os::Linux, "zirbana-trial-path", &json!([{ "id": "daemon:sync", "command": ["/bin/sleep", "600"], "keep": { "start": "manual" } }]))?;
    let prefix = prefixed(&Name::try_new("zirbana-trial-path").map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?);
    let timed = tend(Scope::User, path);
    let writes = [(timed.as_str(), timer(Os::Linux, Scope::User, path, "1.4.2")?), ("zirbana.zirbana-trial-path.local.sync", files(Os::Linux, &prefix, &manual, path)?)];
    for (name, files) in &writes {
        changed(On::Here, Os::Linux, path, &Change { name: (*name).to_owned(), scope: Scope::User, act: Act::Write(files.clone()), upload: None, ready: None }).await.map_err(io::Error::other)?;
    }
    // Each entry of the three folders the writes reach, by its path, with its mode, a folder not made failing the reading.
    let folders = [".config/systemd/user", ".zirbana/daemons", ".zirbana/logs"].map(|folder| path.join(folder));
    let listed = move || -> io::Result<BTreeMap<PathBuf, u32>> {
        let entries = folders.iter().map(fs_err::read_dir).collect::<io::Result<Vec<_>>>()?;
        entries.into_iter().flatten().map(|entry| entry.and_then(|entry| Ok((entry.path(), entry.metadata()?.permissions().mode() & 0o777)))).collect()
    };
    let units = [(format!("{timed}.service"), 0o644), (format!("{timed}.timer"), 0o644), ("zirbana.zirbana-trial-path.local.sync.service".to_owned(), 0o644)];
    let want = iter::chain(units.map(|(file, mode)| (path.join(".config/systemd/user").join(file), mode)), [(path.join(".zirbana/daemons/zirbana.zirbana-trial-path.local.sync.env"), 0o600)]);
    let written = tokio::task::spawn_blocking(listed.clone()).await.map_err(io::Error::from)??;
    assert_eq!(written, want.collect(), "decision 239: each file at its mode, the `logs` folder made, and no staged file left");
    for (file, bytes) in writes.iter().flat_map(|(_, files)| files) {
        assert_eq!(&fs_err::tokio::read(file).await?, bytes, "the written bytes of {}", file.display());
    }
    for (name, files) in &writes {
        changed(On::Here, Os::Linux, path, &Change { name: (*name).to_owned(), scope: Scope::User, act: Act::Remove(files.keys().cloned().collect()), upload: None, ready: None })
            .await
            .map_err(io::Error::other)?;
    }
    assert_eq!(tokio::task::spawn_blocking(listed).await.map_err(io::Error::from)??, BTreeMap::new(), "a removal removes each file it names");
    Ok(())
}
