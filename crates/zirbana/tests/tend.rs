//! `zirbana tend`, run as the built binary under a home of its own on a Mac, whose engine endpoint holds no Docker: the sweep fails reading Docker
//! with the status of an unavailable service, prints nothing, and makes nothing under the home (`DESIGN.md` section 08.5, decision 252).
//!
//! On Linux the endpoint is the system's own socket, so a case there would sweep the host, and the live case `tend_sweeps_this_computer` holds it.

#![cfg(target_os = "macos")]

use std::ffi::OsString;
use std::io;
use std::process::Command;

use sysexits::ExitCode;
use tempfile::TempDir;

#[test]
fn a_sweep_whose_docker_does_not_answer_exits_unavailable_and_changes_nothing() -> io::Result<()> {
    let home = TempDir::new()?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("tend").env("HOME", home.path()).env_remove("ZIRBANA_LOG").output()?;
    let left = fs_err::read_dir(home.path())?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<OsString>>>()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.is_empty(), stderr.starts_with("error: "), left),
        (Ok(ExitCode::Unavailable), true, true, Vec::new()),
        "the status of an unavailable service, no output, one error line, and an empty home: {stderr}"
    );
    Ok(())
}
