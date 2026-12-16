use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{env, thread};

use futures::{StreamExt as _, TryStreamExt as _, stream};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_docker::{Project, labels};
use zirbana_document::{Daemon, Keep, Name, Os, Restart, Scope, Start, Subject};
use zirbana_plan::{EngineHome, Own, kept};
use zirbana_supervisor::{
    Act, Change, Endpoint, File, Status, Trim, changed, contents, digested, files, housekeeping, installed, observed, placed, planned, prefixed, read_status, tidied, timed, timer, trimmed,
};

use crate::support::endpoint::guested;
use crate::support::{awaited, daemon, daemons, musl, settled, succeeded};

const HOME: &str = "/home/zirbana-trial";

const PROGRAM: &str = "/opt/zirbana-trial";

fn text(bytes: Vec<u8>) -> io::Result<String> { String::from_utf8(bytes).map(|text| text.trim_end_matches('\n').to_owned()).map_err(io::Error::other) }

async fn applied(backend: &str, rows: &Value) -> io::Result<Vec<Change>> {
    let (named, environment, wanted) = (Name::try_new(backend).map_err(io::Error::other)?, Name::try_new("local").map_err(io::Error::other)?, daemons(Os::Linux, backend, rows)?);
    let observation = observed(Endpoint::Here(Os::Linux), Path::new(HOME), &named, &environment, &wanted, NonZero::<usize>::MIN).await;
    let observation = observation.map_err(|failed| io::Error::other(format!("{failed:?}")))?;
    let stages = planned(Os::Linux, &prefixed(&named, &environment), Path::new(HOME), &wanted, &observation, &Subject::Local);
    let plan = stages.map_err(|failed| io::Error::other(format!("{failed:?}")))?.into_iter().flatten().collect::<Vec<_>>();
    stream::iter(&plan).then(|change| changed(Endpoint::Here(Os::Linux), Path::new(HOME), change)).try_collect::<()>().await.map_err(io::Error::other)?;
    Ok(plan)
}

async fn ran(root: bool, argv: &[&str]) -> io::Result<Output> {
    let sudo: &[&str] = if root { &["sudo", "-n"] } else { &[] };
    let mut words = iter::chain(sudo, argv);
    let program = words.next().ok_or(io::ErrorKind::InvalidInput)?;
    tokio::process::Command::new(program).args(words).stdin(Stdio::null()).kill_on_drop(true).output().await
}

fn systemctl<'word>(scope: Scope, arguments: &[&'word str]) -> Vec<&'word str> { iter::once("systemctl").chain((scope == Scope::User).then_some("--user")).chain(arguments.iter().copied()).collect() }

async fn state(scope: Scope, verb: &str, unit: &str) -> io::Result<String> { text(ran(false, &systemctl(scope, &[verb, unit])).await?.stdout) }

async fn by_hand(scope: Scope, script: &str, path: &Path) -> io::Result<()> { succeeded(ran(scope == Scope::System, &["sh", "-c", script, "sh", &path.display().to_string()]).await?).map(drop) }

fn one(backend: &str, rows: &Value) -> io::Result<(Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>, BTreeMap<PathBuf, File>)> {
    let daemon = daemon(Os::Linux, backend, rows)?;
    let rendered =
        files(Os::Linux, &prefixed(&Name::try_new(backend).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?), &daemon, Path::new(HOME)).map_err(io::Error::other)?;
    Ok((daemon, rendered))
}

fn reloaded(files: &BTreeMap<PathBuf, File>) -> Act { Act::Reload(files.clone()) }

fn removed(files: &BTreeMap<PathBuf, File>) -> Act { Act::Remove(files.keys().cloned().collect()) }

fn change(name: &str, scope: Scope, act: Act) -> Change { Change { name: name.to_owned(), scope, act, upload: None, ready: None } }

fn removal(name: &str, scope: Scope, files: impl IntoIterator<Item = PathBuf>) -> Change {
    let link = match scope {
        Scope::User => PathBuf::from(format!("{HOME}/.config/systemd/user/default.target.wants/{name}.service")),
        Scope::System => PathBuf::from(format!("/etc/systemd/system/multi-user.target.wants/{name}.service")),
    };
    change(name, scope, Act::Remove(files.into_iter().chain([link]).collect()))
}

