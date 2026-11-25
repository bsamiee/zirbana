//! Open row [160] of `docs/STANDARD.md` section 08: the supervisor driver's systemd half carries out the journey `supervisor_carries_out_a_plan.rs`
//! runs under launchd, for a user's unit under a lingering user's manager and for a system unit. The files and jobs
//! `zirbana_drivers::supervisor::observed` reads, the plan `zirbana_planner::supervisor::planned` gives against them, and each change
//! `zirbana_drivers::supervisor::changed` carries out, until a plan of the same document changes nothing, with the engine's install of its own
//! copy and its timer, and a daemon's log rotated as it writes (`docs/DESIGN.md` sections 08.2 and 08.4, decisions 235, 236, 239, 240, 384, 405,
//! 421, 430, 431, 485, 488, and 489).
//!
//! The driver runs `systemctl`, `sh`, `cat`, `mkdir`, and `rm` on the computer that runs it, through `sudo -n` for a path outside the home, and
//! this computer is a Mac. So the outer case builds this binary for static musl Linux on this Mac's architecture, with zig as the C compiler
//! `aws-lc-sys` needs (`docs/research/crates.md` section 10.10), copies it into a privileged container of systemd per distribution, and runs the
//! ignored cases `inside_...` of that build there as the user `zirbana-trial`, who lingers and runs any command as root with no password. Each
//! distribution is one of trial [20], its container and image `zirbana-trial-systemd-unit-<distribution>` built from the folder beside this
//! file, and each is removed with its image, and a base the build pulled, on every path out of the case. Inside each, beside the journey, a user's
//! unit holds its memory and processor limits (trial [20]) and a command's arguments reach its program as written.

use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{env, thread};

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_document::{Daemon, Scope};
use zirbana_drivers::supervisor::{On, changed, contents, observed, observed_status, placed, same, timed};
use zirbana_drivers::tend::{self, tidied};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::plan::installed;
use zirbana_planner::supervisor::{Act, Change, Status, files, planned, prefixed, tend, timer};
use zirbana_planner::tend::{Trim, trimmed};
use zirbana_resolver::Keep;
use zirbana_types::{Name, Os};

use crate::support::{awaited, daemon, daemons, musl, settled, succeeded};

/// Home of the user `zirbana-trial` in every image, under which the planner reads a path as the user's.
const HOME: &str = "/home/zirbana-trial";

/// Where the build of this file sits in each container.
const PROGRAM: &str = "/opt/zirbana-trial";

/// Text a program wrote, its last line break removed.
fn text(bytes: Vec<u8>) -> io::Result<String> { String::from_utf8(bytes).map(|text| text.trim_end_matches('\n').to_owned()).map_err(io::Error::other) }

