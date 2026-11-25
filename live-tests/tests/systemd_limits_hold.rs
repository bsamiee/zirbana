//! Trial [20] of `docs/ARCHITECTURE.md` section 09: `MemoryMax=` and `CPUQuota=` of the unit `zirbana_planner::supervisor::files` writes hold
//! under a lingering user's manager on each distribution a machine may run (decision 237, `docs/DESIGN.md` section 08.3), read back from the
//! unit's own `memory.max` and `cpu.max`. Beside it, open row [143] of `docs/STANDARD.md` section 08: each argument of a command reaches its
//! program as written, and a program at a path holding a space, `$`, and `%` runs, from the `ExecStart=` that unit writes. An argument is written
//! in double quotes where it holds a character outside `A-Z a-z 0-9 _ . / : @ + , = -`, with `\` and `"` escaped, a line break and a carriage
//! return written as the escapes `\n` and `\r`, since systemd ends a line at either (`src/basic/fileio.c` of systemd 262.2), `$` and `%` doubled,
//! and no other character escaped, since a quoted word keeps every other character (`systemd.syntax(7)`, `src/basic/extract-word.c`).
//!
//! Each distribution runs as one privileged container of Docker of this computer, `zirbana-trial-systemd-<distribution>`, with systemd as its
//! PID 1, from an image of the same name built from the folder beside this file, which adds systemd, dbus, and the PAM module lingering needs,
//! and one user, `zirbana-trial`. Docker's own install script names the families a machine may run, and each row is the newest release of one
//! (`docs/research/docker-access.md` section 01, row 03). Each case removes its container and image, and a base image the build pulled, on
//! every path out of it.

use core::time::Duration;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_document::{Daemon, Scope, decoded};
use zirbana_planner::supervisor::{Own, files, kept, prefixed};
use zirbana_resolver::{Keep, Resources, resolved};
use zirbana_types::{Name, Os};

const BACKEND: &str = "zirbana-trial-systemd";

/// Home of the user `zirbana-trial` in every image.
const HOME: &str = "/home/zirbana-trial";

/// A container of systemd this case started from an image it built: removed with that image, and with the base the build pulled, when it drops.
struct Host {
    name: String,
    pulled: Option<&'static str>,
}

impl Drop for Host {
    fn drop(&mut self) {
        let removed = docker(&["rm", "--force", "--volumes", &self.name]).and_then(succeeded);
        let unbuilt = docker(&["image", "rm", &self.name]).and_then(succeeded);
        // A build under `BuildKit` keeps its base in the build cache alone, so a base this case pulled is an image only where Docker stores it as one.
        let unpulled = self.pulled.map_or(Ok(()), |base| if held(base)? { docker(&["image", "rm", base]).and_then(succeeded).map(drop) } else { Ok(()) });
        match (removed, unbuilt, unpulled) {
            (Ok(_), Ok(_), Ok(())) => (),
            (removed, unbuilt, unpulled) => assert!(thread::panicking(), "the case removes {}: {removed:?} {unbuilt:?} {unpulled:?}", self.name),
        }
    }
}

fn docker(arguments: &[&str]) -> io::Result<Output> { Command::new("docker").args(arguments).output() }

/// The output of a program that exited 0, or its exit and output as an error.
fn succeeded(output: Output) -> io::Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(format!("exited {}: {}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))))
    }
}

/// What a program that exited 0 wrote to its standard output, its last line break removed.
fn printed(output: Output) -> io::Result<String> { String::from_utf8(succeeded(output)?.stdout).map(|text| text.trim_end_matches('\n').to_owned()).map_err(io::Error::other) }

/// Whether Docker holds an image of this reference.
fn held(reference: &str) -> io::Result<bool> { Ok(Command::new("docker").args(["image", "inspect", reference]).stdout(Stdio::null()).stderr(Stdio::null()).status()?.success()) }

/// Builds the image `name` on `base` from a file of the folder beside this case, and starts it as the container `name` with systemd as PID 1,
/// waits for its boot to end, and lets the user `zirbana-trial` linger.
///
/// Returns the container's guard and the user's id once the user's manager runs.
fn started(name: &str, base: &'static str, dockerfile: &str) -> io::Result<(Host, String)> {
    const FOLDER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/systemd_limits_hold");
    let within = |subject: &str, program: &[&str], awaited: &dyn Fn(&Output) -> bool| {
        for _ in 0..30 {
            if awaited(&docker(&[["exec", name].as_slice(), program].concat())?) {
                return Ok(());
            }
            thread::sleep(Duration::from_secs(1));
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, format!("{name} reached no {subject} in 30 seconds")))
    };
    let host = Host { name: name.to_owned(), pulled: (!held(base)?).then_some(base) };
    succeeded(docker(&["build", "--quiet", "--build-arg", &format!("BASE={base}"), "--tag", name, "--file", &format!("{FOLDER}/{dockerfile}"), FOLDER])?)?;
    succeeded(docker(&["run", "--detach", "--name", name, "--privileged", "--cgroupns=private", "--tmpfs", "/run", "--tmpfs", "/run/lock", name])?)?;
    // `is-system-running --wait` blocks until the boot ends and prints its state, exiting other than 0 where that is `degraded`, as a container's
    // boot can be, and prints nothing before systemd listens on its bus.
    within("end of its boot", &["systemctl", "is-system-running", "--wait"], &|output| !output.stdout.is_empty())?;
    let uid = printed(docker(&["exec", name, "id", "-u", "zirbana-trial"])?)?;
    succeeded(docker(&["exec", name, "loginctl", "enable-linger", "zirbana-trial"])?)?;
    within("manager of its user", &["systemctl", "is-active", &format!("user@{uid}.service")], &|output| output.status.success())?;
    Ok((host, uid))
}

