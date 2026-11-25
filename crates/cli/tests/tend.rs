//! `zirbana tend`, run as the built binary under a home of its own on a Mac, whose engine endpoint holds no Docker: the sweep fails reading Docker
//! with the status of an unavailable service and prints nothing, and still trims the engine's folder, so an empty home stays empty and a held one
//! has its logs rotated and removed and its unnamed copies removed, and a failure of the trim is reported beside Docker's (`DESIGN.md` section
//! 08.5, decisions 236, 241, 252, 485, and 486).
//!
//! On Linux the endpoint is the system's own socket, so a case there would sweep the host, and the live case `tend_sweeps_this_computer` holds it.

#![cfg(target_os = "macos")]

use core::iter;
use std::ffi::OsString;
use std::fs::Permissions;
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Output};

use sysexits::ExitCode;
use tempfile::TempDir;

/// What `tend` ended with under a home.
fn tended(home: &Path) -> io::Result<Output> { Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("tend").env("HOME", home).env_remove("ZIRBANA_LOG").output() }

/// Each entry of a folder by its name, in byte order.
fn listed(folder: &Path) -> io::Result<Vec<OsString>> {
    let mut names = fs_err::read_dir(folder)?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

#[test]
fn a_sweep_whose_docker_does_not_answer_exits_unavailable_and_changes_nothing() -> io::Result<()> {
    let home = TempDir::new()?;
    let output = tended(home.path())?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.is_empty(), stderr.starts_with("error: ") && stderr.lines().count() == 1, listed(home.path())?),
        (Ok(ExitCode::Unavailable), true, true, Vec::new()),
        "the status of an unavailable service, no output, one error line, and an empty home: {stderr}"
    );
    Ok(())
}

/// Decision 251: a machine's system timer runs `tend --system`, which reads no home and sweeps `/var/lib/zirbana`, here a folder this computer
/// lacks beside a system Docker that does not answer, and a sweep of neither a home nor `--system` is refused as usage before any sweep.
#[test]
fn a_system_sweep_needs_no_home_where_a_user_sweep_needs_one() -> io::Result<()> {
    let swept = |arguments: &[&str]| Command::new(env!("CARGO_BIN_EXE_zirbana")).args(arguments).env_remove("HOME").env_remove("ZIRBANA_LOG").output();
    let (system, user) = (swept(&["tend", "--system"])?, swept(&["tend"])?);
    assert_eq!(
        (ExitCode::try_from(system.status), ExitCode::try_from(user.status)),
        (Ok(ExitCode::Unavailable), Ok(ExitCode::Usage)),
        "`--system`: {}, no home: {}",
        String::from_utf8_lossy(&system.stderr),
        String::from_utf8_lossy(&user.stderr)
    );
    Ok(())
}

/// A property list of a label with these keys after it.
fn plist(label: &str, keys: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{label}</string>\n{keys}</dict>\n</plist>\n")
}

/// The key of a log's limit of 8 bytes.
const EIGHT_BYTES: &str = "\t<key>ZirbanaLogsMaxSize</key>\n\t<integer>8</integer>\n";

