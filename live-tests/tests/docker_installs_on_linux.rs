//! Docker on a Linux computer (decisions 203 and 204, decision 43 of `docs/BRIEF.md`, and `docs/research/phase-05-plan.md` section 04.5): the
//! engine fetches Docker's install script at its pinned commit with its SHA-256 checked, runs it at the pinned Engine release, adds its user to
//! group `docker`, each step under `sudo` of its own and under `sudo -n` with no terminal, and runs itself again once under `sg docker -c` where
//! the socket refuses a process whose login predates that group.
//!
//! Its pure cases read no machine, and its fetch cases read GitHub. The guest case builds this file for Linux on this Mac's architecture, with
//! zig as the C compiler `aws-lc-sys` needs, starts a fresh Lima guest of Ubuntu 26.10, `zirbana-trial-docker-linux`, under a `LIMA_HOME` of its
//! own, and runs the case `docker_answers_inside_a_guest` of that build there as the guest's user, who holds passwordless sudo, with no
//! terminal. That case is ignored on any other run, since it installs Docker on the computer that runs it. The guest is deleted on every path
//! out of the case.

use core::{assert_matches, iter};
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io::{self, BufRead as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{env, thread};

use rstest::rstest;
use serde::Deserialize;
use tempfile::{NamedTempFile, TempDir};
use tokio::fs::File;
use tokio::net::UnixListener;
use zirbana_drivers::docker::install::{AccessError, Closed, SCRIPT, SCRIPT_SHA256, accessed, installing, regrouped};
use zirbana_drivers::docker::{endpoint, reached};
use zirbana_drivers::fetch::{self, fetched};
use zirbana_resolver::Os;

/// An `/etc/group` where `docker` lists `zirbana-trial` between two others, and `zirbana`, a prefix of that name, sits in another group whose
/// name `docker` begins.
const GROUPS: &str = "root:x:0:\nsudo:x:27:zirbana-trial\ndocker-users:x:990:zirbana\ndocker:x:989:ann,zirbana-trial,bob\nzirbana-trial:x:1000:\n";

const SOCKET: &str = "/var/run/docker.sock";

/// The guest, the case run inside it, and a word of its invocation holding a quote, a space, and a line break, which names no case.
const GUEST: &str = "zirbana-trial-docker-linux";
const INSIDE: &str = "docker_answers_inside_a_guest";
const WORDS: &str = "it's two\nwords";

/// Words on one line, each escaped as a Rust string's characters, a line break among them.
fn escaped<'word>(words: impl IntoIterator<Item = &'word str>) -> String { words.into_iter().map(|word| word.escape_debug().to_string()).collect::<Vec<_>>().join(" ") }

/// Program and arguments of a command as text.
fn words(command: &Command) -> Vec<&OsStr> { iter::once(command.get_program()).chain(command.get_args()).collect() }

#[rstest]
#[case::with_a_terminal(true, &[])]
#[case::without_one(false, &["-n"])]
fn the_script_runs_at_the_pinned_release_and_the_user_joins_docker_each_under_sudo(#[case] terminal: bool, #[case] prompt: &[&str]) {
    let steps = installing(Path::new("/tmp/zirbana-trial/install.sh"), "zirbana-trial", terminal);
    let want = [[&["sudo"], prompt, &["sh", "/tmp/zirbana-trial/install.sh", "--version", "29.10.0"]].concat(), [&["sudo"], prompt, &["usermod", "-aG", "docker", "zirbana-trial"]].concat()];
    assert_eq!(steps.each_ref().map(|step| words(step.as_std())), want.map(|step| step.into_iter().map(OsStr::new).collect::<Vec<_>>()), "the two steps with a terminal: {terminal}");
}

#[test]
fn a_listed_user_whose_process_lacks_the_group_runs_again_under_sg_with_each_word_quoted() -> Result<(), AccessError> {
    let invocation = ["/opt/zirbana trial/zirbana", "apply", "it's", "two words", "line\nbreak", ""];
    let again = regrouped(Path::new(SOCKET), GROUPS, "zirbana-trial", &[1000, 27], invocation)?;
    assert_eq!(
        words(&again),
        ["sg", "docker", "-c", "exec '/opt/zirbana trial/zirbana' 'apply' 'it'\\''s' 'two words' 'line\nbreak' ''"].map(OsStr::new),
        "decision 204: `sg docker -c` with the program and each argument in single quotes, a quote within written '\\''"
    );
    Ok(())
}

#[rstest]
#[case::holding_the_group_once_run_again("zirbana-trial", &[1000, 27, 989], "it refuses this process, which holds group `docker`")]
#[case::unlisted("carol", &[1000], "group `docker` does not list user `carol`: `sudo usermod -aG docker carol` adds it")]
#[case::listed_in_another_group_alone("zirbana", &[1000], "group `docker` does not list user `zirbana`: `sudo usermod -aG docker zirbana` adds it")]
fn a_process_that_would_be_refused_again_is_never_run_again(#[case] user: &str, #[case] held: &[u32], #[case] refusal: &str) {
    let again = regrouped(Path::new(SOCKET), GROUPS, user, held, ["/usr/local/bin/zirbana", "apply"]);
    assert_matches!(again, Err(AccessError::Unreached { socket, source }) if socket == Path::new(SOCKET) && source.to_string() == refusal, "user {user} holding {held:?}");
}

