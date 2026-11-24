//! The plan of the daemons of one environment on one host: each daemon `resolved` gives, the bytes its supervisor reads, and the status of its
//! job, against every file the supervisor driver read, give one change per daemon's name, as data a driver carries out.
//!
//! Written ahead of its code from `DESIGN.md` sections 08.2 to 08.4, decisions [205], [233] to [235], [239] to [241], [383], [405], [421], [430],
//! [431], and [441] of its section 16, rule [11] of `STANDARD.md` section 02, `research/phase-05-plan.md` section 03 row [06] and section 04.6, and
//! the readings of `systemctl show` in `research/this-computer.md` section 07. The interface these tests call, in `zirbana_planner::supervisor`
//! and `zirbana_document`, with no file read or written, no job loaded, and no command run:
//! - `Rendered::{Launchd(Vec<u8>), Systemd(Unit)}`: what a host's supervisor reads for one daemon, the bytes `property_list` gives on a Mac or the
//!   `Unit` that `unit` gives on Linux, deriving `Debug`
//! - `planned(backend: &Name, environment: &Name, home: &Path, wanted: &[(Daemon<Keep>, Rendered, Status)], held: &BTreeMap<PathBuf, Vec<u8>>,
//!   loaded: &BTreeSet<String>) -> Vec<Change>`: the plan of the daemons of `environment` of `backend`, each wanted daemon resolved
//!   (`zirbana_document::Daemon<zirbana_resolver::Keep>`) beside what its supervisor reads and the `Status` the driver read of its job, against
//!   `held`, each file the driver read with its bytes, of any name, under the folders of both scopes' supervisor and of the engine, and `loaded`,
//!   each name under the prefix the supervisor lists as loaded (decision [431])
//! - `unit_status(unit: &str, exit: i32, output: &str) -> Result<Status, ParseStatusError>`: the `Status` that `systemctl show` of `MainPID`, `ExecMainCode`,
//!   `ExecMainStatus`, and `NeedDaemonReload` printed for a unit with that exit code (decision [421]), beside `status` of `launchctl list`, and
//!   `ParseStatusError` naming its command, `systemctl show <unit>`
//! - `Change::{Load { name, files }, Reload { name, files }, Write { name, files }, Unchanged { name }, Remove { name, files }}`, each `name` a
//!   daemon's `zirbana.<backend>.<environment>.<name>` (section 08.4 row [01]) as a `String`, `files` of the first three a
//!   `BTreeMap<PathBuf, Vec<u8>>` of every file the daemon's supervisor reads, and `files` of `Remove` a `BTreeSet<PathBuf>`; `Change` derives
//!   `Debug`, `PartialEq`, and `Eq`
//! - `Own::Upload { name, file }` and `Own::Engine { version }` return to `Own` with this slice, `kept` placing them at `daemons/<name>/<file>` and
//!   `engine/<version>/zirbana` of the engine's folder (decision [241])
//! - `CommandLine { program: Program, arguments: Vec<String> }` and `Program::{Bare(String), Absolute(String)}` of `zirbana_document`, which
//!   `Daemon::command` decodes into from its list's first item and the rest, with `Program: FromStr` refusing a program that is neither a name with
//!   no `/` nor a path from `/` as `Refusal::Value { rule: Rule::Program, found }` of `zirbana_types`, and the schema of `command` still a list of
//!   strings of one item at least (decision [441]); each derives `Debug`, `PartialEq`, and `Eq`
//!
//! Where each file sits (section 08.3 row [03], section 08.4 rows [01] and [02], decision [239]): a property list at
//! `<home>/Library/LaunchAgents/<name>.plist` under user scope and `/Library/LaunchDaemons/<name>.plist` under system scope; a unit at
//! `<home>/.config/systemd/user/<name>.service` under user scope and `/etc/systemd/system/<name>.service` under system scope, beside its
//! environment file at `kept(scope, home, Own::Environment { name })`.
//!
//! What each change is, by the bytes on disk and the status of the job (decisions [235] and [405]):
//! - A daemon's bytes differ where any file its supervisor reads is absent from `held` or holds other bytes, and a job is loaded where its status
//!   is anything but `Status::Unloaded` (decision [233])
//! - `Load`: a daemon whose start is not `'manual'` and whose job is unloaded, each of its files written and its job loaded, whatever its bytes
//! - `Reload`: a daemon whose job is loaded and whose bytes differ, whatever its start, its files rewritten and its job reloaded, with no `enable`
//!   for a manual one (decision [405])
//! - `Write`: a daemon whose start is `'manual'`, whose job is unloaded, and whose bytes differ, its files written and its job left unloaded
//! - `Unchanged`: a daemon whose bytes are equal and whose job is loaded, or whose start is `'manual'` and whose bytes are equal
//! - `Remove`: a name under the prefix `zirbana.<backend>.<environment>.` that a held file carries and no wanted daemon has, its job unloaded and
//!   each held file of that name removed, a held file's name being the prefix and the first dot-free word after it, where that word is a `Name`
//!   (decision [240]), and a name `loaded` lists that no wanted daemon has and no held file carries, with no file (decision [431])
//! - The plan holds one change per name, and two where a held file of a wanted name sits at a path its wanted files lack: its `Remove` first, then
//!   its wanted change (decision [430]), in byte order of the names, since order that reaches a plan comes from an ordered map (rule [11] of
//!   `STANDARD.md` section 02)
//!
//! What a driver carries out for each change is the driver's, and a live case of `live-tests`: `bootout` while it exits 36, `enable`, and
//! `bootstrap` on launchd, `disable` for a manual job, `daemon-reload`, `enable`, and a restart on systemd, and `daemon-reload` alone for a `Write`
//! (section 08.4 row [05], decision [234]), mode 0600 (decision [239]), the domain `gui/<uid>` or `user/<uid>` by the owner of `/dev/console`
//! (decision [231]) and of each removed file by its folder (decision [430]), and the unit file of a unit with `NeedDaemonReload=yes` left out of
//! `held` (decision [235]), which a live case of `systemd_keeps_a_unit.rs` shows by equal bytes written back after a hand edit.
//!
//! Left open by the specs and the accepted picks, and tested nowhere here:
//! - An uploaded binary and the own copy as changes of the plan (decision [241]), and lingering for `'boot'` under user scope (section 08.2 row
//!   [01]), each per daemon or per host