/// Observes this host, plans the daemons of these rows of a backend against it, and carries out each change, returning the plan.
async fn applied(backend: &str, rows: &Value) -> io::Result<Vec<Change>> {
    let (named, environment, wanted) = (Name::try_new(backend).map_err(io::Error::other)?, Name::try_new("local").map_err(io::Error::other)?, daemons(Os::Linux, backend, rows)?);
    let (held, loaded) = observed(On::Here, Os::Linux, Path::new(HOME), &named, &environment, &wanted).await.map_err(io::Error::other)?;
    let plan = planned(Os::Linux, &prefixed(&named, &environment), Path::new(HOME), &wanted, &held, &loaded)?;
    for change in &plan {
        changed(On::Here, Os::Linux, Path::new(HOME), change).await.map_err(io::Error::other)?;
    }
    Ok(plan)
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

/// The one daemon these rows of a backend resolve to, and the files `files` renders of it under the case's home: its unit, then its environment
/// file, as section 08.3 rows 03 and 04 place them.
fn one(backend: &str, rows: &Value) -> io::Result<(Daemon<Keep, Scope>, BTreeMap<PathBuf, Vec<u8>>)> {
    let daemon = daemon(Os::Linux, backend, rows)?;
    let rendered = files(Os::Linux, &prefixed(&Name::try_new(backend).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?), &daemon, Path::new(HOME))?;
    Ok((daemon, rendered))
}

/// A change of a daemon's name under a scope.
fn change(name: &str, scope: Scope, act: Act) -> Change { Change { name: name.to_owned(), scope, act, upload: None, ready: None } }

/// A removal of a unit with these files and the link `enable` made of it.
fn removal(name: &str, scope: Scope, files: impl IntoIterator<Item = PathBuf>) -> Change {
    // `enable` links a unit under `default.target` of a user's manager and `multi-user.target` of the system's.
    let link = match scope {
        Scope::User => PathBuf::from(format!("{HOME}/.config/systemd/user/default.target.wants/{name}.service")),
        Scope::System => PathBuf::from(format!("/etc/systemd/system/multi-user.target.wants/{name}.service")),
    };
    change(name, scope, Act::Remove(files.into_iter().chain([link]).collect()))
}

/// The variables a running unit's process holds, as `/proc/<pid>/environ` lists them, read as root.
async fn environ(pid: u32) -> io::Result<BTreeSet<Vec<u8>>> {
    Ok(succeeded(ran(true, &["cat", &format!("/proc/{pid}/environ")]).await?)?.stdout.split(|byte| *byte == 0).filter(|variable| !variable.is_empty()).map(<[u8]>::to_vec).collect())
}

#[rstest]
#[case::user("user")]
#[case::system("system")]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
#[tokio::test]
async fn inside_a_unit_is_loaded_left_reloaded_after_each_hand_edit_and_removed_with_its_row(#[case] stated: &str) -> io::Result<()> {
    // Four edits a person makes: a line added to the unit, the unit written back to its own bytes, which systemd reads by the file's stat
    // (decision 235), a variable added to the environment file, which no `NeedDaemonReload` covers, and a drop-in `systemctl edit` writes, which
    // leaves the unit's bytes and its `NeedDaemonReload` as they were.
    const EDITS: [(&str, &str, bool); 4] = [
        ("a line added to the unit", r#"printf '# edited by hand\n' >> "$1""#, true),
        ("the unit written back to its own bytes", r#"held=$(cat "$1"; printf x) && printf '%s' "${held%x}" > "$1""#, true),
        ("a variable added to the environment file", r#"printf 'ADDED=by-hand\n' >> "$1""#, false),
        (
            "a drop-in of `systemctl edit`",
            r#"mkdir -p "$1.d" && printf '[Service]\nEnvironment=ADDED=by-hand\n' > "$1.d/override.conf" && { systemctl --user daemon-reload 2>/dev/null || systemctl daemon-reload; }"#,
            true,
        ),
    ];
    let backend = format!("zirbana-trial-{stated}");
    let name = format!("zirbana.{backend}.local.sleeper");
    // One start of a count of one: each reload after the first load is refused at `start-limit-hit` unless the driver resets the count (DESIGN
    // 08.2[03]), and a variable whose value holds a line break, a carriage return, quotes, `$`, and `%`, which reaches the program as written.
    let rows = json!([{ "id": "daemon:sleeper", "command": ["/usr/bin/sleep", "600"], "scope": stated, "env": { "TEXT": "x\ny\rz \"q\" \\ $HOME 100%" }, "keep": { "attempts": 1 } }]);
    let (daemon, files) = one(&backend, &rows)?;
    let (scope, service) = (daemon.scope, format!("{name}.service"));
    let [file, environment] = <[PathBuf; 2]>::try_from(files.keys().cloned().collect::<Vec<_>>()).map_err(|paths| io::Error::other(format!("{paths:?}")))?;

    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Load(files.clone()))], "a first plan loads the unit");
    let Status::Running { pid } = settled(Os::Linux, scope, &name, |status| matches!(status, Status::Running { pid: _ })).await? else { return Err(io::Error::other("no process")) };
    assert!(environ(pid.get()).await?.contains(b"TEXT=x\ny\rz \"q\" \\ $HOME 100%".as_slice()), "decision 384: a variable reaches the program as written");
    let states = [state(scope, "is-enabled", &service).await?, state(scope, "is-active", &service).await?];
    assert_eq!(states, ["enabled", "active"], "section 08.2 row 01: a unit that starts at login or boot is enabled under `WantedBy=` and started");
    let mut modes = Vec::new();
    for path in [&file, &environment] {
        modes.push(fs_err::tokio::metadata(path).await?.permissions().mode() & 0o777);
    }
    assert_eq!(modes, [0o644, 0o600], "decision 239: the environment file at mode 0600, and the unit, which holds no variable, at 0644");
    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Unchanged)], "a second plan of the same document changes nothing");

    for (edit, script, of_unit) in EDITS {
        let before = observed_status(On::Here, Os::Linux, scope, &name).await.map_err(io::Error::other)?;
        by_hand(scope, script, if of_unit { &file } else { &environment }).await?;
        assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Reload(files.clone()))], "decision 235: {edit} is seen and reloaded");
        let after = settled(Os::Linux, scope, &name, |status| matches!(status, Status::Running { pid: _ }) && *status != before).await?;
        assert_ne!(after, before, "after {edit} the reloaded unit runs as a process of its own, its count of starts reset");
        assert!(!fs_err::tokio::try_exists(file.with_extension("service.d")).await?, "after {edit} no drop-in of a person's stays");
        assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Unchanged)], "after {edit} the reloaded unit is as wanted");
    }

    assert_eq!(applied(&backend, &json!([])).await?, vec![removal(&name, scope, files.keys().cloned())], "decision 240: a unit no row wants is removed with its files");
    assert_eq!(settled(Os::Linux, scope, &name, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed unit is unloaded");
    assert_eq!(state(scope, "is-active", &service).await?, "inactive", "the removed unit runs nothing");
    assert_eq!((fs_err::tokio::try_exists(&file).await?, fs_err::tokio::try_exists(&environment).await?), (false, false), "the removed unit's files are gone");
    assert_eq!(applied(&backend, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

/// A manual daemon is written unloaded and linked under no target, a person's start of it is reloaded under new bytes and linked under none, and
/// its row's removal removes its files (decision 405 and section 08.2 row 01).
#[rstest]
#[case::user("user")]
#[case::system("system")]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
#[tokio::test]
async fn inside_a_manual_unit_is_written_unloaded_reloaded_once_started_by_hand_and_removed_with_its_row(#[case] stated: &str) -> io::Result<()> {
    let backend = format!("zirbana-trial-manual-{stated}");
    let name = format!("zirbana.{backend}.local.idler");
    let rows = json!([{ "id": "daemon:idler", "command": ["/usr/bin/sleep", "600"], "scope": stated, "keep": { "start": "manual" } }]);
    let (daemon, files) = one(&backend, &rows)?;
    let (scope, service) = (daemon.scope, format!("{name}.service"));
    let environment = files.keys().find(|path| path.extension().is_some_and(|extension| extension == "env")).cloned().ok_or(io::ErrorKind::NotFound)?;

    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Write(files.clone()))], "a manual daemon is written");
    assert_eq!(observed_status(On::Here, Os::Linux, scope, &name).await.map_err(io::Error::other)?, Status::Unloaded, "and its unit is not loaded");
    let states = [state(scope, "is-enabled", &service).await?, state(scope, "is-active", &service).await?];
    assert_eq!(states, ["static", "inactive"], "section 08.2 row 01: a manual unit holds no `[Install]` section, so no `enable` links it");
    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Unchanged)], "a second plan changes nothing");

    succeeded(ran(scope == Scope::System, &systemctl(scope, &["start", &service])).await?)?;
    let started = settled(Os::Linux, scope, &name, |status| matches!(status, Status::Running { pid: _ })).await?;
    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Unchanged)], "a started manual unit on its wanted bytes is unchanged");
    by_hand(scope, r#"printf 'ADDED=by-hand\n' >> "$1""#, &environment).await?;
    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Reload(files.clone()))], "decision 405: a started manual unit is reloaded");
    let reloaded = settled(Os::Linux, scope, &name, |status| matches!(status, Status::Running { pid: _ }) && *status != started).await?;
    assert_ne!(reloaded, started, "the reloaded manual unit runs as a process of its own");
    assert_eq!(state(scope, "is-enabled", &service).await?, "static", "decision 405: the reload links nothing");

    assert_eq!(applied(&backend, &json!([])).await?, vec![removal(&name, scope, files.keys().cloned())], "its row's removal removes its files");
    assert_eq!(settled(Os::Linux, scope, &name, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed manual unit is unloaded");
    let exist = [fs_err::tokio::try_exists(files.keys().next().ok_or(io::ErrorKind::NotFound)?).await?, fs_err::tokio::try_exists(&environment).await?];
    assert_eq!(exist, [false, false], "the removed manual unit's files are gone");
    assert_eq!(applied(&backend, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

/// A unit a person left running with its files deleted and the manager reloaded is listed by its manager, a user's kept loaded by the link of
/// its `enable` that now dangles, and a plan whose rows want none stops it in its own scope, removes that link, and leaves nothing listed
/// (decision 431, open row 160).
#[rstest]
#[case::user("user")]
#[case::system("system")]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
#[tokio::test]
async fn inside_a_running_unit_whose_files_a_person_removed_is_stopped_by_a_plan_that_wants_none(#[case] stated: &str) -> io::Result<()> {
    let backend = format!("zirbana-trial-orphan-{stated}");
    let name = format!("zirbana.{backend}.local.stray");
    let rows = json!([{ "id": "daemon:stray", "command": ["/usr/bin/sleep", "600"], "scope": stated }]);
    let (daemon, files) = one(&backend, &rows)?;
    let scope = daemon.scope;
    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Load(files.clone()))], "a first plan loads the unit");
    assert_matches!(settled(Os::Linux, scope, &name, |status| matches!(status, Status::Running { pid: _ })).await?, Status::Running { pid: _ }, "the loaded unit runs");

    let paths = files.keys().map(|path| path.display().to_string()).collect::<Vec<_>>();
    succeeded(ran(scope == Scope::System, &[["rm", "-f"].as_slice(), &paths.iter().map(String::as_str).collect::<Vec<_>>()].concat()).await?)?;
    succeeded(ran(scope == Scope::System, &systemctl(scope, &["daemon-reload"])).await?)?;
    assert_matches!(observed_status(On::Here, Os::Linux, scope, &name).await.map_err(io::Error::other)?, Status::Running { pid: _ }, "a unit whose files are gone runs on");
    assert_eq!(applied(&backend, &json!([])).await?, vec![removal(&name, scope, [])], "decision 431: a listed unit no file holds is removed in its scope");
    assert_eq!(settled(Os::Linux, scope, &name, |status| *status == Status::Unloaded).await?, Status::Unloaded, "decision 431: the removal unloads its job");
    assert_eq!(state(scope, "is-active", &format!("{name}.service")).await?, "inactive", "the removed unit runs nothing");
    assert_eq!(applied(&backend, &json!([])).await?, vec![], "nothing is left to remove, its dangling link gone");
    Ok(())
}

/// A daemon whose row moves between scopes leaves the old scope's manager with its files and loads under the new one, and moving back after a
/// person deleted the new scope's files still stops the job the old plan loaded there (decisions 430 and 431).
#[test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
fn inside_a_unit_whose_scope_changes_leaves_its_old_manager_and_loads_under_the_new_one() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-moved";
    const NAME: &str = "zirbana.zirbana-trial-moved.local.mover";
    let rows = |scope: &str| json!([{ "id": "daemon:mover", "command": ["/usr/bin/sleep", "600"], "scope": scope }]);
    let (user, system) = (one(BACKEND, &rows("user"))?.1, one(BACKEND, &rows("system"))?.1);
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        assert_eq!(applied(BACKEND, &rows("user")).await?, vec![change(NAME, Scope::User, Act::Load(user.clone()))], "a first plan loads the user's unit");
        assert_matches!(settled(Os::Linux, Scope::User, NAME, |status| matches!(status, Status::Running { pid: _ })).await?, Status::Running { pid: _ }, "the user's unit runs");
        let moved = vec![removal(NAME, Scope::User, user.keys().cloned()), change(NAME, Scope::System, Act::Load(system.clone()))];
        assert_eq!(applied(BACKEND, &rows("system")).await?, moved, "decision 430: the user's files are removed before the system's unit loads");
        assert_eq!(settled(Os::Linux, Scope::User, NAME, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the user's manager no longer runs the unit");
        assert_matches!(settled(Os::Linux, Scope::System, NAME, |status| matches!(status, Status::Running { pid: _ })).await?, Status::Running { pid: _ }, "the system's manager runs it");
        assert_eq!(applied(BACKEND, &rows("system")).await?, vec![change(NAME, Scope::System, Act::Unchanged)], "the moved unit is as wanted");

        // A person deletes the system's files and reloads its manager, which runs the unit on, and the row moves back to the user.
        let paths = system.keys().map(|path| path.display().to_string()).collect::<Vec<_>>();
        succeeded(ran(true, &[["rm", "-f"].as_slice(), &paths.iter().map(String::as_str).collect::<Vec<_>>()].concat()).await?)?;
        succeeded(ran(true, &["systemctl", "daemon-reload"]).await?)?;
        let back = vec![removal(NAME, Scope::System, []), change(NAME, Scope::User, Act::Load(user.clone()))];
        assert_eq!(applied(BACKEND, &rows("user")).await?, back, "decision 431: the system's job, whose files are gone, is stopped before the user's loads");
        assert_eq!(settled(Os::Linux, Scope::System, NAME, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the system's manager no longer runs the unit");
        assert_eq!(applied(BACKEND, &json!([])).await?, vec![removal(NAME, Scope::User, user.keys().cloned())], "its row's removal removes the user's unit");
        assert_eq!(settled(Os::Linux, Scope::User, NAME, |status| *status == Status::Unloaded).await?, Status::Unloaded, "the removed unit is unloaded");
        assert_eq!(applied(BACKEND, &json!([])).await?, vec![], "nothing is left to remove");
        Ok(())
    })
}

/// The timer of `tend` under a user's manager: a load enables and starts the timer, which `list-timers` then lists, and leaves the service it
/// starts unrun, a reload starts it again, and a removal disables and stops it, its files gone (decision 489, open row 176).
#[test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
fn inside_the_tend_timer_is_enabled_and_started_reloaded_and_disabled_never_its_service() -> io::Result<()> {
    let (name, files) = (tend(Scope::User, Path::new(HOME)), timer(Os::Linux, Scope::User, Path::new(HOME), env!("CARGO_PKG_VERSION"))?);
    let (unit, service) = (format!("{name}.timer"), format!("{name}.service"));
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        let states = async || io::Result::Ok([state(Scope::User, "is-enabled", &unit).await?, state(Scope::User, "is-active", &unit).await?, state(Scope::User, "is-active", &service).await?]);
        let listed = async || io::Result::Ok(text(succeeded(ran(false, &systemctl(Scope::User, &["list-timers", "--all", "--plain", "--no-legend", &unit])).await?)?.stdout)?.contains(&unit));
        changed(On::Here, Os::Linux, Path::new(HOME), &change(&name, Scope::User, Act::Load(files.clone()))).await.map_err(io::Error::other)?;
        assert_eq!((states().await?, listed().await?), (["enabled", "active", "inactive"].map(str::to_owned), true), "decision 489: a load enables and starts the timer alone");
        changed(On::Here, Os::Linux, Path::new(HOME), &change(&name, Scope::User, Act::Reload(files.clone()))).await.map_err(io::Error::other)?;
        assert_eq!((states().await?, listed().await?), (["enabled", "active", "inactive"].map(str::to_owned), true), "decision 489: a reload restarts the timer alone");
        changed(On::Here, Os::Linux, Path::new(HOME), &change(&name, Scope::User, Act::Remove(files.keys().cloned().collect()))).await.map_err(io::Error::other)?;
        let exist = files.keys().map(fs_err::exists).collect::<io::Result<Vec<_>>>()?;
        assert_eq!((state(Scope::User, "is-active", &unit).await?, listed().await?, exist), ("inactive".to_owned(), false, vec![false, false]), "decision 489: a removal disables and stops it");
        Ok(())
    })
}