#[test]
fn each_word_reaches_its_program_whole_through_the_shell_sg_starts() -> io::Result<()> {
    let invocation = ["printf", "%s\\0", "it's", "two words", "line\nbreak", "$HOME", "`id`", "'", ""];
    let again = regrouped(Path::new(SOCKET), GROUPS, "zirbana-trial", &[1000], invocation).map_err(io::Error::other)?;
    let line = again.get_args().nth(2).ok_or_else(|| io::Error::other("no line for `sh -c`"))?;
    let printed = Command::new("/bin/sh").arg("-c").arg(line).output()?;
    assert_eq!(
        (printed.status.code(), printed.stdout.split(|byte| *byte == 0).collect::<Vec<_>>()),
        (Some(0), invocation[2..].iter().map(|word| word.as_bytes()).chain([&b""[..]]).collect()),
        "`/bin/sh -c` of the line runs printf with each word as written, none split, expanded, or joined: {line:?}"
    );
    Ok(())
}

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
        Err(AccessError::Unreached { socket, source: Closed::Stopped }) if socket == folder.path().join("docker.sock"),
        "gap 04.5 row 02: a socket file no daemon listens on"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "It installs Docker on the computer that runs it, the guest of `docker_installs_on_a_fresh_linux_guest`"]
#[expect(clippy::disallowed_methods, reason = "The engine runs itself again with each word it was started with, which the process alone holds")]
async fn docker_answers_inside_a_guest() -> io::Result<()> {
    let arguments = env::args_os().skip(1).collect::<Vec<_>>();
    writeln!(io::stdout(), "ran with {}", escaped(arguments.iter().map(|word| word.to_str().unwrap_or_default())))?;
    let socket = endpoint(Os::Linux, Path::new("/"));
    if let Some(mut again) = accessed(&socket, &arguments).await.map_err(io::Error::other)? {
        return Err(again.exec());
    }
    let version = reached(&socket).map_err(io::Error::other)?.version().await.map_err(io::Error::other)?;
    writeln!(io::stdout(), "reached Docker {}", version.version.unwrap_or_default())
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

/// Builds this file's tests for static musl Linux on this computer's architecture into `folder`, through `rust-lld` and zig wrappers that
/// `aws-lc-sys` reads as its C compiler and archiver (`docs/research/crates.md` section 10.10), and returns the built executable.
fn built(folder: &Path) -> io::Result<PathBuf> {
    let arch = env::consts::ARCH;
    let target = format!("{arch}-unknown-linux-musl");
    let wrappers = [
        (
            "cc",
            format!("#!/bin/sh\nfor word; do shift; case \"$word\" in --target=*) ;; *) set -- \"$@\" \"$word\" ;; esac; done\nexec zig cc -target {arch}-linux-musl -fno-sanitize=undefined \"$@\"\n"),
        ),
        ("ar", "#!/bin/sh\nexec zig ar \"$@\"\n".to_owned()),
    ];
    wrappers.iter().try_for_each(|(name, text)| fs_err::write(folder.join(name), text).and_then(|()| fs_err::set_permissions(folder.join(name), Permissions::from_mode(0o755))))?;
    let output = Command::new(env!("CARGO"))
        .args(["build", "--package", "zirbana-live-tests", "--test", "docker_installs_on_linux", "--target", &target, "--message-format", "json-render-diagnostics"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env(format!("CARGO_TARGET_{}_LINKER", target.to_uppercase().replace('-', "_")), "rust-lld")
        .env(format!("CC_{}", target.replace('-', "_")), folder.join("cc"))
        .env(format!("AR_{}", target.replace('-', "_")), folder.join("ar"))
        .stderr(Stdio::inherit())
        .output()?;
    let messages = succeeded(output)?
        .stdout
        .lines()
        .map(|line| serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&line?)).map_err(io::Error::other))
        .collect::<io::Result<Vec<Message>>>()?;
    messages.into_iter().find_map(|Message { executable }| executable).ok_or_else(|| io::Error::other(format!("cargo named no test executable it built for {target}")))
}

#[test]
fn docker_installs_on_a_fresh_linux_guest() -> io::Result<()> {
    let folder = TempDir::new()?;
    let executable = built(folder.path())?;
    let guest = Guest { home: TempDir::new_in("/tmp")? };
    succeeded(guest.limactl(["start", "--name", GUEST, "--tty=false", "--plain", "template:ubuntu-26.10"])?)?;
    succeeded(guest.limactl([OsStr::new("copy"), executable.as_os_str(), OsStr::new(&format!("{GUEST}:/tmp/zirbana-trial"))])?)?;
    let ran = guest.limactl(["shell", "--workdir", "/", GUEST, "/tmp/zirbana-trial", "--exact", INSIDE, WORDS, "--include-ignored", "--nocapture"])?;
    let (stdout, stderr) = (String::from_utf8_lossy(&ran.stdout).into_owned(), String::from_utf8_lossy(&ran.stderr).into_owned());
    let invocation = format!("ran with {}", escaped(["--exact", INSIDE, WORDS, "--include-ignored", "--nocapture"]));
    let lines = stdout.lines().filter(|line| line.starts_with("ran with ") || line.starts_with("reached Docker ")).collect::<Vec<_>>();
    assert_eq!(
        (ran.status.code(), lines),
        (Some(0), vec![invocation.as_str(), invocation.as_str(), "reached Docker 29.10.0"]),
        "one run that installs Docker 29.10.0 and joins the group, and one under `sg docker -c` with the same words that reaches it\n{stdout}\n{stderr}"
    );
    succeeded(guest.limactl(["shell", "--workdir", "/", GUEST, "test", "-s", "/etc/apt/sources.list.d/docker.list"])?)
        .map_err(|error| io::Error::other(format!("decision 203: Docker's repository stays: {error}")))?;
    Ok(())
}
