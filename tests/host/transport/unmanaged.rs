#![cfg(target_os = "macos")]

use core::mem::DropGuard;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Permissions;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use rustix::process::getuid;
use tempfile::TempDir;
use zirbana_deployment::machines::daemons::manager;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_service_manager::plan::{Action, Change};
use zirbana_service_manager::{File, FileKind, Manager, Scope, ServiceId, ServiceManager};

#[tokio::test]
async fn program_discovery_uses_the_first_runnable_file_for_each_scope() -> Result<(), Box<dyn core::error::Error>> {
    let root = TempDir::new()?;
    let at = |path: &str| root.path().join(path);
    let folders = ["locked", "nested", "plain", "others", "bin with spaces"];
    folders.iter().try_for_each(|folder| fs_err::create_dir(at(folder)))?;
    fs_err::create_dir(at("nested/syncd"))?;
    [("locked/syncd", 0o755), ("plain/syncd", 0o644), ("others/syncd", 0o011), ("bin with spaces/syncd", 0o700)].into_iter().try_for_each(|(file, mode)| {
        let file = at(file);
        fs_err::write(&file, "#!/bin/sh\n")?;
        fs_err::set_permissions(&file, Permissions::from_mode(mode))
    })?;
    let path = std::env::join_paths(folders.map(at))?;
    let locked = at("locked");
    let restore = fs_err::metadata(&locked)?.permissions();
    fs_err::set_permissions(&locked, Permissions::from_mode(0o000))?;
    let cleanup = DropGuard::new(&locked, move |folder| drop(fs_err::set_permissions(folder, restore)));
    let search = async |privilege| Machine::Local.find_programs(&path, ["syncd", "netd"], privilege).await;
    let searched = [search(Privilege::User).await?, search(Privilege::Root).await?];
    drop(cleanup);
    let [user, system] = match getuid().is_root() {
        true => [at("locked/syncd"), at("locked/syncd")],
        false => [at("bin with spaces/syncd"), at("others/syncd")],
    };
    assert_eq!(searched, [user, system].map(|program| BTreeMap::from([("syncd".to_owned(), program)])));
    Ok(())
}

#[tokio::test]
async fn systemd_without_a_manager_replaces_and_removes_only_the_requested_files() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new()?;
    let path = home.path();
    let units = path.join(".config/systemd/user");
    let variables = path.join(".zirbana/daemons");
    let foreign = units.join("zirbana.studio.local.sync-related.service");
    fs_err::create_dir_all(&units)?;
    fs_err::write(&foreign, "other owner\n")?;
    let foreign_mode = fs_err::metadata(&foreign)?.permissions().mode() & 0o777;
    let service = units.join("zirbana.studio.local.sync.service");
    fs_err::write(&service, "old values\n")?;
    fs_err::set_permissions(&service, Permissions::from_mode(0o600))?;
    let mut prior_reader = fs_err::File::open(&service)?;
    let environment = variables.join("zirbana.studio.local.sync.env");
    fs_err::create_dir_all(&variables)?;
    fs_err::write(&environment, "REGION=previous\n")?;
    fs_err::set_permissions(&environment, Permissions::from_mode(0o644))?;
    let changes = [
        (
            "zirbana.studio.local.sync",
            vec![(service, FileKind::Service, 0o644, b"[Service]\nExecStart=/bin/true\n".as_slice()), (environment, FileKind::Environment, 0o600, b"REGION=central\n".as_slice())],
        ),
        (
            "zirbana.prune.trial",
            vec![
                (units.join("zirbana.prune.trial.service"), FileKind::Service, 0o644, b"[Service]\nType=oneshot\nExecStart=/bin/true\n".as_slice()),
                (units.join("zirbana.prune.trial.timer"), FileKind::Timer, 0o644, b"[Timer]\nOnCalendar=hourly\n".as_slice()),
            ],
        ),
    ];
    let observed = || {
        [&units, &variables]
            .into_iter()
            .map(fs_err::read_dir)
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .map(|entry| {
                let entry = entry?;
                let file = entry.path();
                Ok((file.clone(), (entry.metadata()?.permissions().mode() & 0o777, fs_err::read(&file)?)))
            })
            .collect::<io::Result<BTreeMap<PathBuf, (u32, Vec<u8>)>>>()
    };
    let change = |name: &str, action| Change { service: ServiceId::new(name.to_owned(), Scope::User), action, upload: None, readiness: None };
    let services = ServiceManager { manager: Manager::Systemd, ..manager(Machine::Local, path) };
    for (name, files) in &changes {
        let files = files.iter().map(|(file, kind, _, contents)| (file.clone(), File { kind: *kind, bytes: contents.to_vec() })).collect();
        services.apply_change(&change(name, Action::Install(files))).await?;
    }
    let mut written = changes
        .iter()
        .flat_map(|(_, files)| files)
        .map(|(file, _, mode, contents)| (file.clone(), (*mode, contents.to_vec())))
        .chain([(foreign, (foreign_mode, b"other owner\n".to_vec()))])
        .collect::<BTreeMap<_, _>>();
    assert_eq!(observed()?, written);
    let mut prior_contents = String::new();
    prior_reader.read_to_string(&mut prior_contents)?;
    assert_eq!(prior_contents, "old values\n");
    for (name, files) in changes {
        let paths = files.into_iter().map(|(file, _, _, _)| file).collect::<BTreeSet<_>>();
        written.retain(|file, _| !paths.contains(file));
        services.apply_change(&change(name, Action::Remove(paths))).await?;
        assert_eq!(observed()?, written);
    }
    Ok(())
}
