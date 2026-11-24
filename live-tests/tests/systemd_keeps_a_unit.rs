//! Open row [160] of `docs/STANDARD.md` section 08: the supervisor driver's systemd half carries out the journey `supervisor_carries_out_a_plan.rs`
//! runs under launchd, for a user's unit under a lingering user's manager and for a system unit. The files and jobs
//! `zirbana_drivers::supervisor::observed` reads, the plan `zirbana_planner::supervisor::planned` gives against them, and each change
//! `zirbana_drivers::supervisor::changed` carries out, until a plan of the same document changes nothing (`docs/DESIGN.md` section 08.4,
//! decisions 235, 239, 240, 405, 421, 430, and 431).
//!
//! The driver runs `systemctl`, `sh`, `cat`, `mkdir`, and `rm` on the computer that runs it, through `sudo -n` for a path outside the home, and
//! this computer is a Mac. So the outer case builds this file for static musl Linux on this Mac's architecture, with zig as the C compiler
//! `aws-lc-sys` needs (`docs/research/crates.md` section 10.10), copies it into a privileged container of systemd per distribution, and runs the
//! ignored cases `inside_...` of that build there as the user `zirbana-trial`, who lingers and runs any command as root with no password. Each
//! distribution is one of trial [20], its container and image `zirbana-trial-systemd-unit-<distribution>` built from the folder beside this
//! file, and each is removed with its image, and a base the build pulled, on every path out of the case.

use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Permissions;
use std::io::{self, BufRead as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{env, thread};

use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana_document::{Daemon, Scope, decoded};
use zirbana_drivers::supervisor::{changed, observed, observed_status};
use zirbana_planner::supervisor::{Change, Rendered, Status, Unit, planned, unit};
use zirbana_resolver::{Keep, Os, Resources, resolved};
use zirbana_types::Name;

/// Home of the user `zirbana-trial` in every image, under which the driver reads a path as the user's (decision 418).
const HOME: &str = "/home/zirbana-trial";

/// Where the build of this file sits in each container.
const PROGRAM: &str = "/opt/zirbana-trial";

/// The output of a program that exited 0, or its exit and output as an error.
fn succeeded(output: Output) -> io::Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(format!("exited {}: {}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))))
    }
}

/// Text a program wrote, its last line break removed.
fn text(bytes: Vec<u8>) -> io::Result<String> { String::from_utf8(bytes).map(|text| text.trim_end_matches('\n').to_owned()).map_err(io::Error::other) }

/// The daemons of a document of a backend in `local`, as `resolved` gives them on Linux.
fn daemons(backend: &str, rows: &Value) -> io::Result<Vec<Daemon<Keep, Scope>>> {
    let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "local": { "daemons": rows } });
    let Resources { containers: _, daemons, instances: _ } =
        resolved(&decoded(document.to_string().as_bytes()).map_err(io::Error::other)?, Os::Linux).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    Ok(daemons)
}

/// Observes this host, plans the daemons of these rows of a backend against it, and carries out each change, returning the plan.
async fn applied(backend: &str, rows: &Value) -> io::Result<Vec<Change>> {
    let home = Path::new(HOME);
    let (named, environment) = (Name::try_new(backend).map_err(io::Error::other)?, Name::try_new("local").map_err(io::Error::other)?);
    let (held, loaded) = observed(Os::Linux, home, &named, &environment).await.map_err(io::Error::other)?;
    let mut jobs = Vec::new();
    for daemon in daemons(backend, rows)? {
        let name = format!("zirbana.{backend}.local.{}", daemon.id.name);
        let status = observed_status(Os::Linux, daemon.scope, &name).await.map_err(io::Error::other)?;
        let rendered = Rendered::Systemd(unit(&named, &environment, &daemon, home));
        jobs.push((daemon, rendered, status));
    }
    let plan = planned(&named, &environment, home, &jobs, &held, &loaded);
    for change in &plan {
        changed(Os::Linux, home, change).await.map_err(io::Error::other)?;
    }
    Ok(plan)
}