/// `apply`'s install of the engine under a user's manager, this file's build standing for the engine: a first plan writes the copy and loads the
/// timer, which runs that copy, a second changes nothing, and the timer's removal leaves no file of it (decision 488).
#[test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
fn inside_the_install_writes_the_copy_then_loads_the_timer_and_a_second_plan_changes_nothing() -> io::Result<()> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let (engine, home) = (env::current_exe()?, Path::new(HOME));
    let copy = kept(Scope::User, home, Own::Engine { version: VERSION });
    let files = timer(Os::Linux, Scope::User, home, VERSION)?;
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        let install = async || {
            let held = contents(On::Here, files.keys().map(PathBuf::as_path)).await.map_err(io::Error::other)?;
            io::Result::Ok(installed(
                VERSION,
                !same(On::Here, &engine, &copy).await.map_err(io::Error::other)?,
                Scope::User,
                tend(Scope::User, home),
                files.clone(),
                &held,
                timed(On::Here, Os::Linux, Scope::User, &tend(Scope::User, home)).await.map_err(io::Error::other)?,
            ))
        };
        let first = install().await?;
        assert_eq!((first.differs, &first.timer), (true, &change(&tend(Scope::User, home), Scope::User, Act::Load(files.clone()))), "decision 488: a first plan writes the copy and loads the timer");
        placed(On::Here, false, Some(&(copy.clone(), engine.clone()))).await.map_err(io::Error::other)?;
        changed(On::Here, Os::Linux, home, &first.timer).await.map_err(io::Error::other)?;
        let mode = fs_err::tokio::metadata(&copy).await?.permissions().mode() & 0o777;
        let states = [state(Scope::User, "is-enabled", &format!("{}.timer", tend(Scope::User, home))).await?, state(Scope::User, "is-active", &format!("{}.timer", tend(Scope::User, home))).await?];
        assert_eq!(
            (same(On::Here, &engine, &copy).await.map_err(io::Error::other)?, mode, states),
            (true, 0o755, ["enabled", "active"].map(str::to_owned)),
            "decision 488: the copy holds the engine, and its timer runs"
        );
        let second = install().await?;
        assert_eq!((second.differs, &second.timer), (false, &change(&tend(Scope::User, home), Scope::User, Act::Unchanged)), "decision 488: a second plan changes nothing");
        changed(On::Here, Os::Linux, home, &change(&tend(Scope::User, home), Scope::User, Act::Remove(files.keys().cloned().collect()))).await.map_err(io::Error::other)?;
        fs_err::tokio::remove_dir_all(copy.parent().ok_or(io::ErrorKind::NotFound)?).await
    })
}