/// Runs `systemctl --user` as the user `zirbana-trial` in a container, on the bus of that user's manager.
fn user(host: &Host, uid: &str, arguments: &[&str]) -> io::Result<Output> {
    Command::new("docker").args(["exec", "--user", "zirbana-trial", "--env", &format!("XDG_RUNTIME_DIR=/run/user/{uid}"), &host.name, "systemctl", "--user"]).args(arguments).output()
}

/// The daemon `name` of the backend `zirbana-trial-systemd` in `local` under user scope, with this command and these limits, as `resolved` gives it
/// on Linux, and its unit.
fn written(name: &str, command: &[&str], limits: &Value) -> io::Result<(Daemon<Keep, Scope>, [String; 2])> {
    let document = json!({
        "schema": env!("CARGO_PKG_VERSION"),
        "backend": BACKEND,
        "local": { "daemons": [{ "id": format!("daemon:{name}"), "command": command, "scope": "user", "limits": limits }] },
    });
    let resources = resolved(&decoded(document.to_string().as_bytes()).map_err(io::Error::other)?, Os::Linux).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    let Resources { containers: _, daemons, instances: _ } = resources;
    let [daemon] = <[_; 1]>::try_from(daemons).map_err(|daemons| io::Error::other(format!("one daemon resolved, where {} were", daemons.len())))?;
    // Its unit, then its environment file, in byte order of their paths.
    let rendered = files(Os::Linux, &prefixed(&Name::try_new(BACKEND).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?), &daemon, Path::new(HOME))?;
    let texts = rendered.into_values().map(String::from_utf8).collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?;
    let unit = <[_; 2]>::try_from(texts).map_err(|texts| io::Error::other(format!("two files rendered, where {} were", texts.len())))?;
    Ok((daemon, unit))
}

/// Places a daemon's unit, with this service text, its environment file, and its log's folder, in the user's folders, and returns its unit's name.
fn installed(host: &Host, daemon: &Daemon<Keep, Scope>, service: &str, environment: &str) -> io::Result<String> {
    let placed = |file: &str, text: &str, mode: &str| {
        let script = r#"mkdir -p "$(dirname "$1")" && cat > "$1" && chmod "$2" "$1""#;
        let arguments = ["exec", "--interactive", "--user", "zirbana-trial", &host.name, "sh", "-c", script, "sh", file, mode];
        let mut child = Command::new("docker").args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?.write_all(text.as_bytes())?;
        succeeded(child.wait_with_output()?).map(drop)
    };
    let name = format!("zirbana.{BACKEND}.local.{}", daemon.id.name);
    placed(&format!("{HOME}/.config/systemd/user/{name}.service"), service, "0644")?;
    placed(&kept(Scope::User, Path::new(HOME), Own::Environment { name: &name }).display().to_string(), environment, "0600")?;
    succeeded(docker(&["exec", "--user", "zirbana-trial", &host.name, "mkdir", "-p", &format!("{HOME}/.zirbana/logs")])?)?;
    Ok(name)
}

/// The first value of a unit's property that `holds` accepts, read once a second for at most ten seconds, or the last value where none does.
fn awaited(host: &Host, uid: &str, name: &str, property: &str, holds: impl Fn(&str) -> bool) -> io::Result<String> {
    let read = || printed(user(host, uid, &["show", "--property", property, "--value", name])?);
    let mut last = read()?;
    for _ in 0..10 {
        if holds(&last) {
            break;
        }
        thread::sleep(Duration::from_secs(1));
        last = read()?;
    }
    Ok(last)
}

