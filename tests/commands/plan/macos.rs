use core::assert_matches;
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use rstest::rstest;
use rustix::fs::{Mode, OFlags, open};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_document::host::paths::{EngineHome, Location};

use super::super::{Process, until};
use super::Project;

// --- [CANCELLATION] --------------------------------------------------------------------

#[rstest]
#[case::deadline(r#", timeout: "5s""#, None, "passed the backend's `timeout` of 5s")]
#[case::interrupt("", Some(Signal::INT), "took `INT`")]
#[case::termination("", Some(Signal::TERM), "took `TERM`")]
fn cancelling_a_plan_ends_the_outstanding_lima_listing(#[case] timeout: &str, #[case] signal: Option<Signal>, #[case] cause: &str) -> io::Result<()> {
    let project = Project::new(&format!(r#"export default {{ schema: "<version>", backend: "tools"{timeout} }};"#))?;
    let home = EngineHome::User(project.home.path());
    let limactl = home.path(Location::Limactl);
    fs_err::create_dir_all(home.path(Location::Guest))?;
    fs_err::create_dir_all(limactl.parent().ok_or(ErrorKind::NotFound)?)?;
    let exchange = TempDir::new()?;
    let requests = exchange.path().join("requests");
    let reply = exchange.path().join("reply");
    let made = Command::new("/usr/bin/mkfifo").arg(&reply).output()?;
    assert_eq!(made.status.code(), Some(0), "make the Lima reply pipe: {}", String::from_utf8_lossy(&made.stderr));
    fs_err::write(&limactl, "#!/bin/sh\nprintf '%s\\n' \"$$\" \"$@\" >> \"$LIMA_REQUESTS\"\nexec /bin/cat \"$LIMA_REPLY\"\n")?;
    fs_err::set_permissions(&limactl, std::fs::Permissions::from_mode(0o700))?;
    let writer = || open(&reply, OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty());
    assert_matches!(writer(), Err(Errno::NXIO), "the reply pipe has no reader before the listing");
    let mut engine = Process::start(project.command(&["plan", "--json"]).env_remove("DOCKER_HOST").env("LIMA_REQUESTS", &requests).env("LIMA_REPLY", &reply), Some(tempfile::tempfile()?))?;

    let request = until(
        || match fs_err::read_to_string(&requests) {
            Ok(seen) => Ok((seen.ends_with('\n') && seen.lines().count() >= 5).then_some(seen)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        },
        "a complete Lima listing request",
    )?;
    let (pid, arguments) = request.split_once('\n').ok_or(ErrorKind::InvalidData)?;
    assert_eq!(arguments.lines().collect::<Vec<_>>(), ["list", "--format", "json", "zirbana"], "the argument vector of the outstanding Lima command");
    let listing = Pid::from_raw(pid.parse().map_err(io::Error::other)?).ok_or(ErrorKind::InvalidData)?;
    let unanswered = until(
        || match writer() {
            Err(Errno::NXIO) => Ok(None),
            answer => answer.map(Some).map_err(Into::into),
        },
        "Lima to open the reply pipe",
    )?;
    test_kill_process(listing)?;
    signal.map(|signal| kill_process(Pid::from_child(&engine.child), signal)).transpose()?;

    let output = engine.output()?;
    let diagnostic = format!("error: `plan` {cause}, so it stopped waiting on each call it held and started no other\n");
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).as_ref(), output.stdout.as_slice()),
        (Ok(ExitCode::TempFail), diagnostic.as_str(), b"".as_slice()),
        "the plan's actual exit before Lima supplies a reply",
    );
    until(
        || match test_kill_process(listing) {
            Err(Errno::SRCH) => Ok(Some(())),
            Err(error) => Err(error.into()),
            Ok(()) => Ok(None),
        },
        "the cancelled Lima process to exit",
    )?;
    assert_matches!(writer(), Err(Errno::NXIO), "cancellation releases the listing's read end while the reply remains unwritten");
    drop(unanswered);
    assert_eq!(fs_err::read_to_string(&requests)?, request, "cancellation starts no second Lima command");
    project.assert_project_unchanged()
}
