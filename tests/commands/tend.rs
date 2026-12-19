#![cfg(target_os = "macos")]

use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_docker::endpoint;
use zirbana_document::Os;
use zirbana_plan::{EngineHome, Own, Subfolder, kept};

// --- [CONSTANTS] -----------------------------------------------------------------------

const EIGHT_BYTES_FIVE_FILES: &str = "\t<key>ZirbanaLogsMaxFiles</key>\n\t<integer>5</integer>\n\t<key>ZirbanaLogsMaxSize</key>\n\t<integer>8</integer>\n";

const WRITER: &str = "zirbana.zirbana-trial-cli.local.writer";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn tended(home: &Path) -> io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_zirbana"))
        .arg("tend")
        .env("HOME", home)
        .env_remove("DOCKER_CONTEXT")
        .env("DOCKER_HOST", format!("unix://{}", endpoint(Os::Macos, EngineHome::User(home)).display()))
        .env_remove("ZIRBANA_LOG")
        .output()
}

fn plist(label: &str, keys: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{label}</string>\n{keys}</dict>\n</plist>\n")
}

fn listed(folder: &Path) -> io::Result<BTreeSet<PathBuf>> { fs_err::read_dir(folder)?.map(|entry| entry.map(|found| found.path())).collect() }

// --- [TRIM]

#[test]
fn a_sweep_where_docker_does_not_run_rotates_and_removes_logs_and_copies_and_exits_zero() -> io::Result<()> {
    let home = TempDir::new()?;
    let (agents, folder) = (home.path().join("Library/LaunchAgents"), home.path().join(".zirbana"));
    let (logs, engine) = (folder.join("logs"), folder.join("engine"));
    [&agents, &logs, &folder.join("daemons"), &engine.join("0.0.1-trial"), &engine.join("1.5.0"), &engine.join(".staged")].into_iter().try_for_each(fs_err::create_dir_all)?;
    let copy = engine.join("1.5.0/zirbana");
    let runs = format!("\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{}</string>\n\t\t<string>tend</string>\n\t</array>\n", copy.display());
    [
        (agents.join("zirbana.zirbana-trial-cli.local.writer.plist"), plist("zirbana.zirbana-trial-cli.local.writer", EIGHT_BYTES_FIVE_FILES)),
        (agents.join("zirbana.tend.plist"), plist("zirbana.tend", &runs)),
        (folder.join("daemons/zirbana.zirbana-trial-cli.local.manual.plist"), plist("zirbana.zirbana-trial-cli.local.manual", "\t<key>ZirbanaLogsMaxSize</key>\n\t<integer>8</integer>\n")),
        (copy, "the engine the timer runs".to_owned()),
        (engine.join("0.0.1-trial/zirbana"), "an engine no job names".to_owned()),
    ]
    .into_iter()
    .try_for_each(|(file, text)| fs_err::write(file, text))?;
    [
        ("zirbana.zirbana-trial-cli.local.writer.log", "0123456789\n"),
        ("zirbana.zirbana-trial-cli.local.writer.log.1", "one\n"),
        ("zirbana.zirbana-trial-cli.local.writer.log.2", "two\n"),
        ("zirbana.zirbana-trial-cli.local.writer.log.3", "three\n"),
        ("zirbana.zirbana-trial-cli.local.writer.log.4", "four\n"),
        ("zirbana.zirbana-trial-cli.local.manual.log", "123456789"),
        ("zirbana.zirbana-trial-cli.local.manual.log.1", "previous\n"),
        ("zirbana.zirbana-trial-cli.local.gone.log", "gone\n"),
        ("zirbana.zirbana-trial-cli.local.gone.log.3", "gone\n"),
        ("session.log", "the session process\n"),
    ]
    .into_iter()
    .try_for_each(|(file, text)| fs_err::write(logs.join(file), text))?;
    let mut writer = fs_err::OpenOptions::new().append(true).open(logs.join(format!("{WRITER}.log")))?;
    let output = tended(home.path())?;
    writer.write_all(b"after\n")?;
    let writer_logs = ["", ".1", ".2", ".3", ".4"].map(|number| format!("{WRITER}.log{number}"));
    let rotated = writer_logs.iter().map(|file| fs_err::read_to_string(logs.join(file))).collect::<io::Result<Vec<_>>>()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.is_empty(), stderr.is_empty()), (Ok(ExitCode::Ok), true, true), "a Docker that does not run is no failure: {stderr}");
    assert_eq!(rotated, ["after\n", "0123456789\n", "one\n", "two\n", "three\n"], "copied to `.1` and truncated in place under the open handle, `.1` to `.3` moved up");
    assert_eq!(fs_err::metadata(logs.join("zirbana.zirbana-trial-cli.local.manual.log"))?.len(), 0, "the default keeps the active file alone");
    let left = iter::chain(["session.log", "zirbana.zirbana-trial-cli.local.manual.log"], writer_logs.iter().map(String::as_str));
    let left = left.map(|file| logs.join(file)).collect::<BTreeSet<_>>();
    assert_eq!(listed(&logs)?, left, "the unnamed daemon's logs and the manual job's old backup go");
    assert_eq!(listed(&engine)?, BTreeSet::from([engine.join(".staged"), engine.join("1.5.0")]), "the copy no job names goes, and a staged folder is no copy");
    Ok(())
}

