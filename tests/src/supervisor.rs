use core::num::NonZero;
use core::{assert_matches, iter, time};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::{CommandLine, Daemon, Document, DocumentError, Program};
use zirbana_planner::PlanError;
use zirbana_planner::folder::Home;
use zirbana_planner::supervisor::{Act, Change, File, Observed, Shown, Status, disabled, files, labels, located, planned, prefixed, shown, timer};
use zirbana_resolver::{Keep, Resources, resolved};
use zirbana_types::{By, Duration, Field, Kind, Name, Os, Probe, Ready, Refusal, Rule, Scope, Subject, Supervisor};

use crate::document::decode;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Held {
    Absent,
    Wanted,
    Edited,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const SYNC: &str = "zirbana.tools.local.sync";

const MANUAL: &str = r#","keep":{"start":"manual"}"#;

const RUNNING: Status = Status::Running { pid: NonZero::new(4_242).unwrap() };

const STOP: time::Duration = time::Duration::from_secs(11);

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("a case meant to resolve is refused, first {}", .0.first())]
    Resolved(NEVec<Refusal>),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error("a case meant to plan fails, first {}", .0.first())]
    Planned(NEVec<PlanError>),
    #[error("a case resolves {0} daemons, where it states another count")]
    Daemons(usize),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn local(daemons: &str) -> Result<Document, DocumentError> { decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{daemons}]}}}}"#)) }

fn sync(fields: &str) -> Result<Document, DocumentError> { local(&format!(r#"{{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]{fields}}}"#)) }

fn daemons(document: &Document, os: Os) -> Result<Vec<Daemon<Keep, Scope>>, Failure> {
    let Resources { containers: _, daemons, instances: _ } = resolved(document, os).map_err(Failure::Resolved)?;
    Ok(daemons)
}

fn sole(document: &Document, os: Os) -> Result<Daemon<Keep, Scope>, Failure> {
    let [daemon] = <[_; 1]>::try_from(daemons(document, os)?).map_err(|daemons| Failure::Daemons(daemons.len()))?;
    Ok(daemon)
}

fn prefix() -> Result<String, Refusal> { Ok(prefixed(&Name::try_new("tools")?, &Name::try_new("local")?)) }

fn home(os: Os) -> &'static Path {
    Path::new(match os {
        Os::Macos => "/Users/dev",
        Os::Linux => "/home/dev",
    })
}

fn rendered(os: Os, daemon: &Daemon<Keep, Scope>) -> Result<BTreeMap<PathBuf, File>, Failure> { Ok(files(os, &prefix()?, daemon, home(os))?) }

fn bytes(files: &BTreeMap<PathBuf, File>) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, file)| (path.clone(), file.bytes.clone())).collect() }

fn held(paths: &[&str]) -> BTreeMap<PathBuf, Vec<u8>> { paths.iter().map(|path| (PathBuf::from(path), b"<held>".to_vec())).collect() }

fn staged(os: Os, wanted: &[Daemon<Keep, Scope>], files: &BTreeMap<PathBuf, Vec<u8>>, loaded: &[(&str, Scope, Status)]) -> Result<Vec<Vec<Change>>, Failure> {
    let listed = loaded.iter().map(|(name, scope, status)| (((*name).to_owned(), *scope), Shown { status: *status, reload: false, drop_ins: Vec::new() })).collect();
    let observed = Observed { held: files.clone(), loaded: listed, ..Observed::default() };
    planned(os, &prefix()?, home(os), wanted, &observed, &Subject::Local).map_err(Failure::Planned)
}

fn plan(os: Os, wanted: &[Daemon<Keep, Scope>], files: &BTreeMap<PathBuf, Vec<u8>>, loaded: &[(&str, Scope, Status)]) -> Result<Vec<Change>, Failure> {
    Ok(staged(os, wanted, files, loaded)?.into_iter().flatten().collect())
}

