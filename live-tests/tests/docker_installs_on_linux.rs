use std::ffi::OsStr;
use std::io::{self, BufRead as _, Write as _};
use std::os::unix::process::CommandExt as _;
use std::process::{Command, Output, Stdio};
use std::{env, thread};

use tempfile::TempDir;
use tokio::runtime::Builder;
use zirbana_document::Os;
use zirbana_drivers::docker::access::accessed;
use zirbana_drivers::docker::reached;
use zirbana_plan::folder::EngineHome;
use zirbana_planner::docker::access::RELEASE;
use zirbana_planner::docker::endpoint;

use crate::support::{musl, succeeded};

const GUEST: &str = "zirbana-trial-docker-linux";

fn escaped(words: impl IntoIterator<Item: AsRef<str>>) -> String { words.into_iter().map(|word| word.as_ref().escape_debug().to_string()).collect::<Vec<_>>().join(" ") }

#[test]
#[ignore = "It installs Docker on the computer that runs it, the guest of `docker_installs_on_a_fresh_linux_guest`"]
#[expect(clippy::disallowed_methods, reason = "The engine runs itself again with each word it was started with, which the process alone holds")]
fn docker_answers_inside_a_guest() -> io::Result<()> {
    let (arguments, runtime) = (env::args_os().skip(1).collect::<Vec<_>>(), Builder::new_current_thread().enable_all().build()?);
    writeln!(io::stdout(), "ran with {}", escaped(arguments.iter().map(|word| word.to_string_lossy())))?;
    let (home, socket) = (env::home_dir().ok_or(io::ErrorKind::NotFound)?, endpoint(Os::Linux, EngineHome::System));
    if let Some(mut again) = runtime.block_on(accessed(&home, &socket)).map_err(io::Error::other)? {
        return Err(again.exec());
    }
    let version = runtime.block_on(reached(&socket).map_err(io::Error::other)?.version()).map_err(io::Error::other)?.version;
    writeln!(io::stdout(), "reached Docker {}", version.ok_or_else(|| io::Error::other("Docker named no version"))?)
}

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
    let kept = guest.limactl(["shell", "--workdir", "/", GUEST, "sh", "-c", r#"test -s /etc/apt/sources.list.d/docker.list && test -s "$HOME/.zirbana/lib/install.sh""#])?.status;
    assert!(kept.success(), "Docker's repository stays and its pinned script is kept at `lib/install.sh` of the engine's folder, where `test -s` of both exited {kept}");
    Ok(())
}