/// The first status of a unit that `holds` accepts, read once a second for at most ten seconds, or the last one where none does.
async fn awaited(scope: Scope, name: &str, holds: impl Fn(&Status) -> bool) -> io::Result<Status> {
    let mut last = observed_status(Os::Linux, scope, name).await.map_err(io::Error::other)?;
    for _ in 0..10 {
        if holds(&last) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        last = observed_status(Os::Linux, scope, name).await.map_err(io::Error::other)?;
    }
    Ok(last)
}

/// What a program printed and how it ended, run as root through `sudo -n` where `root` holds, with no input.
async fn ran(root: bool, argv: &[&str]) -> io::Result<Output> {
    let sudo: &[&str] = if root { &["sudo", "-n"] } else { &[] };
    let mut words = iter::chain(sudo, argv);
    let program = words.next().ok_or(io::ErrorKind::InvalidInput)?;
    tokio::process::Command::new(program).args(words).stdin(Stdio::null()).kill_on_drop(true).output().await
}

/// `systemctl` of a scope's manager with these arguments, `--user` under user scope.
fn systemctl<'word>(scope: Scope, arguments: &[&'word str]) -> Vec<&'word str> { iter::once("systemctl").chain((scope == Scope::User).then_some("--user")).chain(arguments.iter().copied()).collect() }

/// What `systemctl <verb> <unit>` of a scope's manager prints, read as the case's user, whatever its exit, since `is-enabled` and `is-active`
/// exit other than 0 for a disabled or inactive unit.
async fn state(scope: Scope, verb: &str, unit: &str) -> io::Result<String> { text(ran(false, &systemctl(scope, &[verb, unit])).await?.stdout) }

/// Runs a shell script over a path as its owner would edit it by hand: the case's user under user scope, and root under system scope.
async fn by_hand(scope: Scope, script: &str, path: &Path) -> io::Result<()> { succeeded(ran(scope == Scope::System, &["sh", "-c", script, "sh", &path.display().to_string()]).await?).map(drop) }

/// A daemon's unit and environment file at the folders of its scope as section 08.3 rows 03 and 04 name them, with the bytes `unit` gives.
fn files(backend: &str, daemon: &Daemon<Keep, Scope>, units: &str, variables: &str) -> io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let name = format!("zirbana.{backend}.local.{}", daemon.id.name);
    let Unit { service, environment } = unit(&Name::try_new(backend).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?, daemon, Path::new(HOME));
    Ok(BTreeMap::from([(PathBuf::from(format!("{units}/{name}.service")), service.into_bytes()), (PathBuf::from(format!("{variables}/{name}.env")), environment.into_bytes())]))
}

/// The one daemon these rows of a backend resolve to.
fn one(backend: &str, rows: &Value) -> io::Result<Daemon<Keep, Scope>> {
    <[_; 1]>::try_from(daemons(backend, rows)?).map(|[daemon]| daemon).map_err(|daemons| io::Error::other(format!("one daemon resolved, where {} were", daemons.len())))
}

