//! Docker on a Linux computer (decisions 203 and 204, decision 43 of `docs/BRIEF.md`, and `docs/research/phase-05-plan.md` section 04.5): the
//! engine fetches Docker's install script at its pinned commit with its SHA-256 checked, runs it at the pinned Engine release, adds its user to
//! group `docker`, each step under `sudo` of its own and under `sudo -n` with no terminal, and runs itself again once under `sg docker -c` where
//! the socket refuses a process whose login predates that group.
//!
//! The script's arguments and the quoted `sg` command are the planner's, tested in `tests/src/access.rs`, and these cases read GitHub, a socket,
//! and a guest. The guest case builds this file for Linux on this Mac's architecture, with zig as the C compiler `aws-lc-sys` needs, starts a
//! fresh Lima guest of Ubuntu 26.10, `zirbana-trial-docker-linux`, under a `LIMA_HOME` of its own, and runs the case
//! `docker_answers_inside_a_guest` of that build there as the guest's user, who holds passwordless sudo, with no terminal. That case is ignored
//! on any other run, since it installs Docker on the computer that runs it. The guest is deleted on every path out of the case.

use core::assert_matches;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io::{self, BufRead as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{env, thread};

use serde::Deserialize;
use tempfile::{NamedTempFile, TempDir};
use tokio::fs::File;
use tokio::net::UnixListener;
use tokio::runtime::Builder;
use zirbana_drivers::docker::install::accessed;
use zirbana_drivers::docker::{DriverError, reached};
use zirbana_drivers::fetch::{self, fetched};
use zirbana_planner::access::{RELEASE, SCRIPT, SCRIPT_SHA256, endpoint};
use zirbana_resolver::Os;

/// The guest.
const GUEST: &str = "zirbana-trial-docker-linux";

/// Words on one line, each escaped as a Rust string's characters, a line break among them.
fn escaped(words: impl IntoIterator<Item: AsRef<str>>) -> String { words.into_iter().map(|word| word.as_ref().escape_debug().to_string()).collect::<Vec<_>>().join(" ") }

#[tokio::test]
async fn the_pinned_script_arrives_whole() -> Result<(), fetch::Unfetched> {
    let file = NamedTempFile::new()?;
    fetched(SCRIPT, SCRIPT_SHA256, &mut File::from_std(file.reopen()?)).await?;
    let script = fs_err::tokio::read(file.path()).await?;
    assert_eq!((script.len(), script.lines().next().transpose()?), (23_957, Some("#!/bin/sh".to_owned())), "decision 203: the 23957 bytes of `install.sh` at 8ad27bd");
    Ok(())
}

#[tokio::test]
async fn bytes_of_another_hash_are_refused() -> Result<(), fetch::Unfetched> {
    const PINNED: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    let fetch = fetched(SCRIPT, PINNED, &mut File::from_std(NamedTempFile::new()?.reopen()?)).await;
    assert_matches!(
        fetch,
        Err(fetch::Unfetched::Mismatch { url: SCRIPT, pinned: PINNED, found }) if found == "77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d",
        "the SHA-256 `shasum -a 256` gives the script, against a pin it differs from"
    );
    Ok(())
}

#[tokio::test]
async fn a_socket_with_no_daemon_names_the_command_that_starts_docker() -> io::Result<()> {
    let folder = TempDir::new()?;
    drop(UnixListener::bind(folder.path().join("docker.sock"))?);
    let reached = accessed(&folder.path().join("docker.sock"), ["apply"]).await;
    assert_matches!(
        reached,
        Err(DriverError::Stopped { socket }) if socket == folder.path().join("docker.sock"),
        "gap 04.5 row 02: a socket file no daemon listens on"
    );
    Ok(())
}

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

/// The output of a program that exited 0, or its exit and output as an error.
fn succeeded(output: Output) -> io::Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(format!("exited {}: {}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))))
    }
}

/// One line Cargo prints under `--message-format json`, read for the executable it names.
#[derive(Debug, Deserialize)]
struct Message {
    executable: Option<PathBuf>,
}

#[test]
fn docker_installs_on_a_fresh_linux_guest() -> io::Result<()> {
    // The case run inside the guest, and a word of its invocation holding a quote, a space, and a line break, which names no case.
    const INSIDE: &str = "docker_answers_inside_a_guest";
    const WORDS: &str = "it's two\nwords";
    let folder = TempDir::new()?;
    // This file's tests, built for static musl Linux on this computer's architecture into `folder` through `rust-lld` and zig wrappers that
    // `aws-lc-sys` reads as its C compiler and archiver (`docs/research/crates.md` section 10.10).
    let arch = env::consts::ARCH;
    let target = format!("{arch}-unknown-linux-musl");
    let wrappers = [
        (
            "cc",
            format!("#!/bin/sh\nfor word; do shift; case \"$word\" in --target=*) ;; *) set -- \"$@\" \"$word\" ;; esac; done\nexec zig cc -target {arch}-linux-musl -fno-sanitize=undefined \"$@\"\n"),
        ),
        ("ar", "#!/bin/sh\nexec zig ar \"$@\"\n".to_owned()),
    ];
    wrappers.iter().try_for_each(|(name, text)| fs_err::write(folder.path().join(name), text).and_then(|()| fs_err::set_permissions(folder.path().join(name), Permissions::from_mode(0o755))))?;
    let output = Command::new(env!("CARGO"))
        .args(["build", "--package", "zirbana-live-tests", "--test", "docker_installs_on_linux", "--target", &target, "--message-format", "json-render-diagnostics"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env(format!("CARGO_TARGET_{}_LINKER", target.to_uppercase().replace('-', "_")), "rust-lld")
        .env(format!("CC_{}", target.replace('-', "_")), folder.path().join("cc"))
        .env(format!("AR_{}", target.replace('-', "_")), folder.path().join("ar"))
        .stderr(Stdio::inherit())
        .output()?;
    let messages = succeeded(output)?
        .stdout
        .lines()
        .map(|line| serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&line?)).map_err(io::Error::other))
        .collect::<io::Result<Vec<Message>>>()?;
    let executable = messages.into_iter().find_map(|Message { executable }| executable).ok_or_else(|| io::Error::other(format!("cargo named no test executable it built for {target}")))?;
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