use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use proptest::collection::btree_set;
use proptest::prelude::{prop_assert_eq, proptest};
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use zirbana_document::{CommandLine, Daemon, Document, DocumentError, Program, Scope, decoded};
use zirbana_planner::supervisor::{Change, Own, Rendered, Status, Unit, kept, planned, unit_status};
use zirbana_resolver::{Keep, Resources, Os, resolved};
use zirbana_types::{Name, Refusal, Rule};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Home of the user on the Mac of each launchd case.
const MAC_HOME: &str = "/Users/dev";

/// Home of the user on the Linux computer of each systemd case.
const LINUX_HOME: &str = "/home/dev";

/// Name of the daemon `sync` of backend `tools` in `local`.
const SYNC: &str = "zirbana.tools.local.sync";

/// Property list of `sync` under user scope.
const AGENT: &str = "/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist";

/// Unit of `sync` under user scope.
const USER_UNIT: &str = "/home/dev/.config/systemd/user/zirbana.tools.local.sync.service";

/// Environment file of `sync` under user scope.
const USER_ENV: &str = "/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env";

/// Bytes of the wanted property list of `sync`, written by hand: the plan compares bytes and reads none.
const PLIST: &[u8] = b"<plist of zirbana.tools.local.sync, as wanted>";

/// Bytes of a property list of `sync` that a person edited.
const EDITED: &[u8] = b"<plist of zirbana.tools.local.sync, edited by hand>";

/// Text of the wanted unit of `sync`.
const SERVICE: &str = "[Service]\nExecStart=/opt/sync/sync --watch\n";

/// Text of the wanted environment file of `sync`.
const ENVIRONMENT: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin\n";

/// A job running as a process.
const RUNNING: Status = Status::Running { pid: NonZero::new(4_242).unwrap() };

