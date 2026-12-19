use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use rstest::rstest;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_plan::{EngineHome, Own, kept};

use super::super::{Process, until};

#[rstest]
#[case::past_its_timeout(r#", timeout: "5s""#, None, "error: `plan` passed the backend's `timeout` of 5s, so it stopped waiting on each call it held and started no other\n")]
#[case::at_an_interrupt_with_no_timeout_stated("", Some(Signal::INT), "error: `plan` took `INT`, so it stopped waiting on each call it held and started no other\n")]
#[case::at_a_termination_with_no_timeout_stated("", Some(Signal::TERM), "error: `plan` took `TERM`, so it stopped waiting on each call it held and started no other\n")]
fn a_plan_whose_guest_listing_never_answers_ends_as_a_temporary_failure_and_ends_the_listing(#[case] timeout: &str, #[case] sent: Option<Signal>, #[case] stderr: &str) -> io::Result<()> {
    let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, TempDir::new_in("/tmp")?);
    let (limactl, ready) = (kept(EngineHome::User(home.path()), Own::Limactl), home.path().join("listing"));
    fs_err::create_dir_all(kept(EngineHome::User(home.path()), Own::Guest))?;
    fs_err::create_dir_all(limactl.parent().ok_or(ErrorKind::NotFound)?)?;
    fs_err::write(&limactl, "#!/bin/sh\nprintf '%s %s\\n' \"$$\" \"$*\" > \"$ZIRBANA_TRIAL_LISTING\"\nexec /bin/sleep 60\n")?;
    fs_err::set_permissions(&limactl, std::fs::Permissions::from_mode(0o755))?;
    fs_err::write(root.path().join("backend.ts"), format!(r#"export default {{ schema: "{}", backend: "tools"{timeout} }};"#, env!("CARGO_PKG_VERSION")))?;
    let mut engine = Process::start(
        Command::new(env!("CARGO_BIN_EXE_zirbana"))
            .arg("plan")
            .current_dir(&root)
            .env("HOME", home.path())
            .env("DOCKER_CONFIG", home.path().join(".docker"))
            .env("ZIRBANA_TRIAL_LISTING", &ready)
            .env_remove("DOCKER_HOST")
            .env_remove("DOCKER_CONTEXT")
            .env_remove("ZIRBANA_LOG"),
        Some(tempfile::tempfile()?),
    )?;
    let listing = until(
        || match fs_err::read_to_string(&ready) {
            Ok(started) => Ok(started.strip_suffix('\n').map(str::to_owned)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        },
        "limactl's listing",
    )?;
    let (listing, command) = listing.split_once(' ').ok_or(ErrorKind::InvalidData)?;
    assert_eq!(command, "list --json zirbana");
    let listing = Pid::from_raw(listing.parse().map_err(io::Error::other)?).ok_or(ErrorKind::InvalidData)?;
    sent.map(|signal| kill_process(Pid::from_child(&engine.child), signal)).transpose()?;
    let output = engine.output()?;
    until(
        || match test_kill_process(listing) {
            Err(Errno::SRCH) => Ok(Some(())),
            Err(error) => Err(error.into()),
            Ok(()) => Ok(None),
        },
        "the Lima listing to exit",
    )?;
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).as_ref(), output.stdout.as_slice()),
        (Ok(ExitCode::TempFail), stderr, b"".as_slice()),
        "the blocked guest listing exits with the interrupted plan"
    );
    Ok(())
}