async fn environ(pid: u32) -> io::Result<BTreeSet<Vec<u8>>> {
    Ok(succeeded(ran(true, &["cat", &format!("/proc/{pid}/environ")]).await?)?.stdout.split(|&byte| byte == 0).filter(|variable| !variable.is_empty()).map(<[u8]>::to_vec).collect())
}

#[rstest]
#[case::user("user")]
#[case::system("system")]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
#[tokio::test]
async fn inside_a_unit_is_loaded_left_reloaded_after_each_hand_edit_and_removed_with_its_row(#[case] stated: &str) -> io::Result<()> {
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
    let rows = json!([{ "id": "daemon:sleeper", "command": ["/usr/bin/sleep", "600"], "scope": stated, "env": { "TEXT": "x\ny\rz \"q\" \\ $HOME 100%" }, "keep": { "attempts": 1 } }]);
    let (daemon, files) = one(&backend, &rows)?;
    let (scope, service) = (daemon.scope, format!("{name}.service"));
    let [file, environment] = <[PathBuf; 2]>::try_from(files.keys().cloned().collect::<Vec<_>>()).map_err(|paths| io::Error::other(format!("{paths:?}")))?;

    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Load(files.clone()))], "a first plan loads the unit");
    let pid = match settled(Os::Linux, scope, &name, |status| matches!(status, Status::Running { pid: _ })).await? {
        Status::Running { pid } => Ok(pid),
        Status::Unloaded | Status::Exited { code: _ } | Status::Signalled { signal: _ } => Err(io::Error::other("no process")),
    }?;
    assert!(environ(pid.get()).await?.contains(b"TEXT=x\ny\rz \"q\" \\ $HOME 100%".as_slice()), "a variable reaches the program as written");
    let states = [state(scope, "is-enabled", &service).await?, state(scope, "is-active", &service).await?];
    assert_eq!(states, ["enabled", "active"], "a unit that starts at login or boot is enabled under `WantedBy=` and started");
    let modes = stream::iter([&file, &environment]).then(async |path| io::Result::Ok(fs_err::tokio::metadata(path).await?.permissions().mode() & 0o777)).try_collect::<Vec<_>>().await?;
    assert_eq!(modes, [0o644, 0o600], "the environment file at mode 0600, and the unit, which holds no variable, at 0644");
    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Unchanged)], "a second plan of the same document changes nothing");

    stream::iter(EDITS)
        .then(async |(edit, script, of_unit)| {
            let before = read_status(Endpoint::Here(Os::Linux), scope, &name).await.map_err(io::Error::other)?.status;
            by_hand(scope, script, if of_unit { &file } else { &environment }).await?;
            assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, reloaded(&files))], "{edit} is seen and reloaded");
            let after = settled(Os::Linux, scope, &name, |status| matches!(status, Status::Running { pid: _ }) && *status != before).await?;
            assert_ne!(after, before, "after {edit} the reloaded unit runs as a process of its own, its count of starts reset");
            assert!(!fs_err::tokio::try_exists(file.with_extension("service.d")).await?, "after {edit} no drop-in of a person's stays");
            assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Unchanged)], "after {edit} the reloaded unit is as wanted");
            Ok::<(), io::Error>(())
        })
        .try_collect::<()>()
        .await?;

    assert_eq!(applied(&backend, &json!([])).await?, vec![removal(&name, scope, files.keys().cloned())], "a unit no row wants is removed with its files");
    assert_eq!(settled(Os::Linux, scope, &name, |&status| status == Status::Unloaded).await?, Status::Unloaded, "the removed unit is unloaded");
    assert_eq!(state(scope, "is-active", &service).await?, "inactive", "the removed unit runs nothing");
    assert_eq!((fs_err::tokio::try_exists(&file).await?, fs_err::tokio::try_exists(&environment).await?), (false, false), "the removed unit's files are gone");
    assert_eq!(applied(&backend, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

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
    assert_eq!(read_status(Endpoint::Here(Os::Linux), scope, &name).await.map_err(io::Error::other)?.status, Status::Unloaded, "and its unit is not loaded");
    let states = [state(scope, "is-enabled", &service).await?, state(scope, "is-active", &service).await?];
    assert_eq!(states, ["static", "inactive"], "a manual unit holds no `[Install]` section, so no `enable` links it");
    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Unchanged)], "a second plan changes nothing");

    succeeded(ran(scope == Scope::System, &systemctl(scope, &["start", &service])).await?)?;
    let started = settled(Os::Linux, scope, &name, |status| matches!(status, Status::Running { pid: _ })).await?;
    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, Act::Unchanged)], "a started manual unit on its wanted bytes is unchanged");
    by_hand(scope, r#"printf 'ADDED=by-hand\n' >> "$1""#, &environment).await?;
    assert_eq!(applied(&backend, &rows).await?, vec![change(&name, scope, reloaded(&files))], "a started manual unit is reloaded");
    let reloaded = settled(Os::Linux, scope, &name, |status| matches!(status, Status::Running { pid: _ }) && *status != started).await?;
    assert_ne!(reloaded, started, "the reloaded manual unit runs as a process of its own");
    assert_eq!(state(scope, "is-enabled", &service).await?, "static", "the reload links nothing");

    assert_eq!(applied(&backend, &json!([])).await?, vec![removal(&name, scope, files.keys().cloned())], "its row's removal removes its files");
    assert_eq!(settled(Os::Linux, scope, &name, |&status| status == Status::Unloaded).await?, Status::Unloaded, "the removed manual unit is unloaded");
    let exist = [fs_err::tokio::try_exists(files.keys().next().ok_or(io::ErrorKind::NotFound)?).await?, fs_err::tokio::try_exists(&environment).await?];
    assert_eq!(exist, [false, false], "the removed manual unit's files are gone");
    assert_eq!(applied(&backend, &json!([])).await?, vec![], "nothing is left to remove");
    Ok(())
}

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
    assert_matches!(read_status(Endpoint::Here(Os::Linux), scope, &name).await.map_err(io::Error::other)?.status, Status::Running { pid: _ }, "a unit whose files are gone runs on");
    assert_eq!(applied(&backend, &json!([])).await?, vec![removal(&name, scope, [])], "a listed unit no file holds is removed in its scope");
    assert_eq!(settled(Os::Linux, scope, &name, |&status| status == Status::Unloaded).await?, Status::Unloaded, "the removal unloads its job");
    assert_eq!(state(scope, "is-active", &format!("{name}.service")).await?, "inactive", "the removed unit runs nothing");
    assert_eq!(applied(&backend, &json!([])).await?, vec![], "nothing is left to remove, its dangling link gone");
    Ok(())
}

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
        assert_eq!(applied(BACKEND, &rows("system")).await?, moved, "the user's files are removed before the system's unit loads");
        assert_eq!(settled(Os::Linux, Scope::User, NAME, |&status| status == Status::Unloaded).await?, Status::Unloaded, "the user's manager no longer runs the unit");
        assert_matches!(settled(Os::Linux, Scope::System, NAME, |status| matches!(status, Status::Running { pid: _ })).await?, Status::Running { pid: _ }, "the system's manager runs it");
        assert_eq!(applied(BACKEND, &rows("system")).await?, vec![change(NAME, Scope::System, Act::Unchanged)], "the moved unit is as wanted");

        let paths = system.keys().map(|path| path.display().to_string()).collect::<Vec<_>>();
        succeeded(ran(true, &[["rm", "-f"].as_slice(), &paths.iter().map(String::as_str).collect::<Vec<_>>()].concat()).await?)?;
        succeeded(ran(true, &["systemctl", "daemon-reload"]).await?)?;
        let back = vec![removal(NAME, Scope::System, []), change(NAME, Scope::User, Act::Load(user.clone()))];
        assert_eq!(applied(BACKEND, &rows("user")).await?, back, "the system's job, whose files are gone, is stopped before the user's loads");
        assert_eq!(settled(Os::Linux, Scope::System, NAME, |&status| status == Status::Unloaded).await?, Status::Unloaded, "the system's manager no longer runs the unit");
        assert_eq!(applied(BACKEND, &json!([])).await?, vec![removal(NAME, Scope::User, user.keys().cloned())], "its row's removal removes the user's unit");
        assert_eq!(settled(Os::Linux, Scope::User, NAME, |&status| status == Status::Unloaded).await?, Status::Unloaded, "the removed unit is unloaded");
        assert_eq!(applied(BACKEND, &json!([])).await?, vec![], "nothing is left to remove");
        Ok(())
    })
}

