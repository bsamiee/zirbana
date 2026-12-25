use core::error::Error;
use core::num::NonZero;
use core::slice;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

use tempfile::TempDir;
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{FileKind, Manager, Service, ServiceError};

use super::fixtures::{PREFIX, first, service, services};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_service_without_a_running_manager_is_installed_and_withdrawn_in_its_files_alone() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let services = services(Manager::Systemd, home.path());
    let web = Service { environment: BTreeMap::from([("TOKEN".to_owned(), "secret".to_owned())]), ..service("web", Scope::User, &["/bin/true"]) };
    let (files, unit) = (services.files(&web)?, services.unit_path(&web.id, web.start));
    let neighbor = (unit.with_file_name("example.web.txt"), Entry::File(b"notes".to_vec()));
    fs_err::create_dir_all(unit.with_file_name(""))?;
    fs_err::write(&neighbor.0, "notes")?;
    let settled = async |wanted: &[Service]| {
        services.reconcile(PREFIX, wanted, NonZero::<usize>::MIN).await.map_err(first)?;
        let held = services.observe(PREFIX, wanted).await.map_err(first)?.files;
        Ok::<_, ServiceError>(held.into_iter().filter(|(path, _)| path.extension().is_none_or(|kind| kind != "lock")).collect::<BTreeMap<_, _>>())
    };
    assert_eq!(settled(slice::from_ref(&web)).await?, files.iter().map(|(path, entry)| (path.clone(), entry.clone())).chain([neighbor.clone()]).collect());
    let variables = files.keys().find(|path| FileKind::of(path) == Some(FileKind::Env)).ok_or("the service has variables")?;
    assert_eq!(fs_err::metadata(variables)?.permissions().mode() & 0o777, 0o600, "nobody else reads its variables");
    assert_eq!(settled(&[]).await?, BTreeMap::from([neighbor]));
    Ok(())
}