fn removal(name: &str, scope: Scope, paths: &[&str]) -> Change {
    Change { name: name.to_owned(), scope, act: Act::Remove { paths: paths.iter().map(PathBuf::from).collect(), within: STOP }, upload: None, ready: None }
}

const fn reloaded(files: BTreeMap<PathBuf, File>) -> Act { Act::Reload { files, within: STOP } }

fn found(programs: &[(Scope, &str, &str)]) -> BTreeMap<(Scope, String), PathBuf> { programs.iter().map(|(scope, program, path)| ((*scope, (*program).to_owned()), PathBuf::from(path))).collect() }

// --- [STATUS]

#[rstest]
#[case::job_running_beside_a_failed_run(
    Os::Macos,
    0,
    "{\n\t\"Label\" = \"zirbana.tools.local.sync\";\n\t\"LastExitStatus\" = 512;\n\t\"PID\" = 71692;\n};\n",
    Status::Running { pid: const { NonZero::new(71_692).unwrap() } }
)]
#[case::job_exited_three_beside_a_nested_process_id(Os::Macos, 0, "{\n\t\"_AdditionalProperties\" = {\n\t\t\"PID\" = 999;\n\t};\n\t\"LastExitStatus\" = 768;\n};\n", Status::Exited { code: 3 })]
#[case::job_aborted_with_a_core_dump(Os::Macos, 0, "{\n\t\"LastExitStatus\" = 134;\n};\n", Status::Signalled { signal: const { NonZero::new(6).unwrap() } })]
#[case::job_not_loaded(Os::Macos, 113, "Could not find service \"zirbana.tools.local.sync\" in domain for port\n", Status::Unloaded)]
#[case::unit_exited_two(Os::Linux, 0, "MainPID=0\nExecMainCode=1\nExecMainStatus=2\n", Status::Exited { code: 2 })]
#[case::unit_dumped_by_abort_in_another_order(Os::Linux, 0, "ExecMainStatus=6\nNeedDaemonReload=no\nExecMainCode=3\nMainPID=0\n", Status::Signalled { signal: const { NonZero::new(6).unwrap() } })]
#[case::unit_never_loaded(Os::Linux, 0, "MainPID=0\nExecMainCode=0\nExecMainStatus=0\n", Status::Unloaded)]
fn supervisor_answer_reads_as_the_status_of_its_job(#[case] os: Os, #[case] exit: u32, #[case] output: &str, #[case] want: Status) -> Result<(), PlanError> {
    assert_eq!(shown(os, SYNC, exit, output)?.status, want, "{os:?}, exit {exit}, output: {output}");
    Ok(())
}

#[rstest]
#[case::launchctl_exit_of_neither_list_nor_absence(Os::Macos, 5, "{\n\t\"PID\" = 42;\n};\n", Supervisor::Launchd)]
#[case::job_stopped_by_a_signal(Os::Macos, 0, "{\n\t\"LastExitStatus\" = 4991;\n};\n", Supervisor::Launchd)]
#[case::unit_trapped(Os::Linux, 0, "MainPID=0\nExecMainCode=4\nExecMainStatus=5\n", Supervisor::Systemd)]
#[case::unit_with_no_code(Os::Linux, 0, "MainPID=0\nExecMainStatus=0\n", Supervisor::Systemd)]
fn unreadable_answer_fails_naming_its_supervisor_label_exit_and_output(#[case] os: Os, #[case] exit: u32, #[case] output: &str, #[case] by: Supervisor) {
    assert_matches!(
        shown(os, SYNC, exit, output),
        Err(PlanError::Status { supervisor, label, exit: ended, output: printed }) if supervisor == by && label == SYNC && ended == exit && printed == output,
        "{by}, exit {exit}, output: {output}"
    );
}