/// A daemon writing one numbered line every 20 milliseconds to its log under a limit of 1 KiB, which systemd opened for it with `append:`, is
/// rotated by a sweep as it writes: the log is copied to `.1` and truncated in place, and every number it wrote is found once, in order, across
/// the two files (decisions 236, 485, and 486).
#[test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
fn inside_a_log_a_sweep_rotates_as_its_daemon_writes_loses_no_line() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-rotate";
    const NAME: &str = "zirbana.zirbana-trial-rotate.local.writer";
    let rows = json!([{ "id": "daemon:writer", "command": ["/bin/sh", "-c", "i=0; while :; do i=$((i+1)); echo $i; sleep 0.02; done"], "logs": { "maxSize": "1KiB" } }]);
    let log = kept(Scope::User, Path::new(HOME), Own::Log { name: NAME });
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        applied(BACKEND, &rows).await?;
        for _ in 0..300 {
            // The log is absent until the daemon's first line.
            if match fs_err::tokio::metadata(&log).await {
                Err(absent) if absent.kind() == io::ErrorKind::NotFound => 0,
                metadata => metadata?.len(),
            } > 1024
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let trim = trimmed(Os::Linux, &tend::held(Os::Linux, Scope::User, Path::new(HOME)).await?);
        assert_eq!(trim, Trim { rotated: BTreeSet::from([NAME.to_owned()]), ..Trim::default() }, "decision 485: the unit's limit rotates its log past 1 KiB");
        tidied(Scope::User, Path::new(HOME), trim, core::num::NonZero::<usize>::MIN).await.map_err(|failed| io::Error::other(format!("{failed:?}")))?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        applied(BACKEND, &json!([])).await?;
        let written = [fs_err::tokio::read_to_string(log.with_added_extension("1")).await?, fs_err::tokio::read_to_string(&log).await?];
        let numbers = written.iter().flat_map(|text| text.lines()).map(str::parse::<u64>).collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?;
        assert!(written[0].len() > 1024 && !written[1].is_empty(), "decision 236: `.1` holds the log past its limit, and the live file what came after: {written:?}");
        assert_eq!(numbers, (1_u64..).take(numbers.len()).collect::<Vec<_>>(), "decision 236: every line is found once, in order, across `.1` and the live file");
        for file in [log.with_added_extension("1"), log] {
            fs_err::tokio::remove_file(file).await?;
        }
        Ok(())
    })
}