/// A document of backend `tools` whose `local` holds these daemons, decoded.
fn local(daemons: &str) -> Result<Document, DocumentError> { decoded(format!(r#"{{"schema":"{VERSION}","backend":"tools","local":{{"daemons":[{daemons}]}}}}"#).as_bytes()) }

/// The daemon `sync` of command `/opt/sync/sync --watch`, with these fields after its command.
fn sync(fields: &str) -> String { format!(r#"{{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]{fields}}}"#) }

/// Every daemon `resolved` gives a document on a system: the one place the suite builds a resolved daemon, and it reads no field of one.
fn resolved_daemons(document: &Document, system: Os) -> Result<Vec<Daemon<Keep>>, Box<dyn Error>> {
    let Resources { containers: _, daemons, instances: _ } = resolved(document, system).map_err(|refusals| refusals.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))?;
    Ok(daemons)
}

/// The one daemon of a document on a system.
fn only(document: &Document, system: Os) -> Result<Daemon<Keep>, Box<dyn Error>> {
    <[Daemon<Keep>; 1]>::try_from(resolved_daemons(document, system)?).map(|[daemon]| daemon).map_err(|daemons| format!("{} daemons where the document declares one", daemons.len()).into())
}

/// Held files as the driver read them.
fn held(files: &[(&str, &[u8])]) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, bytes)| (PathBuf::from(path), bytes.to_vec())).collect() }

/// Paths as a removal names them.
fn paths(paths: &[&str]) -> BTreeSet<PathBuf> { paths.iter().map(PathBuf::from).collect() }

/// The plan of backend `tools` in `local` under a home, with no job loaded but those `wanted` states.
fn plan(home: &str, wanted: &[(Daemon<Keep>, Rendered, Status)], files: &[(&str, &[u8])]) -> Result<Vec<Change>, Box<dyn Error>> { loaded_plan(home, wanted, files, &[]) }

/// The plan of backend `tools` in `local` under a home, with these names listed as loaded.
fn loaded_plan(home: &str, wanted: &[(Daemon<Keep>, Rendered, Status)], files: &[(&str, &[u8])], loaded: &[&str]) -> Result<Vec<Change>, Box<dyn Error>> {
    let loaded = loaded.iter().map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
    Ok(planned(&Name::try_new("tools")?, &Name::try_new("local")?, Path::new(home), wanted, &held(files), &loaded))
}

/// The unit and environment file of `sync`, as `unit` gives them.
fn sync_unit() -> Rendered { Rendered::Systemd(Unit { service: SERVICE.to_owned(), environment: ENVIRONMENT.to_owned() }) }

// --- [LAUNCHD]

#[rstest]
#[case::no_file_and_no_job("", None, Status::Unloaded, Change::Load { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
// A loaded job with no file was loaded from bytes the engine cannot see, so it is reloaded (DESIGN [235]).
#[case::no_file_and_a_running_job("", None, RUNNING, Change::Reload { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
#[case::edited_file_and_no_job("", Some(EDITED), Status::Unloaded, Change::Load { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
#[case::edited_file_and_a_running_job("", Some(EDITED), RUNNING, Change::Reload { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
// `launchctl list` prints a loaded job alone, so a last run's exit or signal is a loaded job (DESIGN [233]).
#[case::edited_file_and_a_job_that_exited("", Some(EDITED), Status::Exited { code: 3 }, Change::Reload { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
#[case::edited_file_and_a_job_a_signal_ended(
    "",
    Some(EDITED),
    Status::Signalled { signal: const { NonZero::new(9).unwrap() } },
    Change::Reload { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) }
)]
#[case::wanted_file_and_a_running_job("", Some(PLIST), RUNNING, Change::Unchanged { name: SYNC.to_owned() })]
#[case::wanted_file_and_a_job_that_exited("", Some(PLIST), Status::Exited { code: 0 }, Change::Unchanged { name: SYNC.to_owned() })]
// Presence is read by status (DESIGN 08.4[04], [235]): a wanted file whose job is gone is loaded again.
#[case::wanted_file_and_no_job("", Some(PLIST), Status::Unloaded, Change::Load { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
// A manual daemon is written and not loaded (ruling on `apply`, DESIGN 08.2[01]).
#[case::manual_with_no_file(r#","keep":{"start":"manual"}"#, None, Status::Unloaded, Change::Write { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
#[case::manual_with_an_edited_file(r#","keep":{"start":"manual"}"#, Some(EDITED), Status::Unloaded, Change::Write { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) })]
#[case::manual_with_its_wanted_file(r#","keep":{"start":"manual"}"#, Some(PLIST), Status::Unloaded, Change::Unchanged { name: SYNC.to_owned() })]
// A manual job a person started stays as it runs.
#[case::manual_with_its_wanted_file_started_by_hand(r#","keep":{"start":"manual"}"#, Some(PLIST), RUNNING, Change::Unchanged { name: SYNC.to_owned() })]
// A manual job a person started runs on under its new bytes (DESIGN [405], [235]).
#[case::manual_with_an_edited_file_started_by_hand(
    r#","keep":{"start":"manual"}"#,
    Some(EDITED),
    RUNNING,
    Change::Reload { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) }
)]
fn launchd_daemon_is_planned_from_its_bytes_on_disk_and_the_status_of_its_job(
    #[case] fields: &str,
    #[case] file: Option<&[u8]>,
    #[case] status: Status,
    #[case] want: Change,
) -> Result<(), Box<dyn Error>> {
    let daemon = only(&local(&sync(fields))?, Os::Macos)?;
    let files = file.map(|bytes| (AGENT, bytes)).into_iter().collect::<Vec<_>>();
    assert_eq!(plan(MAC_HOME, &[(daemon, Rendered::Launchd(PLIST.to_vec()), status)], &files)?, vec![want], "fields: {fields}, held: {file:?}");
    Ok(())
}

