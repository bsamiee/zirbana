use core::mem::DropGuard;
use std::collections::BTreeMap;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;

use rustix::process::getuid;
use tempfile::TempDir;
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;

// --- [TESTS] ---------------------------------------------------------------------------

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
    let [user, system] = if getuid().is_root() { [at("locked/syncd"), at("locked/syncd")] } else { [at("bin with spaces/syncd"), at("others/syncd")] };
    assert_eq!(searched, [user, system].map(|program| BTreeMap::from([("syncd".to_owned(), program)])));
    Ok(())
}
