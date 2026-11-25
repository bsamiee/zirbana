//! Docker on a Linux computer (decisions 203 and 204, decision 43 of `docs/BRIEF.md`, and `docs/research/phase-05-plan.md` section 04.5): the
//! engine fetches Docker's install script at its pinned commit with its SHA-256 checked, runs it at the pinned Engine release, adds its user to
//! group `docker`, each step under `sudo` of its own and under `sudo -n` with no terminal, and runs itself again once under `sg docker -c` where
//! the socket refuses a process whose login predates that group.
//!
//! The script's arguments and the quoted `sg` command are the planner's, tested in `tests/src/access.rs`, and the script's fetch at its pin is
//! held by the guest case of `guest_starts_under_its_home.rs`. Its case of a socket no daemon listens on sits in `here.rs`. The guest case builds this binary
//! for Linux on this Mac's architecture through `support::musl`, starts a
//! fresh Lima guest of Ubuntu 26.10, `zirbana-trial-docker-linux`, under a `LIMA_HOME` of its own, and runs the case
//! `docker_answers_inside_a_guest` of that build there as the guest's user, who holds passwordless sudo, with no terminal. That case is ignored
//! on any other run, since it installs Docker on the computer that runs it. The guest is deleted on every path out of the case.

use std::ffi::OsStr;
use std::io::{self, BufRead as _, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::{env, thread};

use tempfile::TempDir;
use tokio::runtime::Builder;
use zirbana_drivers::docker::install::accessed;
use zirbana_drivers::docker::reached;
use zirbana_planner::access::{RELEASE, endpoint};
use zirbana_types::Os;

use crate::support::{musl, succeeded};

/// The guest.
const GUEST: &str = "zirbana-trial-docker-linux";

/// Words on one line, each escaped as a Rust string's characters, a line break among them.
fn escaped(words: impl IntoIterator<Item: AsRef<str>>) -> String { words.into_iter().map(|word| word.as_ref().escape_debug().to_string()).collect::<Vec<_>>().join(" ") }

#[test]
#[ignore = "It installs Docker on the computer that runs it, the guest of `docker_installs_on_a_fresh_linux_guest`"]
#[expect(clippy::disallowed_methods, reason = "The engine runs itself again with each word it was started with, which the process alone holds")]
fn docker_answers_inside_a_guest() -> io::Result<()> {
    let (arguments, runtime) = (env::args_os().skip(1).collect::<Vec<_>>(), Builder::new_current_thread().enable_all().build()?);
    writeln!(io::stdout(), "ran with {}", escaped(arguments.iter().map(|word| word.to_string_lossy())))?;
    let socket = endpoint(Os::Linux, Path::new("/"));
    if let Some(mut again) = runtime.block_on(accessed(&socket, &arguments)).map_err(io::Error::other)? {
        return Err(again.exec());
    }
    let version = runtime.block_on(reached(&socket).map_err(io::Error::other)?.version()).map_err(io::Error::other)?.version;
    writeln!(io::stdout(), "reached Docker {}", version.ok_or_else(|| io::Error::other("Docker named no version"))?)
}

/// A Lima guest under a `LIMA_HOME` of the case's own, deleted when dropped.
struct Guest {
    home: TempDir,
}

impl Guest {
    fn limactl<I>(&self, arguments: I) -> io::Result<Output>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        Command::new("limactl").env("LIMA_HOME", self.home.path()).args(arguments).stdin(Stdio::null()).output()
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        let deleted = self
            .limactl(["list", "--quiet"])
            .and_then(succeeded)
            .and_then(|listed| if listed.stdout.lines().any(|line| line.is_ok_and(|line| line == GUEST)) { self.limactl(["delete", "--force", GUEST]).and_then(succeeded).map(drop) } else { Ok(()) });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes {GUEST}: {deleted:?}");
    }
}

#[test]
fn docker_installs_on_a_fresh_linux_guest() -> io::Result<()> {
    // The case run inside the guest, and a word of its invocation holding a quote, a space, and a line break, which names no case.
    const INSIDE: &str = "docker_installs_on_linux::docker_answers_inside_a_guest";
    const WORDS: &str = "it's two\nwords";
    let executable = musl("live", &["--package", "zirbana-live-tests", "--test", "live"])?;
    let guest = Guest { home: TempDir::new_in("/tmp")? };
    succeeded(guest.limactl(["start", "--name", GUEST, "--tty=false", "--plain", "template:ubuntu-26.10"])?)?;
    succeeded(guest.limactl([OsStr::new("copy"), executable.as_os_str(), OsStr::new(&format!("{GUEST}:/tmp/zirbana-trial"))])?)?;
    let ran = guest.limactl(["shell", "--workdir", "/", GUEST, "/tmp/zirbana-trial", "--exact", INSIDE, WORDS, "--include-ignored", "--nocapture"])?;
    let (stdout, stderr) = (String::from_utf8_lossy(&ran.stdout).into_owned(), String::from_utf8_lossy(&ran.stderr).into_owned());
    let invocation = format!("ran with {}", escaped(["--exact", INSIDE, WORDS, "--include-ignored", "--nocapture"]));
    let (lines, reached) = (stdout.lines().filter(|line| line.starts_with("ran with ") || line.starts_with("reached Docker ")).collect::<Vec<_>>(), format!("reached Docker {RELEASE}"));
    assert_eq!(
        (ran.status.code(), lines),
        (Some(0), vec![invocation.as_str(), invocation.as_str(), reached.as_str()]),
        "one run that installs Docker {RELEASE} and joins the group, and one under `sg docker -c` with the same words that reaches it\n{stdout}\n{stderr}"
    );
    let kept = guest.limactl(["shell", "--workdir", "/", GUEST, "test", "-s", "/etc/apt/sources.list.d/docker.list"])?.status;
    assert!(kept.success(), "decision 203: Docker's repository stays, where `test -s` of its list exited {kept}");
    Ok(())
}
