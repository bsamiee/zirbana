use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;
use std::thread;

use rstest::rstest;
use tempfile::TempDir;
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::{Logs, Scope};
use zirbana_service_manager::{Manager, Service};

use super::fixtures::{PREFIX, first, services, sync};

// --- [FIXTURES] ------------------------------------------------------------------------

const FULL: u64 = 1 << 20;

const fn keeping(archives: u32) -> Logs { Logs { max_size: const { NonZero::new(FULL).unwrap() }, max_files: NonZero::<u32>::MIN.saturating_add(archives) } }

fn written(folder: &Path, files: &[(&str, u64)]) -> io::Result<()> { files.iter().try_for_each(|(name, length)| fs_err::File::create(folder.join(name))?.set_len(*length)) }

fn assert_kept(folder: &Path, kept: &[(&str, u64)]) -> io::Result<()> {
    let sizes = fs_err::read_dir(folder)?.map(|entry| entry.and_then(|file| Ok((file.file_name(), file.metadata()?.len()))));
    assert_eq!(sizes.collect::<io::Result<BTreeMap<_, _>>>()?, kept.iter().map(|&(name, length)| (name.into(), length)).collect(), "files left in {}", folder.display());
    Ok(())
}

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
#[case::sparse_generations(
    keeping(u32::MAX),
    &[("example.sync.log", FULL + 1), ("example.sync.log.2", 2), ("example.sync.log.4294967293", 3), ("example.sync.log.4294967295", 4)],
    &[("example.sync.log", 0), ("example.sync.log.1", FULL + 1), ("example.sync.log.2", 2), ("example.sync.log.4294967293", 3)]
)]
#[case::removed_services_beside_unrelated_files(
    keeping(0),
    &[("example.sync.log", 1), ("example.old.log", 1), ("example.gone.log.2", 1), ("example.sync-old.log", 1), ("example.old.log.01", 1), ("example.old.log.4294967296", 1), ("session.log", 1)],
    &[("example.sync.log", 1), ("example.old.log.01", 1), ("example.old.log.4294967296", 1), ("session.log", 1)]
)]
#[tokio::test]
async fn rotation_keeps_the_newest_logs_of_each_installed_service(#[case(opt)] logs: Option<Logs>, #[case] found: &[(&str, u64)], #[case] kept: &[(&str, u64)]) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let services = services(Manager::Launchd, home.path());
    for (path, entry) in services.files(&Service { logs, ..sync() })? {
        let Entry::File(bytes) = entry else { return Err("launchd reads no links".into()) };
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(path, bytes)?;
    }
    let folder = &services.folders(Scope::User).logs;
    fs_err::create_dir_all(folder)?;
    written(folder, found)?;
    services.rotate_logs(PREFIX, Scope::User).await.map_err(first)?;
    Ok(assert_kept(folder, kept)?)
}

#[test]
fn a_log_of_any_name_is_rotated_apart_from_its_neighbors() -> io::Result<()> {
    let folder = TempDir::new()?;
    written(folder.path(), &[("access", FULL + 1), ("access.log", FULL + 1)])?;
    keeping(1).rotate(&folder.path().join("access"))?;
    assert_kept(folder.path(), &[("access", 0), ("access.1", FULL + 1), ("access.log", FULL + 1)])
}

#[test]
fn a_rotation_under_a_running_writer_keeps_its_lines_in_order() -> Result<(), Box<dyn Error>> {
    const LINES: usize = 100_000;
    let folder = TempDir::new()?;
    let log = folder.path().join("access.log");
    let limits = Logs { max_size: const { NonZero::new(1 << 16).unwrap() }, max_files: NonZero::<u32>::MAX };
    let mut live = fs_err::OpenOptions::new().create(true).append(true).open(&log)?;
    let writer = thread::spawn(move || (0..LINES).try_for_each(|line| live.write_all(format!("{line:07}\n").as_bytes())));
    while !writer.is_finished() {
        limits.rotate(&log)?;
    }
    writer.join().map_err(|_| "the writer panicked")??;
    let archives = (1..fs_err::read_dir(folder.path())?.count()).rev().map(|generation| log.with_added_extension(generation.to_string()));
    let stored = archives.chain([log.clone()]).map(fs_err::read_to_string).collect::<io::Result<String>>()?;
    let lines = stored.lines().map(str::parse::<usize>).collect::<Result<Vec<_>, _>>()?;
    assert!(lines.is_sorted_by(|line, next| line < next) && lines.len() > LINES / 2, "{} of {LINES} lines are left", lines.len());
    Ok(())
}