#[test]
fn launchd_daemon_under_system_scope_is_planned_in_the_system_folder() -> Result<(), Box<dyn Error>> {
    let daemon = only(&local(&sync(r#","scope":"system""#))?, Os::Macos)?;
    let want = Change::Load { name: SYNC.to_owned(), files: held(&[("/Library/LaunchDaemons/zirbana.tools.local.sync.plist", PLIST)]) };
    // DESIGN 08.3[03]: `/Library/LaunchDaemons` under system scope, whatever the home.
    assert_eq!(plan(MAC_HOME, &[(daemon, Rendered::Launchd(PLIST.to_vec()), Status::Unloaded)], &[])?, vec![want], "a system daemon with no file");
    Ok(())
}

#[test]
fn plan_names_the_backend_the_environment_and_the_daemon_under_its_home() -> Result<(), Box<dyn Error>> {
    let document = decoded(format!(r#"{{"schema":"{VERSION}","backend":"search-tools","local":{{"daemons":[{{"id":"daemon:indexer","command":["/opt/sync/sync"]}}]}}}}"#).as_bytes())?;
    let daemon = only(&document, Os::Macos)?;
    let changes = planned(
        &Name::try_new("search-tools")?,
        &Name::try_new("home")?,
        Path::new("/Users/ops"),
        &[(daemon, Rendered::Launchd(PLIST.to_vec()), Status::Unloaded)],
        &BTreeMap::new(),
        &BTreeSet::new(),
    );
    let want = Change::Load { name: "zirbana.search-tools.home.indexer".to_owned(), files: held(&[("/Users/ops/Library/LaunchAgents/zirbana.search-tools.home.indexer.plist", PLIST)]) };
    assert_eq!(changes, vec![want], "DESIGN 08.4[01], 08.3[03]: search-tools, home, indexer, /Users/ops");
    Ok(())
}

// --- [SYSTEMD]

#[rstest]
#[case::no_files_and_no_job("", None, None, Status::Unloaded, Change::Load { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) })]
#[case::wanted_files_and_a_running_job("", Some(SERVICE), Some(ENVIRONMENT), RUNNING, Change::Unchanged { name: SYNC.to_owned() })]
#[case::wanted_files_and_no_job(
    "",
    Some(SERVICE),
    Some(ENVIRONMENT),
    Status::Unloaded,
    Change::Load { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
// Each file decides alone: a variable changed by hand reloads a daemon whose unit is as wanted (DESIGN [239], [235]).
#[case::edited_environment_file(
    "",
    Some(SERVICE),
    Some("PATH=/opt/bin\n"),
    RUNNING,
    Change::Reload { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
#[case::edited_unit(
    "",
    Some("[Service]\nExecStart=/opt/sync/sync\n"),
    Some(ENVIRONMENT),
    RUNNING,
    Change::Reload { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
#[case::environment_file_gone(
    "",
    Some(SERVICE),
    None,
    Status::Exited { code: 1 },
    Change::Reload { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
#[case::unit_gone(
    "",
    None,
    Some(ENVIRONMENT),
    RUNNING,
    Change::Reload { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
#[case::manual_with_no_files(
    r#","keep":{"start":"manual"}"#,
    None,
    None,
    Status::Unloaded,
    Change::Write { name: SYNC.to_owned(), files: held(&[(USER_UNIT, SERVICE.as_bytes()), (USER_ENV, ENVIRONMENT.as_bytes())]) }
)]
fn systemd_daemon_is_planned_from_the_bytes_of_its_unit_and_its_environment_file(
    #[case] fields: &str,
    #[case] service: Option<&str>,
    #[case] environment: Option<&str>,
    #[case] status: Status,
    #[case] want: Change,
) -> Result<(), Box<dyn Error>> {
    let daemon = only(&local(&sync(fields))?, Os::Linux)?;
    let files = [service.map(|text| (USER_UNIT, text.as_bytes())), environment.map(|text| (USER_ENV, text.as_bytes()))].into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(plan(LINUX_HOME, &[(daemon, sync_unit(), status)], &files)?, vec![want], "fields: {fields}, unit: {service:?}, environment file: {environment:?}");
    Ok(())
}

#[test]
fn systemd_daemon_under_system_scope_is_planned_in_the_system_folders() -> Result<(), Box<dyn Error>> {
    let daemon = only(&local(&sync(r#","scope":"system""#))?, Os::Linux)?;
    let files = held(&[("/etc/systemd/system/zirbana.tools.local.sync.service", SERVICE.as_bytes()), ("/var/lib/zirbana/daemons/zirbana.tools.local.sync.env", ENVIRONMENT.as_bytes())]);
    // DESIGN 08.3[03] and [239]: `/etc/systemd/system`, and the environment file in `/var/lib/zirbana` of decision [205].
    assert_eq!(plan(LINUX_HOME, &[(daemon, sync_unit(), Status::Unloaded)], &[])?, vec![Change::Load { name: SYNC.to_owned(), files }], "a system daemon with no file");
    Ok(())
}

// --- [REMOVAL]

#[rstest]
#[case::property_list_no_row_wants(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist"], vec![Change::Remove {
    name: "zirbana.tools.local.old".to_owned(),
    files: paths(&["/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist"]),
}])]
#[case::system_property_list_no_row_wants(MAC_HOME, &["/Library/LaunchDaemons/zirbana.tools.local.old.plist"], vec![Change::Remove {
    name: "zirbana.tools.local.old".to_owned(),
    files: paths(&["/Library/LaunchDaemons/zirbana.tools.local.old.plist"]),
}])]
// A name's unit and environment file leave together.
#[case::unit_and_environment_file_no_row_wants(
    LINUX_HOME,
    &["/home/dev/.config/systemd/user/zirbana.tools.local.old.service", "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"],
    vec![Change::Remove {
        name: "zirbana.tools.local.old".to_owned(),
        files: paths(&["/home/dev/.config/systemd/user/zirbana.tools.local.old.service", "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"]),
    }]
)]
#[case::environment_file_left_alone(LINUX_HOME, &["/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"], vec![Change::Remove {
    name: "zirbana.tools.local.old".to_owned(),
    files: paths(&["/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"]),
}])]
// The engine's own jobs share the shorter prefix and are never removed by it (DESIGN [240]).
#[case::own_colima_job(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.colima.plist"], vec![])]
#[case::own_tend_job(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tend.plist"], vec![])]
#[case::own_tend_timer(LINUX_HOME, &["/home/dev/.config/systemd/user/zirbana.tend.timer", "/home/dev/.config/systemd/user/zirbana.tend.service"], vec![])]
#[case::another_backend(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.shop.local.old.plist"], vec![])]
#[case::another_environment_of_its_backend(LINUX_HOME, &["/home/dev/.config/systemd/user/zirbana.tools.staging.old.service"], vec![])]
// A prefix ends at its dot: `local-two` and `tools-x` begin with the text of `local` and `tools` alone.
#[case::an_environment_whose_name_begins_with_its_own(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local-two.old.plist"], vec![])]
#[case::a_backend_whose_name_begins_with_its_own(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tools-x.local.old.plist"], vec![])]
#[case::a_job_of_another_program(MAC_HOME, &["/Users/dev/Library/LaunchAgents/com.example.sync.plist"], vec![])]
// A file named the prefix and one extension names no daemon (DESIGN [240]).
#[case::file_named_its_prefix(MAC_HOME, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.plist"], vec![])]
// A daemon's rotated logs leave with it, its name the first word after the prefix (DESIGN [236], [240]).
#[case::rotated_logs_of_an_unwanted_daemon(
    MAC_HOME,
    &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.web.plist", "/Users/dev/.zirbana/logs/zirbana.tools.local.web.log", "/Users/dev/.zirbana/logs/zirbana.tools.local.web.log.3"],
    vec![Change::Remove {
        name: "zirbana.tools.local.web".to_owned(),
        files: paths(&[
            "/Users/dev/Library/LaunchAgents/zirbana.tools.local.web.plist",
            "/Users/dev/.zirbana/logs/zirbana.tools.local.web.log",
            "/Users/dev/.zirbana/logs/zirbana.tools.local.web.log.3",
        ]),
    }]
)]
fn held_file_of_its_own_prefix_no_row_wants_is_removed_and_every_other_is_left(#[case] home: &str, #[case] files: &[&str], #[case] want: Vec<Change>) -> Result<(), Box<dyn Error>> {
    let files = files.iter().map(|path| (*path, b"<held>".as_slice())).collect::<Vec<_>>();
    assert_eq!(plan(home, &[], &files)?, want, "DESIGN 08.4[02], [240]: held {files:?}");
    Ok(())
}