#[rstest]
#[case::disabled("zirbana.tools.local.idler", true)]
#[case::start_of_a_disabled_label("zirbana.tools.local", false)]
fn override_database_holds_a_label_disabled_alone(#[case] label: &str, #[case] want: bool) {
    let printed = "\tdisabled services = {\n\t\t\"zirbana.tools.local.idler\" => disabled\n\t\t\"zirbana.tools.local.stray\" => enabled\n\t}\n";
    assert_eq!(disabled(printed, label), want, "`launchctl print-disabled` holding {label}");
}

#[test]
fn domain_answer_lists_the_loaded_labels_of_its_services_under_the_prefix_alone() -> Result<(), Refusal> {
    let printed = [
        "gui/501 = {",
        "\ttype = login",
        "\tendpoint destination = com.apple.xpc.launchd.domain.user.501",
        "\tservices = {",
        "\t\t   17473      1 \tapp.rasm.atelier.server",
        "\t\t       0      - \tzirbana.tools.local.sync",
        "\t\t   20474     -1 \tzirbana.tools.local.idler",
        "\t\t       0      0 \tzirbana.tools.production.sync",
        "\t}",
        "",
        "\texternally-hosted endpoints = {",
        "\t\t0x100263    M   A   zirbana.tools.local.relay",
        "\t}",
        "",
        "\tdisabled services = {",
        "\t\t\"zirbana.tools.local.stray\" => enabled",
        "\t\t\"zirbana.tools.local.idler\" => disabled",
        "\t}",
        "",
        "\tproperties = gui | gui login",
        "}",
    ]
    .join("\n");
    let want = BTreeSet::from(["zirbana.tools.local.idler", "zirbana.tools.local.sync"].map(str::to_owned));
    assert_eq!(labels(&printed, &prefix()?), want, "the services of `launchctl print gui/501` under `zirbana.tools.local.`, and no endpoint or override");
    Ok(())
}

// --- [PROGRAMS]

#[rstest]
#[case::found_for_its_own_scope(
    r#"{"id":"daemon:sync","command":["syncd","600"],"scope":"system"}"#,
    &[(Scope::User, "syncd", "/usr/bin/syncd"), (Scope::System, "syncd", "/usr/sbin/syncd")],
    "/usr/sbin/syncd"
)]
#[case::stated_from_the_root(r#"{"id":"daemon:sync","command":["/opt/sync/syncd","600"]}"#, &[(Scope::User, "syncd", "/usr/bin/syncd")], "/opt/sync/syncd")]
fn program_is_written_from_the_root_its_host_answered(#[case] daemon: &str, #[case] programs: &[(Scope, &str, &str)], #[case] want: &str) -> Result<(), Failure> {
    let written = located(daemons(&local(daemon)?, Os::Linux)?, &found(programs), &Subject::Local).map_err(Failure::Resolved)?;
    let commands = written.into_iter().map(|located| located.command).collect::<Vec<_>>();
    assert_eq!(commands, [CommandLine { program: want.parse::<Program>()?, arguments: vec!["600".to_owned()] }], "{daemon}, found {programs:?}");
    Ok(())
}