/// A login daemon's property list holding a limit of 8 bytes beside its log of 11 held open for appending and its four rotated files, a manual
/// daemon's list in the engine's `daemons` folder beside its log at that limit, the logs of a daemon no file names beside the session process's
/// own, the copy the timer runs, a copy no job names, and a folder a write by rename stages: the log is copied to `.1` and emptied in place, so the
/// open handle's next line starts it, `.1` to `.3` move up one and `.4` falls away, the manual daemon's log stays, the unnamed daemon's logs and
/// copy go, and every other file stays.
#[test]
fn a_sweep_whose_docker_does_not_answer_still_rotates_and_removes_logs_and_copies() -> io::Result<()> {
    let home = TempDir::new()?;
    let (agents, folder) = (home.path().join("Library/LaunchAgents"), home.path().join(".zirbana"));
    let (logs, engine) = (folder.join("logs"), folder.join("engine"));
    for place in [&agents, &logs, &folder.join("daemons"), &engine.join("0.0.1-trial"), &engine.join("1.5.0"), &engine.join(".staged")] {
        fs_err::create_dir_all(place)?;
    }
    let kept = engine.join("1.5.0/zirbana");
    let runs = format!("\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{}</string>\n\t\t<string>tend</string>\n\t</array>\n", kept.display());
    for (file, text) in [
        (agents.join("zirbana.zirbana-trial-cli.local.writer.plist"), plist("zirbana.zirbana-trial-cli.local.writer", EIGHT_BYTES)),
        (agents.join("zirbana.tend.plist"), plist("zirbana.tend", &runs)),
        (folder.join("daemons/zirbana.zirbana-trial-cli.local.manual.plist"), plist("zirbana.zirbana-trial-cli.local.manual", EIGHT_BYTES)),
        (kept, "the engine the timer runs".to_owned()),
        (engine.join("0.0.1-trial/zirbana"), "an engine no job names".to_owned()),
    ] {
        fs_err::write(file, text)?;
    }
    for (file, text) in [
        ("zirbana.zirbana-trial-cli.local.writer.log", "0123456789\n"),
        ("zirbana.zirbana-trial-cli.local.writer.log.1", "one\n"),
        ("zirbana.zirbana-trial-cli.local.writer.log.2", "two\n"),
        ("zirbana.zirbana-trial-cli.local.writer.log.3", "three\n"),
        ("zirbana.zirbana-trial-cli.local.writer.log.4", "four\n"),
        ("zirbana.zirbana-trial-cli.local.manual.log", "12345678"),
        ("zirbana.zirbana-trial-cli.local.gone.log", "gone\n"),
        ("zirbana.zirbana-trial-cli.local.gone.log.3", "gone\n"),
        ("session.log", "the session process\n"),
    ] {
        fs_err::write(logs.join(file), text)?;
    }
    let mut writer = fs_err::OpenOptions::new().append(true).open(logs.join("zirbana.zirbana-trial-cli.local.writer.log"))?;
    let output = tended(home.path())?;
    writer.write_all(b"after\n")?;
    let writer_logs = ["", ".1", ".2", ".3", ".4"].map(|number| format!("zirbana.zirbana-trial-cli.local.writer.log{number}"));
    let rotated = writer_logs.iter().map(|file| fs_err::read_to_string(logs.join(file))).collect::<io::Result<Vec<_>>>()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.is_empty(), stderr.lines().count()), (Ok(ExitCode::Unavailable), true, 1), "Docker's failure alone: {stderr}");
    assert_eq!(rotated, ["after\n", "0123456789\n", "one\n", "two\n", "three\n"], "decision 236: copied to `.1` and truncated in place under the open handle, `.1` to `.3` moved up");
    assert_eq!(fs_err::read_to_string(logs.join("zirbana.zirbana-trial-cli.local.manual.log"))?, "12345678", "decision 485: a log at its limit stays as it is");
    let left = iter::chain(["session.log", "zirbana.zirbana-trial-cli.local.manual.log"].map(str::to_owned), writer_logs).map(OsString::from).collect::<Vec<_>>();
    assert_eq!(listed(&logs)?, left, "decision 486: the unnamed daemon's logs go, every other file stays");
    assert_eq!(listed(&engine)?, [".staged", "1.5.0"].map(OsString::from), "decision 241: the copy no job names goes, and a staged folder is no copy");
    Ok(())
}

/// A log the sweep cannot rotate fails the trim, which is reported beside Docker's failure, naming that log (decision 252).
#[test]
fn a_sweep_reports_the_failure_of_its_trim_beside_docker_s() -> io::Result<()> {
    let home = TempDir::new()?;
    let (agents, logs) = (home.path().join("Library/LaunchAgents"), home.path().join(".zirbana/logs"));
    for place in [&agents, &logs] {
        fs_err::create_dir_all(place)?;
    }
    fs_err::write(agents.join("zirbana.zirbana-trial-cli.local.locked.plist"), plist("zirbana.zirbana-trial-cli.local.locked", EIGHT_BYTES))?;
    let log = logs.join("zirbana.zirbana-trial-cli.local.locked.log");
    fs_err::write(&log, "0123456789\n")?;
    fs_err::set_permissions(&log, Permissions::from_mode(0o444))?;
    let output = tended(home.path());
    fs_err::set_permissions(&log, Permissions::from_mode(0o644))?;
    let output = output?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines = stderr.lines().collect::<Vec<_>>();
    assert_eq!((output.stdout.is_empty(), lines.len()), (true, 2), "both failures, each on a line of its own: {stderr}");
    assert!(lines.first().is_some_and(|line| line.starts_with("error: ") && line.contains("zirbana.zirbana-trial-cli.local.locked.log")), "the trim's failure first, naming its log: {stderr}");
    Ok(())
}
