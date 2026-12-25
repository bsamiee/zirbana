use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Permissions;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use tempfile::TempDir;
use zirbana_machine::files::Entry;
use zirbana_service_manager::plan::{Action, Change, Plan};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Manager, ServiceId};

use super::fixtures::services;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn systemd_without_a_manager_replaces_and_removes_only_the_requested_files() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new()?;
    let path = home.path();
    let units = path.join(".config/systemd/user");
    let variables = path.join(".example/services");
    let foreign = units.join("example.sync-related.service");
    fs_err::create_dir_all(&units)?;
    fs_err::write(&foreign, "other owner\n")?;
    let foreign_mode = fs_err::metadata(&foreign)?.permissions().mode() & 0o777;
    let service = units.join("example.sync.service");
    fs_err::write(&service, "old values\n")?;
    fs_err::set_permissions(&service, Permissions::from_mode(0o600))?;
    let mut prior_reader = fs_err::File::open(&service)?;
    let environment = variables.join("example.sync.env");
    fs_err::create_dir_all(&variables)?;
    fs_err::write(&environment, "REGION=previous\n")?;
    fs_err::set_permissions(&environment, Permissions::from_mode(0o644))?;
    let changes = [
        ("example.sync", vec![(service, 0o644, b"[Service]\nExecStart=/bin/true\n".as_slice()), (environment, 0o600, b"REGION=central\n".as_slice())]),
        (
            "example.prune",
            vec![
                (units.join("example.prune.service"), 0o644, b"[Service]\nType=oneshot\nExecStart=/bin/true\n".as_slice()),
                (units.join("example.prune.timer"), 0o644, b"[Timer]\nOnCalendar=hourly\n".as_slice()),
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
            .filter(|entry| entry.as_ref().map_or(true, |held| held.path().extension().is_none_or(|kind| kind != "lock")))
            .map(|entry| {
                let entry = entry?;
                let file = entry.path();
                Ok((file.clone(), (entry.metadata()?.permissions().mode() & 0o777, fs_err::read(&file)?)))
            })
            .collect::<io::Result<BTreeMap<PathBuf, (u32, Vec<u8>)>>>()
    };
    let change = |name: &str, action| Change { service: ServiceId::new(name.to_owned(), Scope::User), action, upload: None, readiness: None };
    let services = services(Manager::Systemd, path);
    for (name, files) in &changes {
        let files = files.iter().map(|(file, _, contents)| (file.clone(), Entry::File(contents.to_vec()))).collect();
        services.apply(&Plan::from(change(name, Action::Install(files))), NonZero::<usize>::MIN).await.map_err(|failures| failures.first().to_string())?;
    }
    let mut written = changes
        .iter()
        .flat_map(|(_, files)| files)
        .map(|(file, mode, contents)| (file.clone(), (*mode, contents.to_vec())))
        .chain([(foreign, (foreign_mode, b"other owner\n".to_vec()))])
        .collect::<BTreeMap<_, _>>();
    assert_eq!(observed()?, written);
    let mut prior_contents = String::new();
    prior_reader.read_to_string(&mut prior_contents)?;
    assert_eq!(prior_contents, "old values\n");
    for (name, files) in changes {
        let paths = files.into_iter().map(|(file, _, _)| file).collect::<BTreeSet<_>>();
        written.retain(|file, _| !paths.contains(file));
        services.apply(&Plan::from(change(name, Action::Remove(paths))), NonZero::<usize>::MIN).await.map_err(|failures| failures.first().to_string())?;
        assert_eq!(observed()?, written);
    }
    Ok(())
}