#[test]
fn each_program_its_host_lacks_or_answers_as_no_program_is_refused_naming_the_host_searched() -> Result<(), Failure> {
    let document = local(r#"{"id":"daemon:sync","command":["syncd"]},{"id":"daemon:net","command":["netd"]},{"id":"daemon:watch","command":["watchd"]}"#)?;
    let answers = found(&[(Scope::User, "netd", "/usr/bin/net*d"), (Scope::User, "watchd", "watchd")]);
    let searched = Subject::Thing { kind: Kind::Machine, name: Name::try_new("box")? };
    let sync = Subject::Thing { kind: Kind::Daemon, name: Name::try_new("sync")? };
    let mut want = vec![
        Refusal::Unresolved { subject: sync, names: Subject::Program("syncd".to_owned()), within: Box::new(searched.clone()) },
        Refusal::Value { rule: Rule::Program, found: "/usr/bin/net*d".to_owned() },
        Refusal::Value { rule: Rule::Program, found: "watchd".to_owned() },
    ];
    want.sort_by_key(ToString::to_string);
    let mut got = match located(daemons(&document, Os::Linux)?, &answers, &searched) {
        Err(refused) => Vec::from(refused),
        Ok(written) => return Err(Failure::Daemons(written.len())),
    };
    got.sort_by_key(ToString::to_string);
    assert_eq!(got, want, "`syncd` found nowhere on machine `box`, `netd` answered with a glob, `watchd` answered from no root");
    Ok(())
}

// --- [CHANGES]

#[rstest]
#[case::no_job_listed_and_no_file(Os::Macos, "", &[Held::Absent], None, Act::Load)]
#[case::job_listed_unloaded_beside_its_file(Os::Macos, "", &[Held::Wanted], Some(Status::Unloaded), Act::Load)]
#[case::signalled_job_beside_an_edited_file(
    Os::Macos,
    "",
    &[Held::Edited],
    Some(Status::Signalled { signal: const { NonZero::new(9).unwrap() } }),
    reloaded
)]
#[case::exited_job_with_no_file(Os::Macos, "", &[Held::Absent], Some(Status::Exited { code: 1 }), reloaded)]
#[case::running_job_beside_its_file(Os::Macos, "", &[Held::Wanted], Some(RUNNING), |_| Act::Unchanged)]
#[case::manual_unloaded_beside_an_edited_file(Os::Macos, MANUAL, &[Held::Edited], None, Act::Write)]
#[case::manual_unloaded_beside_its_file(Os::Macos, MANUAL, &[Held::Wanted], None, |_| Act::Unchanged)]
#[case::manual_started_by_hand_beside_an_edited_file(Os::Macos, MANUAL, &[Held::Edited], Some(RUNNING), reloaded)]
#[case::running_unit_beside_its_unit_and_an_edited_environment_file(Os::Linux, "", &[Held::Wanted, Held::Edited], Some(RUNNING), reloaded)]
fn daemon_is_planned_from_the_bytes_of_its_files_and_the_status_of_its_job(
    #[case] os: Os,
    #[case] fields: &str,
    #[case] disk: &[Held],
    #[case] job: Option<Status>,
    #[case] want: fn(BTreeMap<PathBuf, File>) -> Act,
) -> Result<(), Failure> {
    let daemon = sole(&sync(fields)?, os)?;
    let wanted = rendered(os, &daemon)?;
    let on_disk = iter::zip(&wanted, disk).filter_map(|((path, file), state)| match state {
        Held::Absent => None,
        Held::Wanted => Some((path.clone(), file.bytes.clone())),
        Held::Edited => Some((path.clone(), file.bytes.iter().map(|byte| byte ^ 0x20).collect())),
    });
    let changes = plan(os, &[daemon], &on_disk.collect(), job.map(|status| (SYNC, Scope::User, status)).as_slice())?;
    assert_eq!(changes, [Change { name: SYNC.to_owned(), scope: Scope::User, act: want(wanted), upload: None, ready: None }], "{os:?}, fields `{fields}`, files {disk:?}, job {job:?}");
    Ok(())
}