#[rstest]
#[case::user("user", "/home/zirbana-trial/.config/systemd/user", "/home/zirbana-trial/.zirbana/daemons")]
#[case::system("system", "/etc/systemd/system", "/var/lib/zirbana/daemons")]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
#[tokio::test]
async fn inside_a_unit_is_loaded_left_reloaded_after_each_hand_edit_and_removed_with_its_row(#[case] stated: &str, #[case] units: &str, #[case] variables: &str) -> io::Result<()> {
    // Three edits a person makes: a line added to the unit, the unit written back to its own bytes, which systemd reads by the file's stat
    // (decision 235), and a variable added to the environment file, which no `NeedDaemonReload` covers.
    const EDITS: [(&str, &str, bool); 3] = [
        ("a line added to the unit", r#"printf '# edited by hand\n' >> "$1""#, true),
        ("the unit written back to its own bytes", r#"held=$(cat "$1"; printf x) && printf '%s' "${held%x}" > "$1""#, true),
        ("a variable added to the environment file", r#"printf 'ADDED=by-hand\n' >> "$1""#, false),
    ];
    let backend = format!("zirbana-trial-{stated}");
    let name = format!("zirbana.{backend}.local.sleeper");
    let rows = json!([{ "id": "daemon:sleeper", "command": ["/usr/bin/sleep", "600"], "scope": stated }]);
    let daemon = one(&backend, &rows)?;
    let (scope, service) = (daemon.scope, format!("{name}.service"));
    let files = files(&backend, &daemon, units, variables)?;
    let (file, environment) = (PathBuf::from(format!("{units}/{service}")), PathBuf::from(format!("{variables}/{name}.env")));

    assert_eq!(applied(&backend, &rows).await?, vec![Change::Load { name: name.clone(), files: files.clone() }], "a first plan loads the unit");
    let running = awaited(scope, &name, |status| matches!(status, Status::Running { pid: _ })).await?;
    assert_matches!(running, Status::Running { pid: _ }, "the loaded unit runs its program");
    let states = [state(scope, "is-enabled", &service).await?, state(scope, "is-active", &service).await?];
    assert_eq!(states, ["enabled", "active"], "section 08.2 row 01: a unit that starts at login or boot is enabled under `WantedBy=` and started");
    let mut modes = Vec::new();
    for path in [&file, &environment] {
        modes.push(fs_err::tokio::metadata(path).await?.permissions().mode() & 0o777);
    }
    assert_eq!(modes, [0o600, 0o600], "decision 239: the unit and its environment file are written at mode 0600");
    assert_eq!(applied(&backend, &rows).await?, vec![Change::Unchanged { name: name.clone() }], "a second plan of the same document changes nothing");

    for (edit, script, of_unit) in EDITS {
        let before = observed_status(Os::Linux, scope, &name).await.map_err(io::Error::other)?;
        by_hand(scope, script, if of_unit { &file } else { &environment }).await?;
        assert_eq!(applied(&backend, &rows).await?, vec![Change::Reload { name: name.clone(), files: files.clone() }], "decision 235: {edit} is seen and reloaded");
        let after = awaited(scope, &name, |status| matches!(status, Status::Running { pid: _ }) && *status != before).await?;
        assert_matches!(after, Status::Running { pid: _ }, "after {edit} the reloaded unit runs");
        assert_ne!(after, before, "after {edit} the reloaded unit runs as a process of its own");
        assert_eq!(applied(&backend, &rows).await?, vec![Change::Unchanged { name: name.clone() }], "after {edit} the reloaded unit is as wanted");
    }

    let removal = Change::Remove { name: name.clone(), files: files.keys().cloned().collect() };
    assert_eq!(applied(&backend, &json!([])).await?, vec![removal], "decision 240: a unit no row wants is removed with its files");
    assert_eq!(awaited(scope, &name, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed unit is unloaded");
    assert_eq!(state(scope, "is-active", &service).await?, "inactive", "the removed unit runs nothing");
    assert_eq!((fs_err::tokio::try_exists(&file).await?, fs_err::tokio::try_exists(&environment).await?), (false, false), "the removed unit's files are gone");
    assert_eq!(applied(&backend, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

/// A manual daemon is written and left unloaded, a person's start of it is reloaded under new bytes with no `enable`, and its row's removal
/// removes its files (decision 405 and section 08.2 row 01).
#[rstest]
#[case::user("user", "/home/zirbana-trial/.config/systemd/user", "/home/zirbana-trial/.zirbana/daemons")]
#[case::system("system", "/etc/systemd/system", "/var/lib/zirbana/daemons")]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
#[tokio::test]
async fn inside_a_manual_unit_is_written_unloaded_reloaded_once_started_by_hand_and_removed_with_its_row(#[case] stated: &str, #[case] units: &str, #[case] variables: &str) -> io::Result<()> {
    let backend = format!("zirbana-trial-manual-{stated}");
    let name = format!("zirbana.{backend}.local.idler");
    let rows = json!([{ "id": "daemon:idler", "command": ["/usr/bin/sleep", "600"], "scope": stated, "keep": { "start": "manual" } }]);
    let daemon = one(&backend, &rows)?;
    let (scope, service) = (daemon.scope, format!("{name}.service"));
    let files = files(&backend, &daemon, units, variables)?;
    let environment = PathBuf::from(format!("{variables}/{name}.env"));

    assert_eq!(applied(&backend, &rows).await?, vec![Change::Write { name: name.clone(), files: files.clone() }], "a manual daemon is written");
    assert_eq!(awaited(scope, &name, |_| true).await?, Status::Unloaded, "and its unit is not loaded");
    let states = [state(scope, "is-enabled", &service).await?, state(scope, "is-active", &service).await?];
    assert_eq!(states, ["disabled", "inactive"], "section 08.2 row 01: a manual unit takes `daemon-reload` and no `enable`");
    assert_eq!(applied(&backend, &rows).await?, vec![Change::Unchanged { name: name.clone() }], "a second plan changes nothing");

    succeeded(ran(scope == Scope::System, &systemctl(scope, &["start", &service])).await?)?;
    let started = awaited(scope, &name, |status| matches!(status, Status::Running { pid: _ })).await?;
    assert_matches!(started, Status::Running { pid: _ }, "a person's start runs the manual unit");
    assert_eq!(applied(&backend, &rows).await?, vec![Change::Unchanged { name: name.clone() }], "a started manual unit on its wanted bytes is unchanged");
    by_hand(scope, r#"printf 'ADDED=by-hand\n' >> "$1""#, &environment).await?;
    assert_eq!(applied(&backend, &rows).await?, vec![Change::Reload { name: name.clone(), files: files.clone() }], "decision 405: a started manual unit is reloaded");
    let reloaded = awaited(scope, &name, |status| matches!(status, Status::Running { pid: _ }) && *status != started).await?;
    assert_ne!(reloaded, started, "the reloaded manual unit runs as a process of its own");
    assert_eq!(state(scope, "is-enabled", &service).await?, "disabled", "decision 405: the reload enables nothing");

    let removal = Change::Remove { name: name.clone(), files: files.keys().cloned().collect() };
    assert_eq!(applied(&backend, &json!([])).await?, vec![removal], "its row's removal removes its files");
    assert_eq!(awaited(scope, &name, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed manual unit is unloaded");
    let file = PathBuf::from(format!("{units}/{service}"));
    assert_eq!((fs_err::tokio::try_exists(&file).await?, fs_err::tokio::try_exists(&environment).await?), (false, false), "the removed manual unit's files are gone");
    Ok(())
}

/// A unit a person left running with its files deleted and the manager reloaded is listed by its manager, and a plan whose rows want none
/// stops it (decision 431).
#[rstest]
#[case::user("user", "/home/zirbana-trial/.config/systemd/user", "/home/zirbana-trial/.zirbana/daemons")]
#[case::system("system", "/etc/systemd/system", "/var/lib/zirbana/daemons")]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
#[tokio::test]
async fn inside_a_running_unit_whose_files_a_person_removed_is_stopped_by_a_plan_that_wants_none(#[case] stated: &str, #[case] units: &str, #[case] variables: &str) -> io::Result<()> {
    let backend = format!("zirbana-trial-orphan-{stated}");
    let name = format!("zirbana.{backend}.local.stray");
    let rows = json!([{ "id": "daemon:stray", "command": ["/usr/bin/sleep", "600"], "scope": stated }]);
    let daemon = one(&backend, &rows)?;
    let (scope, files) = (daemon.scope, files(&backend, &daemon, units, variables)?);
    assert_eq!(applied(&backend, &rows).await?, vec![Change::Load { name: name.clone(), files: files.clone() }], "a first plan loads the unit");
    assert_matches!(awaited(scope, &name, |status| matches!(status, Status::Running { pid: _ })).await?, Status::Running { pid: _ }, "the loaded unit runs");

    let paths = files.keys().map(|path| path.display().to_string()).collect::<Vec<_>>();
    succeeded(ran(scope == Scope::System, &[["rm", "-f"].as_slice(), &paths.iter().map(String::as_str).collect::<Vec<_>>()].concat()).await?)?;
    succeeded(ran(scope == Scope::System, &systemctl(scope, &["daemon-reload"])).await?)?;
    assert_matches!(awaited(scope, &name, |_| true).await?, Status::Running { pid: _ }, "a unit whose files are gone runs on");
    assert_eq!(applied(&backend, &json!([])).await?, vec![Change::Remove { name: name.clone(), files: BTreeSet::new() }], "decision 431: a listed unit no file holds is removed");
    assert_eq!(awaited(scope, &name, |status| *status == Status::Unloaded).await?, Status::Unloaded, "decision 431: the removal unloads its job");
    assert_eq!(state(scope, "is-active", &format!("{name}.service")).await?, "inactive", "the removed unit runs nothing");
    assert_eq!(applied(&backend, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

/// A daemon whose row moves from user to system scope leaves the user's manager with its files and loads under the system's (decision 430).
#[test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
fn inside_a_unit_whose_scope_changes_leaves_its_user_manager_and_loads_under_the_system_one() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-moved";
    const NAME: &str = "zirbana.zirbana-trial-moved.local.mover";
    let rows = |scope: &str| json!([{ "id": "daemon:mover", "command": ["/usr/bin/sleep", "600"], "scope": scope }]);
    let user = files(BACKEND, &one(BACKEND, &rows("user"))?, "/home/zirbana-trial/.config/systemd/user", "/home/zirbana-trial/.zirbana/daemons")?;
    let system = files(BACKEND, &one(BACKEND, &rows("system"))?, "/etc/systemd/system", "/var/lib/zirbana/daemons")?;
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        assert_eq!(applied(BACKEND, &rows("user")).await?, vec![Change::Load { name: NAME.to_owned(), files: user.clone() }], "a first plan loads the user's unit");
        assert_matches!(awaited(Scope::User, NAME, |status| matches!(status, Status::Running { pid: _ })).await?, Status::Running { pid: _ }, "the user's unit runs");
        let moved = vec![Change::Remove { name: NAME.to_owned(), files: user.keys().cloned().collect() }, Change::Load { name: NAME.to_owned(), files: system.clone() }];
        assert_eq!(applied(BACKEND, &rows("system")).await?, moved, "decision 430: the user's files are removed before the system's unit loads");
        assert_eq!(awaited(Scope::User, NAME, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the user's manager no longer runs the unit");
        assert_matches!(awaited(Scope::System, NAME, |status| matches!(status, Status::Running { pid: _ })).await?, Status::Running { pid: _ }, "the system's manager runs it");
        assert_eq!(applied(BACKEND, &rows("system")).await?, vec![Change::Unchanged { name: NAME.to_owned() }], "the moved unit is as wanted");
        let removal = Change::Remove { name: NAME.to_owned(), files: system.keys().cloned().collect() };
        assert_eq!(applied(BACKEND, &json!([])).await?, vec![removal], "its row's removal removes the system's unit");
        assert_eq!(awaited(Scope::System, NAME, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed unit is unloaded");
        Ok(())
    })
}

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

fn docker(arguments: &[&str]) -> io::Result<Output> { Command::new("docker").args(arguments).stdin(Stdio::null()).output() }

/// Whether Docker holds an image of this reference.
fn held(reference: &str) -> io::Result<bool> { Ok(Command::new("docker").args(["image", "inspect", reference]).stdout(Stdio::null()).stderr(Stdio::null()).status()?.success()) }

/// Builds the image `name` on `base` from a file of the folder beside this case, starts it as the container `name` with systemd as PID 1, waits
/// for its boot to end, and lets the user `zirbana-trial` linger.
///
/// Returns the container's guard and the user's id once the user's manager runs.
fn started(name: &str, base: &'static str, dockerfile: &str) -> io::Result<(Host, String)> {
    const FOLDER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/systemd_keeps_a_unit");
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
    let uid = text(succeeded(docker(&["exec", name, "id", "-u", "zirbana-trial"])?)?.stdout)?;
    succeeded(docker(&["exec", name, "loginctl", "enable-linger", "zirbana-trial"])?)?;
    within("manager of its user", &["systemctl", "is-active", &format!("user@{uid}.service")], &|output| output.status.success())?;
    Ok((host, uid))
}

/// One line Cargo prints under `--message-format json`, read for the executable it names.
#[derive(Debug, Deserialize)]
struct Message {
    executable: Option<PathBuf>,
}

/// This file's tests, built for static musl Linux on this computer's architecture through `rust-lld` and zig wrappers that `aws-lc-sys` reads as
/// its C compiler and archiver, by the path of their executable.
fn built() -> io::Result<PathBuf> {
    let folder = TempDir::new()?;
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
        .args(["build", "--package", "zirbana-live-tests", "--test", "systemd_keeps_a_unit", "--target", &target, "--message-format", "json-render-diagnostics"])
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
    messages.into_iter().find_map(|Message { executable }| executable).ok_or_else(|| io::Error::other(format!("cargo named no test executable it built for {target}")))
}

#[rstest]
#[case::debian_13("zirbana-trial-systemd-unit-debian-13", "debian:13", "apt.Dockerfile")]
#[case::ubuntu_26_04("zirbana-trial-systemd-unit-ubuntu-26-04", "ubuntu:26.04", "apt.Dockerfile")]
#[case::ubuntu_24_04("zirbana-trial-systemd-unit-ubuntu-24-04", "ubuntu:24.04", "apt.Dockerfile")]
#[case::fedora_45("zirbana-trial-systemd-unit-fedora-45", "fedora:45", "dnf.Dockerfile")]
#[case::almalinux_10("zirbana-trial-systemd-unit-almalinux-10", "almalinux:10", "dnf.Dockerfile")]
#[case::rocky_linux_10("zirbana-trial-systemd-unit-rocky-linux-10", "rockylinux/rockylinux:10", "dnf.Dockerfile")]
fn the_driver_carries_out_each_change_of_a_user_and_a_system_unit(#[case] container: &str, #[case] base: &'static str, #[case] dockerfile: &str) -> io::Result<()> {
    const INSIDE: [&str; 7] = [
        "inside_a_manual_unit_is_written_unloaded_reloaded_once_started_by_hand_and_removed_with_its_row::case_1_user",
        "inside_a_manual_unit_is_written_unloaded_reloaded_once_started_by_hand_and_removed_with_its_row::case_2_system",
        "inside_a_running_unit_whose_files_a_person_removed_is_stopped_by_a_plan_that_wants_none::case_1_user",
        "inside_a_running_unit_whose_files_a_person_removed_is_stopped_by_a_plan_that_wants_none::case_2_system",
        "inside_a_unit_is_loaded_left_reloaded_after_each_hand_edit_and_removed_with_its_row::case_1_user",
        "inside_a_unit_is_loaded_left_reloaded_after_each_hand_edit_and_removed_with_its_row::case_2_system",
        "inside_a_unit_whose_scope_changes_leaves_its_user_manager_and_loads_under_the_system_one",
    ];
    let executable = built()?;
    let (host, uid) = started(container, base, dockerfile)?;
    succeeded(docker(&["cp", &executable.display().to_string(), &format!("{}:{PROGRAM}", host.name)])?)?;
    let runtime = format!("XDG_RUNTIME_DIR=/run/user/{uid}");
    let ran = docker(&["exec", "--user", "zirbana-trial", "--env", &runtime, "--workdir", HOME, &host.name, PROGRAM, "--include-ignored", "--test-threads", "1", "inside_"])?;
    let (stdout, stderr) = (String::from_utf8_lossy(&ran.stdout).into_owned(), String::from_utf8_lossy(&ran.stderr).into_owned());
    let version = text(succeeded(docker(&["exec", &host.name, "systemctl", "--version"])?)?.stdout)?;
    writeln!(io::stdout(), "[{container}] {version}\n{stdout}")?;
    let passed = stdout.lines().filter_map(|line| line.strip_prefix("test ")?.strip_suffix(" ... ok")).collect::<BTreeSet<_>>();
    assert_eq!((ran.status.code(), passed), (Some(0), BTreeSet::from(INSIDE)), "each case inside {container} passes\n{stdout}\n{stderr}");
    Ok(())
}
