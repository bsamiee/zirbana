use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::Path;

use rstest::rstest;
use tempfile::TempDir;
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::{Logs, Scope};
use zirbana_service_manager::{Manager, Service};

use super::fixtures::{PREFIX, services, sync};

// --- [VALUES] --------------------------------------------------------------------------

const FULL: u64 = 1 << 20;

const LIMIT: Logs = Logs { max_size: NonZero::new(FULL).unwrap(), max_files: NonZero::<u32>::MIN };

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn rotated(logs: Option<Logs>, written: &[(&str, u64)]) -> Result<BTreeMap<String, u64>, Box<dyn Error>> {
    let home = TempDir::new()?;
    let services = services(Manager::Launchd, home.path());
    for (path, entry) in services.files(&Service { logs, ..sync() })? {
        let Entry::File(bytes) = entry else { return Err("launchd reads no links".into()) };
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(path, bytes)?;
    }
    let folder = services.folders(Scope::User).logs.clone();
    fs_err::create_dir_all(&folder)?;
    written.iter().try_for_each(|(name, length)| fs_err::File::create(folder.join(name))?.set_len(*length))?;
    services.rotate_logs(PREFIX, Scope::User).await.map_err(|failures| failures.first().to_string())?;
    sizes(&folder)
}

fn sizes(folder: &Path) -> Result<BTreeMap<String, u64>, Box<dyn Error>> {
    fs_err::read_dir(folder)?
        .map(|file| {
            let file = file?;
            Ok((file.file_name().into_string().map_err(|name| format!("{} is not UTF-8", name.display()))?, file.metadata()?.len()))
        })
        .collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::past_its_limit(Some(LIMIT), &[("example.sync.log", FULL + 1)], &[("example.sync.log", 0)])]
#[case::at_its_limit(Some(LIMIT), &[("example.sync.log", FULL)], &[("example.sync.log", FULL)])]
#[case::below_the_default_limit(None, &[("example.sync.log", FULL + 1)], &[("example.sync.log", FULL + 1)])]
#[case::generation_past_the_count(Some(LIMIT), &[("example.sync.log", FULL + 1), ("example.sync.log.1", 1)], &[("example.sync.log", 0)])]
#[case::three_files(
    Some(Logs { max_files: NonZero::<u32>::MIN.saturating_add(2), ..LIMIT }),
    &[("example.sync.log", FULL + 1), ("example.sync.log.1", 12), ("example.sync.log.2", 10), ("example.sync.log.3", 8)],
    &[("example.sync.log", 0), ("example.sync.log.1", FULL + 1), ("example.sync.log.2", 12)]
)]
#[case::sparse_generations(
    Some(Logs { max_files: NonZero::<u32>::MAX, ..LIMIT }),
    &[("example.sync.log", FULL + 1), ("example.sync.log.2", 2), ("example.sync.log.4294967293", 3), ("example.sync.log.4294967295", 4)],
    &[("example.sync.log", 0), ("example.sync.log.1", FULL + 1), ("example.sync.log.2", 2), ("example.sync.log.4294967293", 3)]
)]
#[case::interrupted_while_it_moved_its_archives(
    Some(Logs { max_files: NonZero::<u32>::MIN.saturating_add(3), ..LIMIT }),
    &[("example.sync.log", FULL + 1), ("example.sync.log.0", 9), ("example.sync.log.1", 12), ("example.sync.log.3", 8)],
    &[("example.sync.log", 0), ("example.sync.log.1", FULL + 1), ("example.sync.log.2", 12), ("example.sync.log.3", 8)]
)]
#[case::logs_of_removed_services(
    Some(LIMIT),
    &[("example.sync.log", 1), ("example.old.log", 1), ("example.old.log.0", 1), ("example.old.log.4", 1), ("example.gone.log.2", 1), ("example.sync-old.log", 1)],
    &[("example.sync.log", 1)]
)]
#[case::files_of_no_service(
    Some(LIMIT),
    &[("example.old.log.01", 1), ("example.old.log.4294967296", 1), ("session.log", 1), ("example-other.log", 1)],
    &[("example.old.log.01", 1), ("example.old.log.4294967296", 1), ("session.log", 1), ("example-other.log", 1)]
)]
#[tokio::test]
async fn rotation_keeps_the_newest_logs_of_each_installed_service(#[case] logs: Option<Logs>, #[case] written: &[(&str, u64)], #[case] kept: &[(&str, u64)]) -> Result<(), Box<dyn Error>> {
    assert_eq!(rotated(logs, written).await?, kept.iter().map(|&(name, length)| (name.to_owned(), length)).collect());
    Ok(())
}

#[rstest]
#[case::without_an_extension("access")]
#[case::with_another_extension("access.txt")]
fn a_log_of_any_name_is_rotated_apart_from_its_neighbors(#[case] name: &str) -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let written = [(name.to_owned(), FULL + 1), ("access.log".to_owned(), FULL + 1)];
    written.iter().try_for_each(|(file, length)| fs_err::File::create(folder.path().join(file))?.set_len(*length))?;
    Logs { max_files: NonZero::<u32>::MIN.saturating_add(1), ..LIMIT }.rotate(&folder.path().join(name))?;
    assert_eq!(sizes(folder.path())?, [(name.to_owned(), 0), (format!("{name}.1"), FULL + 1), ("access.log".to_owned(), FULL + 1)].into());
    Ok(())
}