#[rstest]
#[case::launchd_whose_engine_waits_on_the_probe(Os::Macos, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd", true)]
#[case::systemd_whose_unit_waits_on_the_probe(Os::Linux, "/home/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd", false)]
fn load_carries_the_upload_of_its_daemon_and_the_probe_its_supervisor_leaves_and_an_unchanged_plan_neither(#[case] os: Os, #[case] copy: &str, #[case] gated: bool) -> Result<(), Failure> {
    let document = local(r#"{"id":"daemon:sync","command":["syncd","--watch"],"binary":{"file":"./bin/syncd"},"keep":{"ready":{"tcp":9100,"within":"30s"}}}"#)?;
    let daemon = sole(&document, os)?;
    let files = rendered(os, &daemon)?;
    let wanted = [daemon];
    let probe = Ready::Probe { probe: Probe::Tcp(const { NonZero::new(9100).unwrap() }), within: "30s".parse::<Duration>()? };
    let upload = (PathBuf::from(copy), PathBuf::from("./bin/syncd"));
    let copied = BTreeMap::from([(upload.0.clone(), [0x5A; 32]), (upload.1.clone(), [0x5A; 32])]);
    let ready = gated.then_some(Box::new(probe));
    let load = Change { name: SYNC.to_owned(), scope: Scope::User, act: Act::Load(files.clone()), upload: Some(upload), ready };
    let unchanged = Change { name: SYNC.to_owned(), scope: Scope::User, act: Act::Unchanged, upload: None, ready: None };
    let running = BTreeMap::from([((SYNC.to_owned(), Scope::User), Shown { status: RUNNING, reload: false, drop_ins: Vec::new() })]);
    let current = Observed { held: bytes(&files), loaded: running, digests: copied, nofile: None };
    let first = plan(os, &wanted, &BTreeMap::new(), &[])?;
    let again = planned(os, &prefix()?, home(os), &wanted, &current, &Subject::Local).map_err(Failure::Planned)?.into_iter().flatten().collect::<Vec<_>>();
    assert_eq!((first, again), (vec![load], vec![unchanged]), "{os:?}: `binary: file('./bin/syncd')` with `ready: {{ tcp: 9100, within: '30s' }}`, then its files and its copy as written");
    Ok(())
}

#[rstest]
#[case::unit_and_environment_file_with_its_link(
    Os::Linux,
    &["/home/dev/.config/systemd/user/zirbana.tools.local.old.service", "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env"],
    vec![removal("zirbana.tools.local.old", Scope::User, &[
        "/home/dev/.config/systemd/user/zirbana.tools.local.old.service",
        "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env",
        "/home/dev/.config/systemd/user/default.target.wants/zirbana.tools.local.old.service",
    ])]
)]
#[case::system_property_list(
    Os::Macos,
    &["/Library/LaunchDaemons/zirbana.tools.local.old.plist"],
    vec![removal("zirbana.tools.local.old", Scope::System, &["/Library/LaunchDaemons/zirbana.tools.local.old.plist"])]
)]
#[case::environment_whose_name_begins_with_its_own(Os::Macos, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local-two.old.plist"], vec![])]
#[case::word_that_is_no_name(Os::Macos, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.Old.plist"], vec![])]
#[case::file_outside_every_supervisor_and_engine_folder(Os::Macos, &["/Users/dev/Downloads/zirbana.tools.local.old.plist"], vec![])]
fn held_file_of_its_prefix_no_daemon_wants_is_removed_and_every_other_left(#[case] os: Os, #[case] paths: &[&str], #[case] want: Vec<Change>) -> Result<(), Failure> {
    assert_eq!(plan(os, &[], &held(paths), &[])?, want, "{os:?}, held {paths:?}");
    Ok(())
}

#[test]
fn stray_files_and_jobs_of_one_name_and_scope_are_one_removal() -> Result<(), Failure> {
    let (agent, manual, gone) = (
        "/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist",
        "/Users/dev/.zirbana/daemons/zirbana.tools.local.old.plist",
        "/Users/dev/Library/LaunchAgents/zirbana.tools.local.gone.plist",
    );
    let loaded = [("zirbana.tools.local.gone", Scope::User, RUNNING), ("zirbana.tools.local.lost", Scope::System, Status::Exited { code: 0 })];
    let want =
        vec![removal("zirbana.tools.local.gone", Scope::User, &[gone]), removal("zirbana.tools.local.lost", Scope::System, &[]), removal("zirbana.tools.local.old", Scope::User, &[manual, agent])];
    assert_eq!(plan(Os::Macos, &[], &held(&[agent, manual, gone]), &loaded)?, want, "two files of `old`, `gone` held and loaded, `lost` loaded alone");
    Ok(())
}

