use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;

use rstest::rstest;
use tempfile::TempDir;
use zirbana_service_manager::supervision::{Logs, Scope};
use zirbana_service_manager::{Manager, Service};

use super::fixtures::{PREFIX, first, services, sync, unit};

// --- [FIXTURES] ------------------------------------------------------------------------

const FULL: u64 = 1 << 20;

const fn keeping(archives: u32) -> Logs { Logs { max_size: const { NonZero::new(FULL).unwrap() }, max_files: NonZero::<u32>::MIN.saturating_add(archives) } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::at_its_limit(keeping(0), &[("example.sync.log", FULL)], &[("example.sync.log", FULL)])]
#[case::below_the_default_limit(_, &[("example.sync.log", FULL + 1)], &[("example.sync.log", FULL + 1)])]
#[case::one_file(keeping(0), &[("example.sync.log", FULL + 1), ("example.sync.log.1", 1)], &[("example.sync.log", 0)])]
#[case::three_files_after_an_interrupted_rotation(
    keeping(2),
    &[("example.sync.log", FULL + 1), ("example.sync.log.0", 9), ("example.sync.log.1", 12), ("example.sync.log.2", 10), ("example.sync.log.3", 8)],
    &[("example.sync.log", 0), ("example.sync.log.1", FULL + 1), ("example.sync.log.2", 12)]
)]
#[case::removed_services_beside_unrelated_files(
    keeping(0),
    &[("example.sync.log", 1), ("example.old.log", 1), ("example.gone.log.2", 1), ("example.sync-old.log", 1), ("example.old.log.01", 1), ("session.log", FULL + 1), ("session", FULL + 1)],
    &[("example.sync.log", 1), ("example.old.log.01", 1), ("session.log", FULL + 1), ("session", 0)]
)]
#[tokio::test]
async fn rotation_keeps_the_newest_logs_of_each_installed_service_and_of_a_named_file(
    #[case(opt)] logs: Option<Logs>,
    #[case] found: &[(&str, u64)],
    #[case] kept: &[(&str, u64)],
) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let services = services(Manager::Launchd, home.path());
    let files = services.files(&Service { logs, ..sync() })?;
    for path in files.keys() {
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(path, unit(&files, path)?)?;
    }
    let folder = &services.folders(Scope::User).logs;
    fs_err::create_dir_all(folder)?;
    found.iter().try_for_each(|(name, length)| fs_err::File::create(folder.join(name))?.set_len(*length))?;
    services.rotate_logs(PREFIX, Scope::User).await.map_err(first)?;
    logs.unwrap_or_default().rotate(&folder.join("session"))?;
    let sizes = fs_err::read_dir(folder)?.map(|entry| entry.and_then(|file| Ok((file.file_name(), file.metadata()?.len()))));
    assert_eq!(sizes.collect::<io::Result<BTreeMap<_, _>>>()?, kept.iter().map(|&(name, length)| (name.into(), length)).collect());
    Ok(())
}