#[test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
fn inside_the_tend_timer_is_enabled_and_started_reloaded_and_disabled_never_its_service() -> io::Result<()> {
    let (name, files) = (housekeeping(EngineHome::User(Path::new(HOME))), timer(Os::Linux, EngineHome::User(Path::new(HOME))).map_err(io::Error::other)?);
    let (unit, service) = (format!("{name}.timer"), format!("{name}.service"));
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        let states = async || io::Result::Ok([state(Scope::User, "is-enabled", &unit).await?, state(Scope::User, "is-active", &unit).await?, state(Scope::User, "is-active", &service).await?]);
        let listed = async || io::Result::Ok(text(succeeded(ran(false, &systemctl(Scope::User, &["list-timers", "--all", "--plain", "--no-legend", &unit])).await?)?.stdout)?.contains(&unit));
        changed(Endpoint::Here(Os::Linux), Path::new(HOME), &change(&name, Scope::User, Act::Load(files.clone()))).await.map_err(io::Error::other)?;
        assert_eq!((states().await?, listed().await?), (["enabled", "active", "inactive"].map(str::to_owned), true), "a load enables and starts the timer alone");
        changed(Endpoint::Here(Os::Linux), Path::new(HOME), &change(&name, Scope::User, reloaded(&files))).await.map_err(io::Error::other)?;
        assert_eq!((states().await?, listed().await?), (["enabled", "active", "inactive"].map(str::to_owned), true), "a reload restarts the timer alone");
        changed(Endpoint::Here(Os::Linux), Path::new(HOME), &change(&name, Scope::User, removed(&files))).await.map_err(io::Error::other)?;
        let exist = files.keys().map(fs_err::exists).collect::<io::Result<Vec<_>>>()?;
        assert_eq!((state(Scope::User, "is-active", &unit).await?, listed().await?, exist), ("inactive".to_owned(), false, vec![false, false]), "a removal disables and stops it");
        Ok(())
    })
}

