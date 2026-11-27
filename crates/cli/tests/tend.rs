#![cfg(target_os = "macos")]

use core::iter;
use std::ffi::OsString;
use std::fs::Permissions;
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Output};

use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_planner::docker::endpoint;
use zirbana_types::Os;

fn tended(home: &Path) -> io::Result<Output> { Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("tend").env("HOME", home).env_remove("ZIRBANA_LOG").output() }

fn plist(label: &str, keys: &str) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{label}</string>\n{keys}</dict>\n</plist>\n")
}

const EIGHT_BYTES: &str = "\t<key>ZirbanaLogsMaxSize</key>\n\t<integer>8</integer>\n";

#[test]
fn a_sweep_where_docker_does_not_run_rotates_and_removes_logs_and_copies_and_exits_zero() -> io::Result<()> {
    let listed = |folder: &Path| -> io::Result<Vec<OsString>> {
        let mut names = fs_err::read_dir(folder)?.map(|entry| entry.map(|found| found.file_name())).collect::<io::Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    };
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
    assert_eq!((ExitCode::try_from(output.status), output.stdout.is_empty(), stderr.is_empty()), (Ok(ExitCode::Ok), true, true), "a Docker that does not run is no failure: {stderr}");
    assert_eq!(rotated, ["after\n", "0123456789\n", "one\n", "two\n", "three\n"], "copied to `.1` and truncated in place under the open handle, `.1` to `.3` moved up");
    assert_eq!(fs_err::read_to_string(logs.join("zirbana.zirbana-trial-cli.local.manual.log"))?, "12345678", "a log at its limit stays as it is");
    let left = iter::chain(["session.log", "zirbana.zirbana-trial-cli.local.manual.log"].map(str::to_owned), writer_logs).map(OsString::from).collect::<Vec<_>>();
    assert_eq!(listed(&logs)?, left, "the unnamed daemon's logs go, every other file stays");
    assert_eq!(listed(&engine)?, [".staged", "1.5.0"].map(OsString::from), "the copy no job names goes, and a staged folder is no copy");
    Ok(())
}

#[test]
fn a_docker_socket_refusing_its_user_fails_naming_it_after_the_trims_own_failure() -> io::Result<()> {
    let home = TempDir::new()?;
    let (agents, logs, socket) = (home.path().join("Library/LaunchAgents"), home.path().join(".zirbana/logs"), endpoint(Os::Macos, home.path()));
    for place in [agents.as_path(), logs.as_path(), socket.parent().unwrap_or_else(|| home.path())] {
        fs_err::create_dir_all(place)?;
    }
    fs_err::write(agents.join("zirbana.zirbana-trial-cli.local.locked.plist"), plist("zirbana.zirbana-trial-cli.local.locked", EIGHT_BYTES))?;
    let log = logs.join("zirbana.zirbana-trial-cli.local.locked.log");
    fs_err::write(&log, "0123456789\n")?;
    fs_err::set_permissions(&log, Permissions::from_mode(0o444))?;
    let _listening = UnixListener::bind(&socket)?;
    fs_err::set_permissions(&socket, Permissions::from_mode(0o000))?;
    let output = tended(home.path())?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines = stderr.lines().collect::<Vec<_>>();
    assert_eq!((ExitCode::try_from(output.status), output.stdout.is_empty(), lines.len()), (Ok(ExitCode::NoPerm), true, 2), "both failures, each on a line of its own: {stderr}");
    assert!(lines.first().is_some_and(|line| line.starts_with("error: ") && line.contains("zirbana.zirbana-trial-cli.local.locked.log")), "the trim's failure first, naming its log: {stderr}");
    assert!(lines.last().is_some_and(|line| line.contains("could not reach") && socket.to_str().is_some_and(|path| line.contains(path))), "the socket's refusal after it, naming the socket: {stderr}");
    Ok(())
}

#[test]
fn a_user_sweep_with_no_home_is_refused_as_usage() -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("tend").env_remove("HOME").env_remove("ZIRBANA_LOG").output()?;
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Usage), "a user sweep names the home it sweeps: {}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}