/// Trial [20]: `MemoryMax=` and `CPUQuota=` of the unit the driver writes hold under a lingering user's manager, read back from the unit's own
/// `memory.max` and `cpu.max` (decision 237, section 08.3).
#[tokio::test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
async fn inside_memory_and_processors_of_a_user_unit_hold_under_its_lingering_manager() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-limits";
    const NAME: &str = "zirbana.zirbana-trial-limits.local.limits";
    // 300 MiB is 300 × 1024 × 1024 = 314572800 bytes, and two processors are a quota of 200000 µs in each period of systemd's 100000 µs.
    let rows = json!([{ "id": "daemon:limits", "command": ["/usr/bin/sleep", "infinity"], "limits": { "memory": "300MiB", "cpus": 2 } }]);
    applied(BACKEND, &rows).await?;
    settled(Os::Linux, Scope::User, NAME, |status| matches!(status, Status::Running { pid: _ })).await?;
    let group = text(succeeded(ran(false, &systemctl(Scope::User, &["show", "--property", "ControlGroup", "--value", &format!("{NAME}.service")])).await?)?.stdout)?;
    let limits = [fs_err::tokio::read_to_string(format!("/sys/fs/cgroup{group}/memory.max")).await?, fs_err::tokio::read_to_string(format!("/sys/fs/cgroup{group}/cpu.max")).await?];
    applied(BACKEND, &json!([])).await?;
    assert_eq!(limits, ["314572800\n", "200000 100000\n"], "`MemoryMax=314572800` and `CPUQuota=200%` of {NAME} in {group}");
    Ok(())
}