#[test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
fn inside_the_tend_timer_runs_its_copy_and_once_its_engine_folder_is_gone_removes_itself_at_its_next_start() -> io::Result<()> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let home = Path::new(HOME);
    let (name, files) = (housekeeping(EngineHome::User(home)), timer(Os::Linux, EngineHome::User(home)).map_err(io::Error::other)?);
    let (unit, service, copy, said) = (format!("{name}.timer"), format!("{name}.service"), kept(EngineHome::User(home), Own::Engine { version: VERSION }), home.join("zirbana-trial-said"));
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        fs_err::tokio::create_dir_all(copy.parent().ok_or(io::ErrorKind::NotFound)?).await?;
        fs_err::tokio::write(&copy, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n", said.display())).await?;
        fs_err::tokio::set_permissions(&copy, std::fs::Permissions::from_mode(0o755)).await?;
        changed(Endpoint::Here(Os::Linux), home, &change(&name, Scope::User, Act::Load(files.clone()))).await.map_err(io::Error::other)?;
        succeeded(ran(false, &systemctl(Scope::User, &["start", &service])).await?)?;
        let printed = fs_err::tokio::read_to_string(&said).await?;
        fs_err::tokio::remove_dir_all(kept(EngineHome::User(home), Own::Folder)).await?;
        let started = ran(false, &systemctl(Scope::User, &["start", &service])).await?;
        let link = home.join(".config/systemd/user/timers.target.wants").join(&unit);
        let exist = iter::chain(files.keys(), [&link]).map(fs_err::exists).collect::<io::Result<Vec<_>>>()?;
        let loaded = text(succeeded(ran(false, &systemctl(Scope::User, &["show", "--property=LoadState", "--value", &unit])).await?)?.stdout)?;
        let states = [loaded, state(Scope::User, "is-active", &unit).await?, state(Scope::User, "is-active", &service).await?];
        let folder = fs_err::tokio::try_exists(kept(EngineHome::User(home), Own::Folder)).await?;
        fs_err::tokio::remove_file(&said).await?;
        assert_eq!(printed, format!("tend\n--home\n{HOME}\n"), "with its copy present the timer's service runs it as `tend --home <home>`");
        assert_eq!(
            (started.status.code(), exist, states, folder),
            (Some(0), vec![false, false, false], ["not-found", "inactive", "inactive"].map(str::to_owned), false),
            "with its engine folder gone one start removes the timer's files and link, stops the timer, and makes no folder: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        Ok(())
    })
}