#[rstest]
#[case::moved_to_system_scope(
    Os::Linux,
    r#","scope":"system""#,
    &["/home/dev/.config/systemd/user/zirbana.tools.local.sync.service", "/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env"],
    removal(SYNC, Scope::User, &[
        "/home/dev/.config/systemd/user/zirbana.tools.local.sync.service",
        "/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env",
        "/home/dev/.config/systemd/user/default.target.wants/zirbana.tools.local.sync.service",
    ]),
    Act::Load
)]
#[case::turned_manual_while_running(
    Os::Macos,
    MANUAL,
    &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist"],
    removal(SYNC, Scope::User, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist"]),
    Act::Write
)]
fn daemon_leaves_the_files_it_no_longer_wants_before_its_own_change(
    #[case] os: Os,
    #[case] fields: &str,
    #[case] paths: &[&str],
    #[case] removed: Change,
    #[case] act: fn(BTreeMap<PathBuf, File>) -> Act,
) -> Result<(), Failure> {
    let daemon = sole(&sync(fields)?, os)?;
    let (scope, wanted) = (daemon.scope, rendered(os, &daemon)?);
    let want = vec![removed, Change { name: SYNC.to_owned(), scope, act: act(wanted), upload: None, ready: None }];
    assert_eq!(plan(os, &[daemon], &held(paths), &[(SYNC, Scope::User, RUNNING)])?, want, "{os:?}, fields `{fields}`, held {paths:?}, running under user scope");
    Ok(())
}

#[test]
fn removals_come_first_then_each_daemon_after_those_it_starts_after() -> Result<(), Failure> {
    let document = local(
        r#"{"id":"daemon:api","command":["/opt/api/api"],"after":["daemon:db"]},
           {"id":"daemon:cache","command":["/opt/cache/cache"],"after":["daemon:api"]},
           {"id":"daemon:db","command":["/opt/db/db"]},
           {"id":"daemon:web","command":["/opt/web/web"]}"#,
    )?;
    let stray = held(&["/home/dev/.config/systemd/user/zirbana.tools.local.old.service"]);
    let stages = staged(Os::Linux, &daemons(&document, Os::Linux)?, &stray, &[])?;
    let order = stages.into_iter().map(|stage| stage.into_iter().map(|change| change.name).collect::<Vec<_>>()).collect::<Vec<_>>();
    let named = |names: &[&str]| names.iter().map(|name| format!("zirbana.tools.local.{name}")).collect::<Vec<_>>();
    assert_eq!(order, [named(&["old"]), named(&["db", "web"]), named(&["api"]), named(&["cache"])], "the stray `old`, then db and web, api after db, cache after api");
    Ok(())
}

#[test]
fn each_user_daemon_past_its_manager_s_open_files_limit_is_refused() -> Result<(), Failure> {
    let document = local(
        r#"{"id":"daemon:net","command":["/opt/net/net"],"limits":{"files":524289}},
           {"id":"daemon:sync","command":["/opt/sync/sync"],"limits":{"files":524289}},
           {"id":"daemon:watch","command":["/opt/watch/watch"],"limits":{"files":524288}},
           {"id":"daemon:log","command":["/opt/log/log"],"scope":"system","limits":{"files":1048576}}"#,
    )?;
    let refused = |name| {
        Ok::<_, Refusal>(Refusal::Unhonored {
            subject: Box::new(Subject::Thing { kind: Kind::Daemon, name: Name::try_new(name)? }),
            field: Field::Files,
            by: By::Supervisor(Supervisor::Systemd),
            within: Box::new(Subject::Local),
        })
    };
    let want = [refused("net")?, refused("sync")?];
    let observed = Observed { nofile: Some(524_288), ..Observed::default() };
    let got = planned(Os::Linux, &prefix()?, home(Os::Linux), &daemons(&document, Os::Linux)?, &observed, &Subject::Local).map_err(Vec::from);
    assert_matches!(got.as_ref().map_err(Vec::as_slice), Err([PlanError::Refused(refusals)]) if refusals.iter().eq(&want), "a user manager whose hard limit is 524288 open files");
    Ok(())
}