/// Each argument of a command reaches its program as written, and a program at a path holding a space, `$`, and `%` runs, from
/// the `ExecStart=` the driver writes. An argument is written in double quotes where it holds a character outside `A-Z a-z 0-9 _ . / : @ + , = -`,
/// with `\` and `"` escaped, a line break and a carriage return written as `\n` and `\r`, since systemd ends a line at either
/// (`src/basic/fileio.c` of systemd 262.2), `$` and `%` doubled, and no other character escaped, since a quoted word keeps every other character
/// (`systemd.syntax(7)`, `src/basic/extract-word.c`).
#[tokio::test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
async fn inside_each_argument_reaches_its_program_as_written_from_a_path_holding_a_space_a_dollar_and_a_percent() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-escapes";
    const NAME: &str = "zirbana.zirbana-trial-escapes.local.escapes";
    // One argument per character the quoting decides: each that is escaped, each that is doubled, each a quoted word keeps as it is, an argument
    // that is a lone `;`, which unquoted would end the command, and an empty one.
    const ARGUMENTS: [&str; 16] = ["first\nsecond", "a\rb", r"back\slash", r"trailing\", r"a\nb", r#"say "hi""#, "it's", "$HOME", "${HOME}", "100%", "%n", ";", "", "tab\there", "two words", "café"];
    // A script that runs `printf` with each argument it was given, at a path whose space, `$`, and `%` the unit quotes and doubles, since a copy of
    // `printf` itself runs as nothing on Ubuntu 26.04, whose `coreutils` picks its program by the name it was run as.
    const PROGRAM: &str = "/opt/zirbana trial/print $x %n";
    by_hand(Scope::System, r#"mkdir -p "${1%/*}" && printf '#!/bin/sh\nexec printf "$@"\n' > "$1" && chmod 0755 "$1""#, Path::new(PROGRAM)).await?;
    let command = [[PROGRAM, "[%s]"].as_slice(), &ARGUMENTS].concat();
    applied(BACKEND, &json!([{ "id": "daemon:escapes", "command": command, "keep": { "restart": "never" } }])).await?;
    let ended = settled(Os::Linux, Scope::User, NAME, |status| matches!(status, Status::Exited { code: _ })).await?;
    let log = kept(Scope::User, Path::new(HOME), Own::Log { name: NAME });
    let printed = fs_err::tokio::read_to_string(&log).await?;
    applied(BACKEND, &json!([])).await?;
    fs_err::tokio::remove_file(&log).await?;
    by_hand(Scope::System, r#"rm -rf "${1%/*}""#, Path::new(PROGRAM)).await?;
    assert_eq!((ended, printed), (Status::Exited { code: 0 }, ARGUMENTS.map(|argument| ["[", argument, "]"].concat()).concat()), "what `printf [%s]` at {PROGRAM:?} printed of each argument");
    Ok(())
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
    let within = |subject: &str, program: &[&str], holds: &dyn Fn(&Output) -> bool| {
        let last = awaited(30, || docker(&[["exec", name].as_slice(), program].concat()), holds)?;
        holds(&last).ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, format!("{name} reached no {subject} in 30 seconds")))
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

#[rstest]
#[case::debian_13("zirbana-trial-systemd-unit-debian-13", "debian:13", "apt.Dockerfile")]
#[case::ubuntu_26_04("zirbana-trial-systemd-unit-ubuntu-26-04", "ubuntu:26.04", "apt.Dockerfile")]
#[case::ubuntu_24_04("zirbana-trial-systemd-unit-ubuntu-24-04", "ubuntu:24.04", "apt.Dockerfile")]
#[case::fedora_45("zirbana-trial-systemd-unit-fedora-45", "fedora:45", "dnf.Dockerfile")]
#[case::almalinux_10("zirbana-trial-systemd-unit-almalinux-10", "almalinux:10", "dnf.Dockerfile")]
#[case::rocky_linux_10("zirbana-trial-systemd-unit-rocky-linux-10", "rockylinux/rockylinux:10", "dnf.Dockerfile")]
fn the_driver_carries_out_each_change_of_a_user_and_a_system_unit(#[case] container: &str, #[case] base: &'static str, #[case] dockerfile: &str) -> io::Result<()> {
    const INSIDE: [&str; 12] = [
        "systemd_keeps_a_unit::inside_a_log_a_sweep_rotates_as_its_daemon_writes_loses_no_line",
        "systemd_keeps_a_unit::inside_a_manual_unit_is_written_unloaded_reloaded_once_started_by_hand_and_removed_with_its_row::case_1_user",
        "systemd_keeps_a_unit::inside_a_manual_unit_is_written_unloaded_reloaded_once_started_by_hand_and_removed_with_its_row::case_2_system",
        "systemd_keeps_a_unit::inside_a_running_unit_whose_files_a_person_removed_is_stopped_by_a_plan_that_wants_none::case_1_user",
        "systemd_keeps_a_unit::inside_a_running_unit_whose_files_a_person_removed_is_stopped_by_a_plan_that_wants_none::case_2_system",
        "systemd_keeps_a_unit::inside_a_unit_is_loaded_left_reloaded_after_each_hand_edit_and_removed_with_its_row::case_1_user",
        "systemd_keeps_a_unit::inside_a_unit_is_loaded_left_reloaded_after_each_hand_edit_and_removed_with_its_row::case_2_system",
        "systemd_keeps_a_unit::inside_a_unit_whose_scope_changes_leaves_its_old_manager_and_loads_under_the_new_one",
        "systemd_keeps_a_unit::inside_each_argument_reaches_its_program_as_written_from_a_path_holding_a_space_a_dollar_and_a_percent",
        "systemd_keeps_a_unit::inside_memory_and_processors_of_a_user_unit_hold_under_its_lingering_manager",
        "systemd_keeps_a_unit::inside_the_install_writes_the_copy_then_loads_the_timer_and_a_second_plan_changes_nothing",
        "systemd_keeps_a_unit::inside_the_tend_timer_is_enabled_and_started_reloaded_and_disabled_never_its_service",
    ];
    let executable = musl("live", &["--package", "zirbana-live-tests", "--test", "live"])?;
    let (host, uid) = started(container, base, dockerfile)?;
    succeeded(docker(&["cp", executable.as_str(), &format!("{}:{PROGRAM}", host.name)])?)?;
    let runtime = format!("XDG_RUNTIME_DIR=/run/user/{uid}");
    let ran = docker(&["exec", "--user", "zirbana-trial", "--env", &runtime, "--workdir", HOME, &host.name, PROGRAM, "--include-ignored", "--test-threads", "1", "systemd_keeps_a_unit::inside_"])?;
    let (stdout, stderr) = (String::from_utf8_lossy(&ran.stdout).into_owned(), String::from_utf8_lossy(&ran.stderr).into_owned());
    let version = text(succeeded(docker(&["exec", &host.name, "systemctl", "--version"])?)?.stdout)?;
    writeln!(io::stdout(), "[{container}] {version}\n{stdout}")?;
    let passed = stdout.lines().filter_map(|line| line.strip_prefix("test ")?.strip_suffix(" ... ok")).collect::<BTreeSet<_>>();
    assert_eq!((ran.status.code(), passed), (Some(0), BTreeSet::from(INSIDE)), "each case inside {container} passes\n{stdout}\n{stderr}");
    Ok(())
}