#[test]
fn a_sweep_removes_each_root_whose_folder_is_gone_and_each_staging_file_older_than_the_previous_sweep() -> io::Result<()> {
    let home = TempDir::new()?;
    let (standing, deleted) = (home.path().join("standing"), home.path().join("deleted"));
    let roots = kept(EngineHome::User(home.path()), Own::In(Subfolder::Roots));
    let (held, gone) = (kept(EngineHome::User(home.path()), Own::Root { root: &standing }), kept(EngineHome::User(home.path()), Own::Root { root: &deleted }));
    let (left, writing) = (roots.join(".tmpLeft00"), roots.join(".tmpWrite0"));
    fs_err::create_dir_all(&roots)?;
    fs_err::create_dir_all(&standing)?;
    [(&held, &standing), (&gone, &deleted), (&left, &standing), (&writing, &standing)].into_iter().try_for_each(|(entry, root)| fs_err::write(entry, root.as_os_str().as_encoded_bytes()))?;
    let stale = fs_err::OpenOptions::new().write(true).open(&left)?;
    stale.set_modified(SystemTime::UNIX_EPOCH + Duration::from_hours(489_996))?;
    let output = tended(home.path())?;
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Ok), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(listed(&roots)?, BTreeSet::from([held, writing]), "a deleted folder's root goes, and a staging file last written 2025-11-24");
    Ok(())
}

// --- [LOCK]

#[test]
fn a_sweep_while_another_holds_the_lock_leaves_the_folder_to_it_and_exits_zero() -> io::Result<()> {
    let home = TempDir::new()?;
    let (agents, logs) = (home.path().join("Library/LaunchAgents"), home.path().join(".zirbana/logs"));
    [&agents, &logs].into_iter().try_for_each(fs_err::create_dir_all)?;
    fs_err::write(agents.join(format!("{WRITER}.plist")), plist(WRITER, EIGHT_BYTES_FIVE_FILES))?;
    fs_err::write(logs.join(format!("{WRITER}.log")), "0123456789\n")?;
    let first = logs.join(format!("{WRITER}.log.1"));
    let lock = fs_err::OpenOptions::new().create(true).truncate(false).write(true).open(kept(EngineHome::User(home.path()), Own::TendLock))?;
    lock.lock()?;
    let held = tended(home.path())?;
    let rotated_while_held = fs_err::exists(&first)?;
    lock.unlock()?;
    let freed = tended(home.path())?;
    let (stderr, rotated_once_free) = (String::from_utf8_lossy(&held.stderr), fs_err::exists(&first)?);
    assert_eq!((ExitCode::try_from(held.status), stderr.is_empty(), rotated_while_held), (Ok(ExitCode::Ok), true, false), "a held lock leaves the log: {stderr}");
    assert_eq!((ExitCode::try_from(freed.status), rotated_once_free), (Ok(ExitCode::Ok), true), "the same folder rotates once the lock is free");
    Ok(())
}

// --- [FAILURES]

#[test]
fn a_trim_failure_and_an_unusable_docker_socket_fail_the_sweep_in_that_order_whatever_the_user() -> io::Result<()> {
    let home = TempDir::new()?;
    let (agents, logs, socket) = (home.path().join("Library/LaunchAgents"), home.path().join(".zirbana/logs"), endpoint(Os::Macos, EngineHome::User(home.path())));
    let fourth = logs.join(format!("{WRITER}.log.4"));
    [agents.as_path(), fourth.as_path(), socket.parent().unwrap_or_else(|| home.path())].into_iter().try_for_each(fs_err::create_dir_all)?;
    fs_err::write(agents.join(format!("{WRITER}.plist")), plist(WRITER, EIGHT_BYTES_FIVE_FILES))?;
    fs_err::write(logs.join(format!("{WRITER}.log")), "0123456789\n")?;
    fs_err::write(logs.join(format!("{WRITER}.log.3")), "three\n")?;
    fs_err::os::unix::fs::symlink(&socket, &socket)?;
    let output = tended(home.path())?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines = stderr.lines().collect::<Vec<_>>();
    let named = |line: &str, path: &Path| path.to_str().is_some_and(|text| line.contains(text));
    let trim = lines.first().is_some_and(|line| line.starts_with("error: ") && named(line, &fourth));
    let unreached = lines.last().is_some_and(|line| named(line, &socket));
    assert_eq!((ExitCode::try_from(output.status), output.stdout.is_empty(), lines.len()), (Ok(ExitCode::IoErr), true, 2), "each failure on a line: {stderr}");
    assert_eq!((trim, unreached), (true, true), "the trim's `.3` refused onto the folder `.4` first, the looping socket after it: {stderr}");
    Ok(())
}

#[test]
fn a_user_sweep_with_no_home_is_refused_as_usage() -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("tend").env_remove("HOME").env_remove("ZIRBANA_LOG").output()?;
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Usage), "a user sweep names the home it sweeps: {}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}
