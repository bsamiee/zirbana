use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;
use std::thread;

use futures::TryStreamExt;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use zirbana_service_manager::supervision::{Logs, Scope};
use zirbana_service_manager::{Field, LogItem, LogQuery, LogStart, Manager, Service, ServiceError, ServiceManager};
use zirbana_ssh_tests::with_host;

use super::fixtures::{PREFIX, first, services, sync, unit};

// --- [FIXTURES] ------------------------------------------------------------------------

const FULL: u64 = 1 << 20;

const fn keeping(archives: u32) -> Logs { Logs { max_size: const { NonZero::new(FULL).unwrap() }, max_files: NonZero::<u32>::MIN.saturating_add(archives) } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::position_is_there("first", &["unreadable second", "third"])]
#[case::position_is_gone("rotated", &["gap", "first", "unreadable second", "third"])]
#[tokio::test]
async fn reading_goes_on_after_a_saved_position_and_past_an_entry_nobody_can_read(#[case] saved: &str, #[case] expected: &[&str]) -> Result<(), Box<dyn Error>> {
    let line = |cursor: &str, at: Option<&str>| json!({ "__CURSOR": cursor, "__REALTIME_TIMESTAMP": at, "MESSAGE": cursor });
    let printed = [line("first", Some("1767000000000000")), line("second", None), line("third", Some("1767000001000000"))].map(|printed| format!("{printed}\n")).concat();
    let reply = move |command: &str| if command.contains("journalctl") { (0, printed.clone().into()) } else { (0, b"501\n".into()) };
    let query = LogQuery { source: sync().id.into(), start: LogStart::After(saved.to_owned()), .. };
    let read = with_host(reply, async |host| {
        let services = ServiceManager { machine: host.into(), ..services(Manager::Systemd, Path::new("/home/dev")) };
        Ok(services.logs(&query).await?.try_collect::<Vec<_>>().await?)
    });
    let told = read.await?.into_iter().map(|item| match item {
        LogItem::Entry(entry) => entry.message,
        LogItem::Gap => "gap".to_owned(),
        LogItem::Unreadable { cursor, .. } => format!("unreadable {}", cursor.unwrap_or_default()),
    });
    assert_eq!(told.collect::<Vec<_>>(), expected);
    Ok(())
}

#[tokio::test]
async fn a_log_file_is_read_from_its_end_and_from_no_other_point() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let (services, id) = (services(Manager::Launchd, home.path()), sync().id);
    let log = services.log_path(&id);
    fs_err::create_dir_all(log.with_file_name(""))?;
    fs_err::write(log, "first\nsecond\nthird\n")?;
    let from = |start| LogQuery { source: id.clone().into(), start, .. };
    let read = services.logs(&from(LogStart::Last(2))).await?.map_ok(|item| if let LogItem::Entry(entry) = item { Some(entry.message) } else { None });
    assert_eq!(read.try_collect::<Vec<_>>().await?, ["second", "third"].map(|line| Some(line.to_owned())));
    let refused = services.logs(&from(LogStart::After("first".to_owned()))).await.err();
    assert_matches!(refused, Some(ServiceError::Unsupported { field: Field::Logs, .. }));
    Ok(())
}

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
    #[case] files_before: &[(&str, u64)],
    #[case] files_after: &[(&str, u64)],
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
    files_before.iter().try_for_each(|(name, length)| fs_err::File::create(folder.join(name))?.set_len(*length))?;
    services.rotate_logs(PREFIX, Scope::User).await.map_err(first)?;
    logs.unwrap_or_default().rotate(&folder.join("session"))?;
    let sizes = fs_err::read_dir(folder)?.map(|entry| entry.and_then(|file| Ok((file.file_name(), file.metadata()?.len()))));
    assert_eq!(sizes.collect::<io::Result<BTreeMap<_, _>>>()?, files_after.iter().map(|&(name, length)| (name.into(), length)).collect());
    Ok(())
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
    let files = fs_err::read_dir(folder.path())?.count();
    assert!(files > 1, "nothing was rotated");
    let archives = (1..files).rev().map(|generation| log.with_added_extension(generation.to_string()));
    let stored = archives.chain([log.clone()]).map(fs_err::read_to_string).collect::<io::Result<String>>()?;
    let lines = stored.lines().map(str::parse::<usize>).collect::<Result<Vec<_>, _>>()?;
    assert!(lines.is_sorted_by(|line, next| line < next) && lines.len() > LINES / 2, "{} of {LINES} lines are left", lines.len());
    Ok(())
}