#[test]
fn loaded_job_whose_file_is_gone_is_removed() -> Result<(), Box<dyn Error>> {
    let want = vec![Change::Remove { name: "zirbana.tools.local.web".to_owned(), files: BTreeSet::new() }];
    // DESIGN [431]: a name the supervisor lists as loaded that no row wants and no held file carries is unloaded.
    assert_eq!(loaded_plan(MAC_HOME, &[], &[], &["zirbana.tools.local.web"])?, want, "loaded `zirbana.tools.local.web`, nothing held");
    Ok(())
}

#[rstest]
// The engine's own jobs and other environments stay, whatever the supervisor lists (DESIGN [240]).
#[case::own_job(&["zirbana.colima", "zirbana.tend"])]
#[case::another_environment(&["zirbana.tools.staging.web"])]
// A loaded name a row wants is that row's.
#[case::wanted(&["zirbana.tools.local.sync"])]
fn loaded_name_outside_the_prefix_or_wanted_is_no_removal(#[case] loaded: &[&str]) -> Result<(), Box<dyn Error>> {
    let daemon = only(&local(&sync(""))?, Os::Macos)?;
    let want = vec![Change::Unchanged { name: SYNC.to_owned() }];
    assert_eq!(loaded_plan(MAC_HOME, &[(daemon, Rendered::Launchd(PLIST.to_vec()), RUNNING)], &[(AGENT, PLIST)], loaded)?, want, "DESIGN [240], [431]: loaded {loaded:?}");
    Ok(())
}

