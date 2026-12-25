use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;

use jiff::Timestamp;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana_machine::files::Entry;
use zirbana_service_manager::supervision::{Logs, Scope};
use zirbana_service_manager::{LogEntry, Manager, Service, Severity};

use super::fixtures::{PREFIX, first, services, sync};

// --- [FIXTURES] ------------------------------------------------------------------------

const FULL: u64 = 1 << 20;

const LIMIT: Logs = Logs { max_size: NonZero::new(FULL).unwrap(), max_files: NonZero::<u32>::MIN };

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
    services.rotate_logs(PREFIX, Scope::User).await.map_err(first)?;
    fs_err::read_dir(folder)?
        .map(|file| {
            let file = file?;
            Ok((file.file_name().into_string().map_err(|name| format!("{} is not UTF-8", name.display()))?, file.metadata()?.len()))
        })
        .collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::at_its_limit(Some(LIMIT), &[("example.sync.log", FULL)], &[("example.sync.log", FULL)])]
#[case::below_the_default_limit(None, &[("example.sync.log", FULL + 1)], &[("example.sync.log", FULL + 1)])]
#[case::past_its_limit_and_count(Some(LIMIT), &[("example.sync.log", FULL + 1), ("example.sync.log.1", 1)], &[("example.sync.log", 0)])]
#[case::three_files(
    Some(Logs { max_files: NonZero::<u32>::MIN.saturating_add(2), ..LIMIT }),
    &[("example.sync.log", FULL + 1), ("example.sync.log.1", 12), ("example.sync.log.2", 10), ("example.sync.log.3", 8)],
    &[("example.sync.log", 0), ("example.sync.log.1", FULL + 1), ("example.sync.log.2", 12)]
)]
#[case::sparse_generations(
    Some(Logs { max_files: NonZero::<u32>::MAX, ..LIMIT }),
    &[("example.sync.log", FULL + 1), ("example.sync.log.2", 2), ("example.sync.log.4294967293", 3), ("example.sync.log.4294967295", 4)],
    &[("example.sync.log", 0), ("example.sync.log.1", FULL + 1), ("example.sync.log.3", 2), ("example.sync.log.4294967294", 3)]
)]
#[case::removed_services_beside_unrelated_files(
    Some(LIMIT),
    &[("example.sync.log", 1), ("example.old.log", 1), ("example.gone.log.2", 1), ("example.sync-old.log", 1), ("example.old.log.01", 1), ("example.old.log.4294967296", 1), ("session.log", 1)],
    &[("example.sync.log", 1), ("example.old.log.01", 1), ("example.old.log.4294967296", 1), ("session.log", 1)]
)]
#[tokio::test]
async fn rotation_keeps_the_newest_logs_of_each_installed_service(#[case] logs: Option<Logs>, #[case] written: &[(&str, u64)], #[case] kept: &[(&str, u64)]) -> Result<(), Box<dyn Error>> {
    assert_eq!(rotated(logs, written).await?, kept.iter().map(|&(name, length)| (name.to_owned(), length)).collect());
    Ok(())
}

#[rstest]
#[case::text(json!("<4>started"), "<4>started")]
#[case::bytes_of_a_field_that_is_no_text(json!([104, 105, 27, 255]), "hi\u{1b}\u{fffd}")]
#[case::field_stated_twice(json!(["first", [115, 101, 99]]), "first\nsec")]
#[case::field_past_the_size_limit(Value::Null, "")]
fn a_journal_entry_keeps_its_message_in_each_form_systemd_writes(#[case] message: Value, #[case] want: &str) {
    let entry = json!({"MESSAGE": message, "PRIORITY": "4", "_PID": "4242", "__REALTIME_TIMESTAMP": "1766534400000001", "_HOSTNAME": "box"});
    let read = entry.as_object().cloned().map(LogEntry::from);
    let at = Timestamp::constant(1_766_534_400, 1_000);
    assert_eq!(read, Some(LogEntry { message: want.to_owned(), at: Some(at), severity: Some(Severity::Warning), pid: NonZero::new(4_242) }));
}
