use std::io::{self, BufRead as _, BufReader, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Stdio};
use std::thread;

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_plan::{EngineHome, Own, kept};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[rstest]
#[case::past_its_timeout(r#", timeout: "5s""#, None, "error: `plan` passed the backend's `timeout` of 5s, so it stopped waiting on each call it held and started no other\n")]
#[case::at_an_interrupt_with_no_timeout_stated("", Some(Signal::INT), "error: `plan` took `INT`, so it stopped waiting on each call it held and started no other\n")]
#[case::at_a_termination_with_no_timeout_stated("", Some(Signal::TERM), "error: `plan` took `TERM`, so it stopped waiting on each call it held and started no other\n")]
fn a_plan_whose_guest_listing_never_answers_ends_as_a_temporary_failure_and_ends_the_listing(#[case] timeout: &str, #[case] sent: Option<Signal>, #[case] stderr: &str) -> io::Result<()> {
    let (root, home) = (TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?, TempDir::new()?);
    let (limactl, held, never) = (kept(EngineHome::User(home.path()), Own::Limactl), home.path().join("held"), home.path().join("never"));
    fs_err::create_dir_all(kept(EngineHome::User(home.path()), Own::Guest))?;
    fs_err::create_dir_all(limactl.parent().ok_or(io::ErrorKind::NotFound)?)?;
    let made = Command::new("mkfifo").arg(&held).arg(&never).status()?;
    fs_err::write(&limactl, format!("#!/bin/sh\nexec 3>'{}'\necho \"$$\" >&3\nread answer < '{}'\n", held.display(), never.display()))?;
    fs_err::set_permissions(&limactl, std::fs::Permissions::from_mode(0o755))?;
    fs_err::write(root.path().join("backend.ts"), format!(r#"export default {{ schema: "{}", backend: "tools"{timeout} }};"#, env!("CARGO_PKG_VERSION")))?;
    let engine = Command::new(env!("CARGO_BIN_FILE_ZIRBANA_CLI_zirbana"))
        .arg("plan")
        .current_dir(root.path())
        .env("HOME", home.path())
        .env_remove("ZIRBANA_LOG")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = Pid::from_child(&engine);
    let (output, listing, rest) = thread::scope(|scope| -> io::Result<_> {
        let waited = scope.spawn(|| {
            let output = engine.wait_with_output();
            fs_err::OpenOptions::new().write(true).open(&held).map(drop).and(output)
        });
        let mut reader = BufReader::new(fs_err::File::open(&held)?);
        let mut listing = String::new();
        reader.read_line(&mut listing)?;
        if let Some(signal) = sent.filter(|_| !listing.is_empty()) {
            kill_process(pid, signal)?;
        }
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest)?;
        Ok((waited.join().map_err(|_| io::Error::other("the engine's waiter panicked"))??, listing, rest))
    })?;
    assert_eq!(
        (made.success(), listing.ends_with('\n'), ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).into_owned(), output.stdout, rest),
        (true, true, Ok(ExitCode::TempFail), stderr.to_owned(), Vec::new(), Vec::new()),
        "the guest listing started, held its end of `held` open, and never answered, so the run ended by what ended it, and its end of `held` closed with it"
    );
    Ok(())
}