#[rstest]
#[case::documents("/Users/dev/Documents/sync")]
#[case::below_the_desktop("/Users/dev/Desktop/tools/sync")]
#[case::downloads_itself("/Users/dev/Downloads")]
fn cwd_under_a_folder_tcc_guards_is_refused_on_a_mac(#[case] cwd: &str) -> Result<(), Failure> {
    let daemon = sole(&sync(&format!(r#","cwd":"{cwd}""#))?, Os::Macos)?;
    let got = planned(Os::Macos, &prefix()?, home(Os::Macos), &[daemon], &Observed::default(), &Subject::Local).map_err(Vec::from);
    let want = Refusal::Value { rule: Rule::WorkingDirectory, found: cwd.to_owned() };
    assert_matches!(got.as_ref().map_err(Vec::as_slice), Err([PlanError::Refused(refusals)]) if refusals.iter().eq([&want]), "`cwd: '{cwd}'` under home `/Users/dev`");
    Ok(())
}

#[rstest]
#[case::mac_name_extending_a_guarded_one(Os::Macos, "/Users/dev/Documentsync")]
#[case::mac_library(Os::Macos, "/Users/dev/Library/sync")]
#[case::mac_another_users_documents(Os::Macos, "/Users/ops/Documents/sync")]
#[case::linux_documents(Os::Linux, "/home/dev/Documents/sync")]
fn cwd_outside_the_folders_tcc_guards_on_a_mac_is_planned(#[case] os: Os, #[case] cwd: &str) -> Result<(), Failure> {
    let daemon = sole(&sync(&format!(r#","cwd":"{cwd}""#))?, os)?;
    let got = planned(os, &prefix()?, home(os), &[daemon], &Observed::default(), &Subject::Local).map_err(Vec::from);
    assert_matches!(got, Ok(_), "{os:?}, `cwd: '{cwd}'` under home {}", home(os).display());
    Ok(())
}

// --- [TIMER]

#[rstest]
#[case::user_agent(Os::Macos, Scope::User, &["/Users/dev/Library/LaunchAgents/zirbana.tend.785167436a92.plist"])]
#[case::system_daemon(Os::Macos, Scope::System, &["/Library/LaunchDaemons/zirbana.tend.44fc6530d01d.plist"])]
#[case::user_timer(Os::Linux, Scope::User, &["/home/dev/.config/systemd/user/zirbana.tend.43e915c1557a.service", "/home/dev/.config/systemd/user/zirbana.tend.43e915c1557a.timer"])]
fn tend_sits_in_its_supervisor_folder_named_for_its_engine_folder(#[case] os: Os, #[case] scope: Scope, #[case] want: &[&str]) -> Result<(), PlanError> {
    let paths = timer(os, Home::new(scope, home(os)))?.into_keys().collect::<Vec<_>>();
    assert_eq!(paths, want.iter().map(PathBuf::from).collect::<Vec<_>>(), "{os:?} under {scope:?} of {}", home(os).display());
    Ok(())
}

#[rstest]
fn home_of_no_utf_8_fails_naming_its_path(#[values(Os::Macos, Os::Linux)] os: Os) -> Result<(), Failure> {
    let unread = Path::new(OsStr::from_bytes(b"/home/\xFF"));
    let daemon = sole(&sync("")?, os)?;
    assert_matches!(files(os, &prefix()?, &daemon, unread), Err(PlanError::Path { path }) if path.starts_with(unread), "{os:?}: the daemon's files");
    assert_matches!(timer(os, Home::User(unread)), Err(PlanError::Path { path }) if path.starts_with(unread), "{os:?}: the timer's files");
    Ok(())
}