#[test]
fn daemon_whose_scope_changed_removes_its_old_file_before_its_change() -> Result<(), Box<dyn Error>> {
    let daemon = only(&local(&sync(""))?, Os::Macos)?;
    let old = "/Library/LaunchDaemons/zirbana.tools.local.sync.plist";
    let want = vec![Change::Remove { name: SYNC.to_owned(), files: paths(&[old]) }, Change::Load { name: SYNC.to_owned(), files: held(&[(AGENT, PLIST)]) }];
    // DESIGN [430]: wanted under user scope, its file held under system scope.
    assert_eq!(plan(MAC_HOME, &[(daemon, Rendered::Launchd(PLIST.to_vec()), Status::Unloaded)], &[(old, PLIST)])?, want, "held at {old}");
    Ok(())
}

#[test]
fn plan_of_no_daemon_and_no_file_is_empty() -> Result<(), Box<dyn Error>> {
    assert_eq!(plan(MAC_HOME, &[], &[])?, vec![], "no row and nothing held");
    Ok(())
}

// --- [WHOLE]

#[test]
fn every_daemon_and_every_file_of_its_prefix_takes_one_change_in_byte_order_of_names() -> Result<(), Box<dyn Error>> {
    // Rows written out of name order, so a plan in document order fails (rule [11] of `STANDARD.md` section 02).
    let document = local(
        r#"{"id":"daemon:sync","command":["/opt/sync/sync"]},
           {"id":"daemon:net","command":["/opt/net/net"]},
           {"id":"daemon:watch","command":["/opt/watch/watch"],"keep":{"start":"manual"}},
           {"id":"daemon:cache","command":["/opt/cache/cache"]}"#,
    )?;
    let mut jobs = BTreeMap::from([("sync", ("<sync>", RUNNING)), ("net", ("<net>", RUNNING)), ("watch", ("<watch>", Status::Unloaded)), ("cache", ("<cache>", Status::Unloaded))]);
    let wanted = resolved_daemons(&document, Os::Macos)?
        .into_iter()
        .map(|daemon| {
            let name = daemon.id.name.to_string();
            let (bytes, status) = jobs.remove(name.as_str()).ok_or_else(|| format!("no bytes and status for `{name}`"))?;
            Ok::<_, Box<dyn Error>>((daemon, Rendered::Launchd(bytes.as_bytes().to_vec()), status))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let agents = |name: &str| format!("/Users/dev/Library/LaunchAgents/zirbana.{name}.plist");
    let (sync, net, watch, cache, old) = (agents("tools.local.sync"), agents("tools.local.net"), agents("tools.local.watch"), agents("tools.local.cache"), agents("tools.local.old"));
    let (colima, shop) = (agents("colima"), agents("shop.local.sync"));
    let files = [(&sync, "<sync, edited>"), (&net, "<net>"), (&old, "<old>"), (&colima, "<colima>"), (&shop, "<shop>")].map(|(path, text)| (path.as_str(), text.as_bytes()));
    let want = vec![
        Change::Load { name: "zirbana.tools.local.cache".to_owned(), files: held(&[(cache.as_str(), "<cache>".as_bytes())]) },
        Change::Unchanged { name: "zirbana.tools.local.net".to_owned() },
        Change::Remove { name: "zirbana.tools.local.old".to_owned(), files: paths(&[old.as_str()]) },
        Change::Reload { name: "zirbana.tools.local.sync".to_owned(), files: held(&[(sync.as_str(), "<sync>".as_bytes())]) },
        Change::Write { name: "zirbana.tools.local.watch".to_owned(), files: held(&[(watch.as_str(), "<watch>".as_bytes())]) },
    ];
    assert_eq!(plan(MAC_HOME, &wanted, &files)?, want, "four rows of each kind, a stray file, and two files outside the prefix");
    Ok(())
}

// --- [SYSTEMD_STATUS]

/// What `systemctl show` prints of the four properties of decision [421] for a unit holding its loaded bytes, at the values systemd 257.13 read in
/// each state (`research/this-computer.md` section 07).
fn shown(pid: u32, code: u8, status: u8) -> String { format!("MainPID={pid}\nExecMainCode={code}\nExecMainStatus={status}\nNeedDaemonReload=no\n") }

#[rstest]
#[case::no_file_never_loaded(shown(0, 0, 0), Status::Unloaded)]
#[case::written_reloaded_never_started(shown(0, 0, 0), Status::Unloaded)]
#[case::enabled_and_started(shown(159, 0, 0), Status::Running { pid: const { NonZero::new(159).unwrap() } })]
// A daemon a person stopped reads the signal of the stop and stays as left.
#[case::stopped_by_systemctl_stop(shown(0, 2, 15), Status::Signalled { signal: const { NonZero::new(15).unwrap() } })]
// An enabled unit keeps the record of its last run, as launchd's `LastExitStatus` does.
#[case::enabled_exit_zero_under_on_failure(shown(0, 1, 0), Status::Exited { code: 0 })]
#[case::exit_two_waiting_to_restart(shown(0, 1, 2), Status::Exited { code: 2 })]
// systemd collects an unreferenced unit that exited 0 into the state of one never started.
#[case::exit_zero_under_no_collected(shown(0, 0, 0), Status::Unloaded)]
#[case::exit_three_under_no(shown(0, 1, 3), Status::Exited { code: 3 })]
#[case::killed_under_no(shown(0, 2, 9), Status::Signalled { signal: const { NonZero::new(9).unwrap() } })]
#[case::program_missing(shown(0, 1, 203), Status::Exited { code: 203 })]
#[case::start_limit_reached(shown(0, 1, 1), Status::Exited { code: 1 })]
#[case::running_with_its_file_removed(shown(360, 0, 0), Status::Running { pid: const { NonZero::new(360).unwrap() } })]
// Code 3, dumped, is a signal as code 2 is (DESIGN [421]).
#[case::dumped(shown(0, 3, 6), Status::Signalled { signal: const { NonZero::new(6).unwrap() } })]
fn systemctl_show_of_each_state_reads_as_its_status(#[case] output: String, #[case] want: Status) -> Result<(), Box<dyn Error>> {
    assert_eq!(unit_status("zirbana.tools.local.sync.service", 0, &output)?, want, "DESIGN [421]: output {output}");
    Ok(())
}

#[rstest]
// `ExecMainCode` 4 trapped, 5 stopped, and 6 continued end no run (DESIGN [421]).
#[case::trapped(0, shown(0, 4, 5))]
#[case::stopped(0, shown(0, 5, 19))]
#[case::continued(0, shown(0, 6, 18))]
#[case::process_id_of_no_number(0, "MainPID=x\nExecMainCode=0\nExecMainStatus=0\nNeedDaemonReload=no\n".to_owned())]
#[case::no_output(0, String::new())]
#[case::another_exit(1, shown(0, 0, 0))]
fn systemctl_show_of_another_code_exit_or_text_fails_naming_its_command(#[case] exit: i32, #[case] output: String) -> Result<(), Box<dyn Error>> {
    let unit = "zirbana.tools.local.sync.service";
    let message = unit_status(unit, exit, &output).err().ok_or_else(|| format!("a status read from exit {exit}, output: {output}"))?.to_string();
    // DESIGN [421]: the reading fails with its unit, exit, and output named, its command `systemctl show <unit>`.
    assert!(message.contains(&format!("systemctl show {unit}")) && message.contains(&exit.to_string()), "an error naming `systemctl show {unit}` and exit {exit}, got: {message}");
    Ok(())
}

// --- [OWN_FILES]

#[rstest]
#[case::uploaded_binary_under_user_scope(Scope::User, MAC_HOME, Own::Upload { name: SYNC, file: "syncd" }, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd")]
#[case::own_copy_under_system_scope(Scope::System, LINUX_HOME, Own::Engine { version: "1.4.2" }, "/var/lib/zirbana/engine/1.4.2/zirbana")]
fn engine_keeps_an_upload_and_its_own_copy_under_its_folder(#[case] scope: Scope, #[case] home: &str, #[case] own: Own<'_>, #[case] want: &str) {
    assert_eq!(kept(scope, Path::new(home), own), PathBuf::from(want), "DESIGN [205], [241]: home {home}");
}

// --- [PROGRAM]

/// A document of one daemon `sync` of this command, decoded, or the path of the field it is refused at.
fn commanded(command: &str) -> Result<Document, String> {
    local(&format!(r#"{{"id":"daemon:sync","command":{command}}}"#)).map_err(|error| match error {
        DocumentError::Shape(source) => source.path().to_string(),
        DocumentError::Rules(refusals) => format!("no field, and rules across fields: {refusals:?}"),
    })
}

#[rstest]
// A program holding `/` that does not begin with it is refused at its own item, and an argument at its own (DESIGN [383], [441]).
#[case::path_from_a_folder_inside(r#"["bin/sync","a"]"#, "local.daemons[0].command[0]")]
#[case::path_from_its_own_folder(r#"["./sync"]"#, "local.daemons[0].command[0]")]
#[case::program_of_no_text(r#"[""]"#, "local.daemons[0].command[0]")]
#[case::argument_that_is_no_text(r#"["sync",5]"#, "local.daemons[0].command[1]")]
fn daemon_command_is_refused_at_the_item_at_fault(#[case] command: &str, #[case] path: &str) {
    assert_eq!(commanded(command).map(|_| ()), Err(path.to_owned()), "command: {command}");
}

#[rstest]
#[case::path_from_the_root(r#"["/opt/sync/sync","--x=./a"]"#, CommandLine { program: Program::Absolute("/opt/sync/sync".to_owned()), arguments: vec!["--x=./a".to_owned()] })]
#[case::name_alone(r#"["sync"]"#, CommandLine { program: Program::Bare("sync".to_owned()), arguments: vec![] })]
fn daemon_command_decodes_into_its_program_and_its_arguments(#[case] command: &str, #[case] want: CommandLine) -> Result<(), Box<dyn Error>> {
    let got = commanded(command)?.local.and_then(|local| local.daemons.into_iter().next()).map(|daemon| daemon.command);
    // DESIGN [441]: an argument holding `/` is kept as written, since the rule reads the program alone.
    assert_eq!(got, Some(want), "command: {command}");
    Ok(())
}

#[rstest]
#[case::path_from_a_folder_inside("bin/sync")]
#[case::path_from_its_own_folder("./sync")]
#[case::program_of_no_text("")]
fn program_neither_a_name_nor_a_path_from_the_root_is_refused(#[case] text: &str) {
    assert_eq!(text.parse::<Program>(), Err(Refusal::Value { rule: Rule::Program, found: text.to_owned() }), "DESIGN [441]: program {text:?}");
}

// --- [PROPERTIES]

proptest! {
    /// Every wanted daemon and every name under the prefix that a held file alone carries take one change each, a load for an unloaded daemon and a
    /// removal for a held name, in byte order of names, and a held name outside the prefix takes none (rule [11] of `STANDARD.md` section 02,
    /// DESIGN [235], [240]).
    #[test]
    fn plan_names_each_wanted_and_each_stray_name_once_in_order(
        wanted in btree_set("[a-z][a-z0-9]{0,5}", 0..5),
        stray in btree_set("[a-z][a-z0-9]{0,5}", 0..5),
        foreign in btree_set("[a-z][a-z0-9]{0,5}", 0..3),
    ) {
        let failed = |error: Box<dyn Error>| TestCaseError::fail(error.to_string());
        let rows = wanted.iter().map(|name| format!(r#"{{"id":"daemon:{name}","command":["/opt/{name}"]}}"#)).collect::<Vec<_>>().join(",");
        let daemons = local(&rows).map_err(|error| TestCaseError::fail(error.to_string())).and_then(|document| resolved_daemons(&document, Os::Macos).map_err(failed))?;
        let jobs = daemons.into_iter().map(|daemon| (daemon, Rendered::Launchd(b"<wanted>".to_vec()), Status::Unloaded)).collect::<Vec<_>>();
        let agent = |name: &str| format!("/Users/dev/Library/LaunchAgents/zirbana.{name}.plist");
        let files = stray.iter().map(|name| agent(&format!("tools.local.{name}"))).chain(foreign.iter().map(|name| agent(&format!("shop.local.{name}")))).collect::<Vec<_>>();
        let held_files = files.iter().map(|path| (path.as_str(), b"<held>".as_slice())).collect::<Vec<_>>();
        let changes = plan(MAC_HOME, &jobs, &held_files).map_err(failed)?;
        // The reference: a union of two sets, each name of it a load where a row wants it and a removal otherwise.
        let want = wanted.union(&stray).map(|name| (format!("zirbana.tools.local.{name}"), wanted.contains(name))).collect::<Vec<_>>();
        let got = changes.iter().map(|change| match change {
            Change::Load { name, files: _ } => Ok((name.clone(), true)),
            Change::Remove { name, files: _ } => Ok((name.clone(), false)),
            Change::Reload { name: _, files: _ } | Change::Write { name: _, files: _ } | Change::Unchanged { name: _ } => Err(TestCaseError::fail(format!("unexpected change {change:?}"))),
        }).collect::<Result<Vec<_>, _>>()?;
        prop_assert_eq!(got, want, "wanted {:?}, stray {:?}, foreign {:?}", wanted, stray, foreign);
    }
}