#[test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
fn inside_the_install_writes_the_copy_then_loads_the_timer_and_a_second_plan_changes_nothing() -> io::Result<()> {
    async fn same(engine: &Path, copy: &Path) -> io::Result<bool> {
        let held = digested(Endpoint::Here(Os::Linux), copy).await.map_err(io::Error::other)?;
        Ok(digested(Endpoint::Here(Os::Linux), engine).await.map_err(io::Error::other)? == held)
    }
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let (engine, home) = (env::current_exe()?, Path::new(HOME));
    let copy = kept(EngineHome::User(home), Own::Engine { version: VERSION });
    let files = timer(Os::Linux, EngineHome::User(home)).map_err(io::Error::other)?;
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        let install = async || {
            let held = contents(Endpoint::Here(Os::Linux), files.keys().map(PathBuf::as_path)).await.map_err(io::Error::other)?;
            io::Result::Ok(installed(
                EngineHome::User(home),
                !same(&engine, &copy).await?,
                files.clone(),
                &held,
                timed(Endpoint::Here(Os::Linux), Scope::User, &housekeeping(EngineHome::User(home))).await.map_err(io::Error::other)?,
            ))
        };
        let first = install().await?;
        assert_eq!((first.differs, &first.timer), (true, &change(&housekeeping(EngineHome::User(home)), Scope::User, Act::Load(files.clone()))), "a first plan writes the copy and loads the timer");
        placed(Endpoint::Here(Os::Linux), Scope::User, &(copy.clone(), engine.clone())).await.map_err(io::Error::other)?;
        changed(Endpoint::Here(Os::Linux), home, &first.timer).await.map_err(io::Error::other)?;
        let mode = fs_err::tokio::metadata(&copy).await?.permissions().mode() & 0o777;
        let states = [
            state(Scope::User, "is-enabled", &format!("{}.timer", housekeeping(EngineHome::User(home)))).await?,
            state(Scope::User, "is-active", &format!("{}.timer", housekeeping(EngineHome::User(home)))).await?,
        ];
        assert_eq!((same(&engine, &copy).await?, mode, states), (true, 0o755, ["enabled", "active"].map(str::to_owned)), "the copy holds the engine, and its timer runs");
        let second = install().await?;
        assert_eq!((second.differs, &second.timer), (false, &change(&housekeeping(EngineHome::User(home)), Scope::User, Act::Unchanged)), "a second plan changes nothing");
        changed(Endpoint::Here(Os::Linux), home, &change(&housekeeping(EngineHome::User(home)), Scope::User, removed(&files))).await.map_err(io::Error::other)?;
        fs_err::tokio::remove_dir_all(copy.parent().ok_or(io::ErrorKind::NotFound)?).await
    })
}

#[test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
fn inside_a_log_a_sweep_rotates_as_its_daemon_writes_keeps_each_line_once_in_order() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-rotate";
    const NAME: &str = "zirbana.zirbana-trial-rotate.local.writer";
    let rows = json!([{ "id": "daemon:writer", "command": ["/bin/sh", "-c", "i=0; while :; do i=$((i+1)); echo $i; sleep 0.02; done"], "logs": { "maxSize": "1KiB" } }]);
    let log = kept(EngineHome::User(Path::new(HOME)), Own::Log { name: NAME });
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        applied(BACKEND, &rows).await?;
        let sizes = stream::iter(0..300).then(async |_| match fs_err::tokio::metadata(&log).await {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => io::Result::Ok(0),
            metadata => Ok(metadata?.len()),
        });
        sizes
            .try_take_while(|&size| core::future::ready(Ok(size <= 1024)))
            .try_for_each(async |_| {
                tokio::time::sleep(Duration::from_millis(100)).await;
                Ok(())
            })
            .await?;
        let trim = trimmed(Os::Linux, EngineHome::User(Path::new(HOME)), &zirbana_supervisor::held(Os::Linux, EngineHome::User(Path::new(HOME))).await.map_err(io::Error::other)?);
        assert_eq!(trim, Trim { rotated: BTreeMap::from([(NAME.to_owned(), 4)]), ..Trim::default() }, "the unit's limit rotates its log past 1 KiB");
        tidied(EngineHome::User(Path::new(HOME)), trim, NonZero::<usize>::MIN).await.map_err(|failed| io::Error::other(format!("{failed:?}")))?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        applied(BACKEND, &json!([])).await?;
        let written = [fs_err::tokio::read_to_string(log.with_added_extension("1")).await?, fs_err::tokio::read_to_string(&log).await?];
        let [rotated, live] = written.each_ref().map(|text| text.lines().map(str::parse::<u64>).collect::<Result<Vec<_>, _>>());
        let (rotated, live) = (rotated.map_err(io::Error::other)?, live.map_err(io::Error::other)?);
        assert!(written[0].len() > 1024 && !written[1].is_empty(), "`.1` holds the log past its limit, and the live file what came after: {written:?}");
        let consecutive = |numbers: &[u64]| numbers.windows(2).all(|pair| matches!(pair, [first, second] if *second == first + 1));
        assert_eq!(
            (rotated.first(), consecutive(&rotated), consecutive(&live), rotated.last() < live.first()),
            (Some(&1), true, true, true),
            "`.1` from the first line and the live file after the truncation, each line once and in order, missing those of the copy's gap alone: {rotated:?} {live:?}"
        );
        stream::iter([log.with_added_extension("1"), log]).then(fs_err::tokio::remove_file).try_collect::<()>().await?;
        Ok(())
    })
}

