//! `zirbana tend`, run as the built binary under a home of its own on a Mac, whose engine endpoint holds no Docker: the sweep fails reading Docker
//! with the status of an unavailable service and prints nothing, and still trims the engine's folder, so an empty home stays empty and a held one
//! has its logs rotated and removed and its unnamed copies removed (`DESIGN.md` section 08.5, decisions 236, 241, 252, 485, and 486).
//!
//! On Linux the endpoint is the system's own socket, so a case there would sweep the host, and the live case `tend_sweeps_this_computer` holds it.

#![cfg(target_os = "macos")]

use std::ffi::OsString;
use std::io;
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
        (ExitCode::try_from(output.status), output.stdout.is_empty(), stderr.starts_with("error: "), listed(home.path())?),
        (Ok(ExitCode::Unavailable), true, true, Vec::new()),
        "the status of an unavailable service, no output, one error line, and an empty home: {stderr}"
    );
    Ok(())
}

/// A daemon's property list holding a limit of 8 bytes beside its log of 11 and its first rotated file, the logs of a daemon no file names beside
/// the session process's own, and a copy no job names: the log is copied to `.1` and emptied, `.1` moves to `.2`, the unnamed daemon's logs and
/// the copy go, and the session's log stays.
#[test]
fn a_sweep_whose_docker_does_not_answer_still_rotates_and_removes_logs_and_copies() -> io::Result<()> {
    let home = TempDir::new()?;
    let (agents, folder) = (home.path().join("Library/LaunchAgents"), home.path().join(".zirbana"));
    let logs = folder.join("logs");
    for place in [&agents, &logs, &folder.join("engine/0.0.1-trial")] {
        fs_err::create_dir_all(place)?;
    }
    let plist = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n",
        "\t<key>Label</key>\n\t<string>zirbana.zirbana-trial-cli.local.writer</string>\n",
        "\t<key>ZirbanaLogsMaxSize</key>\n\t<integer>8</integer>\n</dict>\n</plist>\n",
    );
    fs_err::write(agents.join("zirbana.zirbana-trial-cli.local.writer.plist"), plist)?;
    for (file, text) in [
        ("zirbana.zirbana-trial-cli.local.writer.log", "0123456789\n"),
        ("zirbana.zirbana-trial-cli.local.writer.log.1", "older\n"),
        ("zirbana.zirbana-trial-cli.local.gone.log", "gone\n"),
        ("zirbana.zirbana-trial-cli.local.gone.log.3", "gone\n"),
        ("session.log", "the session process\n"),
    ] {
        fs_err::write(logs.join(file), text)?;
    }
    fs_err::write(folder.join("engine/0.0.1-trial/zirbana"), b"an engine no job names")?;
    let output = tended(home.path())?;
    let read = |file: &str| fs_err::read_to_string(logs.join(file));
    let rotated = [read("zirbana.zirbana-trial-cli.local.writer.log")?, read("zirbana.zirbana-trial-cli.local.writer.log.1")?, read("zirbana.zirbana-trial-cli.local.writer.log.2")?];
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Unavailable), "Docker's failure is the sweep's status: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(rotated, [String::new(), "0123456789\n".to_owned(), "older\n".to_owned()], "decision 236: copied to `.1` and truncated in place, `.1` moved to `.2`");
    assert_eq!(
        listed(&logs)?,
        ["session.log", "zirbana.zirbana-trial-cli.local.writer.log", "zirbana.zirbana-trial-cli.local.writer.log.1", "zirbana.zirbana-trial-cli.local.writer.log.2"].map(OsString::from),
        "decision 486: the unnamed daemon's logs go, and the session's log stays"
    );
    assert_eq!(listed(&folder.join("engine"))?, Vec::<OsString>::new(), "decision 241: the copy no job names goes");
    Ok(())
}
