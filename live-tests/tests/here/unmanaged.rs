#![cfg(target_os = "macos")]

use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use futures::{StreamExt as _, TryStreamExt as _, stream};
use serde_json::json;
use zirbana_document::{Name, Os, Scope};
use zirbana_plan::EngineHome;
use zirbana_supervisor::{Act, Change, Endpoint, changed, files, found, housekeeping, prefixed, timer};

use crate::support::{daemon, daemons};

#[tokio::test]
async fn each_unqualified_program_is_the_first_file_its_scope_runs() -> io::Result<()> {
    let root = tempfile::Builder::new().prefix("zirbana-trial-path-").tempdir()?;
    let at = |folder: &str| root.path().join(folder);
    stream::iter([("locked", 0o755), ("nested/syncd", 0o755), ("plain", 0o755), ("others", 0o755), ("bin", 0o755)])
        .then(async |(folder, mode)| {
            fs_err::tokio::create_dir_all(at(folder)).await?;
            fs_err::tokio::set_permissions(at(folder), Permissions::from_mode(mode)).await
        })
        .try_collect::<()>()
        .await?;
    stream::iter([("locked/syncd", 0o755), ("plain/syncd", 0o644), ("others/syncd", 0o011), ("bin/syncd", 0o755)])
        .then(async |(file, mode)| {
            fs_err::tokio::write(at(file), "#!/bin/sh\n").await?;
            fs_err::tokio::set_permissions(at(file), Permissions::from_mode(mode)).await
        })
        .try_collect::<()>()
        .await?;
    fs_err::tokio::set_permissions(at("locked"), Permissions::from_mode(0o000)).await?;
    let folders = ["locked", "nested", "plain", "others", "bin"].map(|folder| at(folder).display().to_string()).join(":");
    let rows = json!([
        { "id": "daemon:sync", "command": ["syncd"] },
        { "id": "daemon:root", "command": ["syncd"], "scope": "system" },
        { "id": "daemon:net", "command": ["netd"] },
        { "id": "daemon:uploaded", "command": ["syncd"], "binary": { "file": "./bin/syncd" } },
        { "id": "daemon:stated", "command": [at("bin/syncd")] },
    ]);
    let searched = found(Endpoint::Here(Os::Macos), &folders, &daemons(Os::Macos, "zirbana-trial-path", &rows)?, NonZero::<usize>::MIN).await.map_err(|failed| io::Error::other(format!("{failed:?}")));
    fs_err::tokio::set_permissions(at("locked"), Permissions::from_mode(0o755)).await?;
    let want = BTreeMap::from([((Scope::User, "syncd".to_owned()), at("bin/syncd")), ((Scope::System, "syncd".to_owned()), at("others/syncd"))]);
    assert_eq!(searched?, want, "`PATH` {folders}");
    Ok(())
}

#[tokio::test]
async fn a_write_and_a_removal_with_no_manager_change_the_files_alone() -> io::Result<()> {
    let home = tempfile::Builder::new().prefix("zirbana-trial-unmanaged-").tempdir()?;
    let path = home.path();
    let manual = daemon(Os::Linux, "zirbana-trial-path", &json!([{ "id": "daemon:sync", "command": ["/bin/sleep", "600"], "keep": { "start": "manual" } }]))?;
    let prefix = prefixed(&Name::try_new("zirbana-trial-path").map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?);
    let timed = housekeeping(EngineHome::User(path));
    let writes = [
        (timed.as_str(), timer(Os::Linux, EngineHome::User(path)).map_err(io::Error::other)?),
        ("zirbana.zirbana-trial-path.local.sync", files(Os::Linux, &prefix, &manual, path).map_err(io::Error::other)?),
    ];
    stream::iter(&writes)
        .then(async |(name, files)| {
            changed(Endpoint::Here(Os::Linux), path, &Change { name: (*name).to_owned(), scope: Scope::User, act: Act::Write(files.clone()), upload: None, ready: None })
                .await
                .map_err(io::Error::other)
        })
        .try_collect::<()>()
        .await?;
    let folders = [".config/systemd/user", ".zirbana/daemons", ".zirbana/logs"].map(|folder| path.join(folder));
    let listed = move || -> io::Result<BTreeMap<PathBuf, u32>> {
        let entries = folders.iter().map(fs_err::read_dir).collect::<io::Result<Vec<_>>>()?;
        entries.into_iter().flatten().map(|entry| entry.and_then(|entry| Ok((entry.path(), entry.metadata()?.permissions().mode() & 0o777)))).collect()
    };
    let units = [(format!("{timed}.service"), 0o644), (format!("{timed}.timer"), 0o644), ("zirbana.zirbana-trial-path.local.sync.service".to_owned(), 0o644)];
    let want = iter::chain(units.map(|(file, mode)| (path.join(".config/systemd/user").join(file), mode)), [(path.join(".zirbana/daemons/zirbana.zirbana-trial-path.local.sync.env"), 0o600)]);
    let written = tokio::task::spawn_blocking(listed.clone()).await.map_err(io::Error::from)??;
    assert_eq!(written, want.collect(), "each file at its mode, the `logs` folder made, and no staged file left");
    stream::iter(writes.iter().flat_map(|(_, files)| files))
        .then(async |(file, held)| {
            assert_eq!(fs_err::tokio::read(file).await?, held.bytes, "the written bytes of {}", file.display());
            Ok::<(), io::Error>(())
        })
        .try_collect::<()>()
        .await?;
    stream::iter(&writes)
        .then(async |(name, files)| {
            changed(Endpoint::Here(Os::Linux), path, &Change { name: (*name).to_owned(), scope: Scope::User, act: Act::Remove(files.keys().cloned().collect()), upload: None, ready: None })
                .await
                .map_err(io::Error::other)
        })
        .try_collect::<()>()
        .await?;
    assert_eq!(tokio::task::spawn_blocking(listed).await.map_err(io::Error::from)??, BTreeMap::new(), "a removal removes each file it names");
    Ok(())
}