#[tokio::test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
async fn inside_memory_and_processors_of_a_user_unit_hold_under_its_lingering_manager() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-limits";
    const NAME: &str = "zirbana.zirbana-trial-limits.local.limits";
    let rows = json!([{ "id": "daemon:limits", "command": ["/usr/bin/sleep", "infinity"], "limits": { "memory": "300MiB", "cpus": 2 } }]);
    applied(BACKEND, &rows).await?;
    settled(Os::Linux, Scope::User, NAME, |status| matches!(status, Status::Running { pid: _ })).await?;
    let group = text(succeeded(ran(false, &systemctl(Scope::User, &["show", "--property", "ControlGroup", "--value", &format!("{NAME}.service")])).await?)?.stdout)?;
    let limits = [fs_err::tokio::read_to_string(format!("/sys/fs/cgroup{group}/memory.max")).await?, fs_err::tokio::read_to_string(format!("/sys/fs/cgroup{group}/cpu.max")).await?];
    applied(BACKEND, &json!([])).await?;
    assert_eq!(limits, ["314572800\n", "200000 100000\n"], "`MemoryMax=314572800` and `CPUQuota=200%` of {NAME} in {group}");
    Ok(())
}

#[tokio::test]
#[ignore = "It loads units under the systemd of the computer that runs it, a container of `the_driver_carries_out_each_change_of_a_user_and_a_system_unit`"]
async fn inside_each_argument_reaches_its_program_as_written_from_a_path_holding_a_space_a_dollar_and_a_percent() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-escapes";
    const NAME: &str = "zirbana.zirbana-trial-escapes.local.escapes";
    const ARGUMENTS: [&str; 16] = ["first\nsecond", "a\rb", r"back\slash", r"trailing\", r"a\nb", r#"say "hi""#, "it's", "$HOME", "${HOME}", "100%", "%n", ";", "", "tab\there", "two words", "café"];
    const PROGRAM: &str = "/opt/zirbana trial/print $x %n";
    by_hand(Scope::System, r#"mkdir -p "${1%/*}" && printf '#!/bin/sh\nexec printf "$@"\n' > "$1" && chmod 0755 "$1""#, Path::new(PROGRAM)).await?;
    let command = [[PROGRAM, "[%s]"].as_slice(), &ARGUMENTS].concat();
    applied(BACKEND, &json!([{ "id": "daemon:escapes", "command": command, "keep": { "restart": "never" } }])).await?;
    let ended = settled(Os::Linux, Scope::User, NAME, |status| matches!(status, Status::Exited { code: _ })).await?;
    let log = kept(EngineHome::User(Path::new(HOME)), Own::Log { name: NAME });
    let printed = fs_err::tokio::read_to_string(&log).await?;
    applied(BACKEND, &json!([])).await?;
    fs_err::tokio::remove_file(&log).await?;
    by_hand(Scope::System, r#"rm -rf "${1%/*}""#, Path::new(PROGRAM)).await?;
    assert_eq!((ended, printed), (Status::Exited { code: 0 }, ARGUMENTS.map(|argument| ["[", argument, "]"].concat()).concat()), "what `printf [%s]` at {PROGRAM:?} printed of each argument");
    Ok(())
}

struct Host {
    name: String,
    pulled: Option<&'static str>,
    socket: PathBuf,
}

impl Drop for Host {
    fn drop(&mut self) {
        let removed = docker(&self.socket, &["rm", "--force", "--volumes", &self.name]).and_then(succeeded);
        let unbuilt = docker(&self.socket, &["image", "rm", &self.name]).and_then(succeeded);
        let unpulled = self.pulled.map_or(Ok(()), |base| if held(&self.socket, base)? { docker(&self.socket, &["image", "rm", base]).and_then(succeeded).map(drop) } else { Ok(()) });
        assert!(removed.is_ok() && unbuilt.is_ok() && unpulled.is_ok() || thread::panicking(), "the case removes {}: {removed:?} {unbuilt:?} {unpulled:?}", self.name);
    }
}

fn docker(socket: &Path, arguments: &[&str]) -> io::Result<Output> { Command::new("docker").args(arguments).env("DOCKER_HOST", format!("unix://{}", socket.display())).stdin(Stdio::null()).output() }

fn held(socket: &Path, reference: &str) -> io::Result<bool> {
    let inspected = Command::new("docker").args(["image", "inspect", reference]).env("DOCKER_HOST", format!("unix://{}", socket.display())).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
    Ok(inspected.success())
}

fn started(socket: &Path, name: &str, base: &'static str, dockerfile: &str) -> io::Result<(Host, String)> {
    const FOLDER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/systemd_keeps_a_unit");
    let within = |subject: &str, program: &[&str], holds: &dyn Fn(&Output) -> bool| {
        let last = awaited(30, || docker(socket, &[["exec", name].as_slice(), program].concat()), holds)?;
        holds(&last).ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, format!("{name} reached no {subject} in 30 seconds")))
    };
    let host = Host { name: name.to_owned(), pulled: (!held(socket, base)?).then_some(base), socket: socket.to_owned() };
    succeeded(docker(socket, &["build", "--quiet", "--build-arg", &format!("BASE={base}"), "--tag", name, "--file", &format!("{FOLDER}/{dockerfile}"), FOLDER])?)?;
    let trial = Project::Fixture { label: name.parse().map_err(io::Error::other)?, own: None };
    let labelled = labels(&trial).into_iter().flat_map(|(key, value)| ["--label".to_owned(), format!("{key}={value}")]).collect::<Vec<_>>();
    let run = ["run", "--detach", "--name", name, "--privileged", "--cgroupns=private", "--tmpfs", "/run", "--tmpfs", "/run/lock"];
    succeeded(docker(socket, &[run.as_slice(), &labelled.iter().map(String::as_str).collect::<Vec<_>>(), &[name]].concat())?)?;
    within("end of its boot", &["systemctl", "is-system-running", "--wait"], &|output| !output.stdout.is_empty())?;
    let uid = text(succeeded(docker(socket, &["exec", name, "id", "-u", "zirbana-trial"])?)?.stdout)?;
    succeeded(docker(socket, &["exec", name, "loginctl", "enable-linger", "zirbana-trial"])?)?;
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
    const INSIDE: [&str; 13] = [
        "systemd_keeps_a_unit::inside_a_log_a_sweep_rotates_as_its_daemon_writes_keeps_each_line_once_in_order",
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
        "systemd_keeps_a_unit::inside_the_tend_timer_runs_its_copy_and_once_its_engine_folder_is_gone_removes_itself_at_its_next_start",
    ];
    let executable = musl("live", &["--package", "zirbana-live-tests", "--test", "live"])?;
    let socket = tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(guested())?;
    let (host, uid) = started(&socket, container, base, dockerfile)?;
    succeeded(docker(&socket, &["cp", executable.as_str(), &format!("{}:{PROGRAM}", host.name)])?)?;
    let runtime = format!("XDG_RUNTIME_DIR=/run/user/{uid}");
    let ran =
        docker(&socket, &["exec", "--user", "zirbana-trial", "--env", &runtime, "--workdir", HOME, &host.name, PROGRAM, "--include-ignored", "--test-threads", "1", "systemd_keeps_a_unit::inside_"])?;
    let (stdout, stderr) = (String::from_utf8_lossy(&ran.stdout).into_owned(), String::from_utf8_lossy(&ran.stderr).into_owned());
    let version = text(succeeded(docker(&socket, &["exec", &host.name, "systemctl", "--version"])?)?.stdout)?;
    writeln!(io::stdout(), "[{container}] {version}\n{stdout}")?;
    let passed = stdout.lines().filter_map(|line| line.strip_prefix("test ")?.strip_suffix(" ... ok")).collect::<BTreeSet<_>>();
    assert_eq!((ran.status.code(), passed), (Some(0), BTreeSet::from(INSIDE)), "each case inside {container} passes\n{stdout}\n{stderr}");
    Ok(())
}