#[rstest]
#[case::debian_13("zirbana-trial-systemd-debian-13", "debian:13", "apt.Dockerfile")]
#[case::ubuntu_26_04("zirbana-trial-systemd-ubuntu-26-04", "ubuntu:26.04", "apt.Dockerfile")]
#[case::ubuntu_24_04("zirbana-trial-systemd-ubuntu-24-04", "ubuntu:24.04", "apt.Dockerfile")]
#[case::fedora_45("zirbana-trial-systemd-fedora-45", "fedora:45", "dnf.Dockerfile")]
#[case::almalinux_10("zirbana-trial-systemd-almalinux-10", "almalinux:10", "dnf.Dockerfile")]
#[case::rocky_linux_10("zirbana-trial-systemd-rocky-linux-10", "rockylinux/rockylinux:10", "dnf.Dockerfile")]
fn memory_and_processors_of_a_user_unit_hold_under_a_lingering_manager(#[case] container: &str, #[case] base: &'static str, #[case] dockerfile: &str) -> io::Result<()> {
    let (host, uid) = started(container, base, dockerfile)?;
    // 300 MiB is 300 × 1024 × 1024 = 314572800 bytes, and two processors are a quota of 200000 µs in each period of systemd's 100000 µs.
    let (daemon, [service, environment]) = written("limits", &["/usr/bin/sleep", "infinity"], &json!({ "memory": "300MiB", "cpus": 2 }))?;
    let name = installed(&host, &daemon, &service, &environment)?;
    succeeded(user(&host, &uid, &["daemon-reload"])?)?;
    succeeded(user(&host, &uid, &["enable", "--now", &name])?)?;
    let state = awaited(&host, &uid, &name, "ActiveState", |state| state == "active")?;
    let group = printed(user(&host, &uid, &["show", "--property", "ControlGroup", "--value", &name])?)?;
    let read = |file: &str| printed(docker(&["exec", &host.name, "cat", &format!("/sys/fs/cgroup{group}/{file}")])?);
    let (memory, processors) = (read("memory.max")?, read("cpu.max")?);
    let delegated = printed(docker(&["exec", &host.name, "systemctl", "show", "--property", "DelegateControllers", "--value", &format!("user@{uid}.service")])?)?;
    let version = printed(docker(&["exec", &host.name, "systemctl", "--version"])?)?;
    let version = version.split_once('\n').map_or(version.as_str(), |(first, _)| first);
    writeln!(io::stdout(), "[{container}] {version} | {name} {state} in {group} | memory.max {memory} | cpu.max {processors} | delegated {delegated}")?;
    assert_eq!((memory.as_str(), processors.as_str()), ("314572800", "200000 100000"), "{name} of `MemoryMax=314572800` and `CPUQuota=200%` on {container}, {state} in {group}");
    Ok(())
}

#[test]
fn each_argument_reaches_its_program_as_written_from_a_path_holding_a_space_a_dollar_and_a_percent() -> io::Result<()> {
    // One argument per character the quoting decides: each that is escaped, each that is doubled, each a quoted word keeps as it is, an argument
    // that is a lone `;`, which unquoted would end the command, and an empty one.
    const ARGUMENTS: [&str; 16] = ["first\nsecond", "a\rb", r"back\slash", r"trailing\", r"a\nb", r#"say "hi""#, "it's", "$HOME", "${HOME}", "100%", "%n", ";", "", "tab\there", "two words", "café"];
    // The program `printf` copied to a path whose space, `$`, and `%` the unit quotes and doubles.
    const PROGRAM: &str = "/opt/zirbana trial/print $x %n";
    let (host, uid) = started("zirbana-trial-systemd-escapes", "debian:13", "apt.Dockerfile")?;
    succeeded(docker(&["exec", &host.name, "sh", "-c", r#"mkdir -p "${1%/*}" && cp /usr/bin/printf "$1""#, "sh", PROGRAM])?)?;
    let command = [[PROGRAM, "[%s]"].as_slice(), &ARGUMENTS].concat();
    let (daemon, [service, environment]) = written("escapes", &command, &json!({}))?;
    let name = installed(&host, &daemon, &service, &environment)?;
    succeeded(user(&host, &uid, &["daemon-reload"])?)?;
    let started = user(&host, &uid, &["start", &name])?;
    let ended = awaited(&host, &uid, &name, "ExecMainCode", |code| code != "0")?;
    let output = docker(&["exec", &host.name, "cat", &kept(Scope::User, Path::new(HOME), Own::Log { name: &name }).display().to_string()])?;
    let read = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    let line = service.lines().find(|line| line.starts_with("ExecStart=")).ok_or(io::ErrorKind::NotFound)?;
    writeln!(io::stdout(), "[{name}] start exited {}: {}| main code {ended}\n{line}\nlog: \"{}\"", started.status, String::from_utf8_lossy(&started.stderr), read.escape_debug())?;
    let want = ARGUMENTS.map(|argument| ["[", argument, "]"].concat()).concat();
    assert_eq!(read, want, "what `printf [%s]` at {PROGRAM:?} printed of each argument, from {line}");
    Ok(())
}
