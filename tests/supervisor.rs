mod launchd;
mod machine;
mod schedule;
mod systemd;

use core::num::NonZero;
use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::definition::Document;
use zirbana_document::error::{By, DocumentError, Field, Refusal, Rule, Subject};
use zirbana_document::host::{Os, Scope, Supervisor};
use zirbana_document::identity::Kind;
use zirbana_document::local::{CommandLine, Daemon, Program};
use zirbana_document::measure::Duration;
use zirbana_document::names::Name;
use zirbana_document::process::{Keep, Probe, Ready, Restart, Start};
use zirbana_plan::folder::EngineHome;
use zirbana_plan::resources::{Resources, resolved};
use zirbana_supervisor::error::SupervisorError;
use zirbana_supervisor::housekeeping::timer;
use zirbana_supervisor::jobs::{Act, Change, File, JobKey, Observed, Shown, State, Status, files, prefixed, resolve_programs};

use crate::document::decode;

// --- [CONSTANTS] -----------------------------------------------------------------------

const SYNC: &str = "zirbana.tools.local.sync";

const MANUAL: &str = r#","keep":{"start":"manual"}"#;

const RUNNING: Status = Status::Running { pid: NonZero::new(4_242).unwrap() };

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
    Plan(#[from] SupervisorError),
    #[error("a case meant to plan fails, first {}", .0.first())]
    Planned(NEVec<SupervisorError>),
    #[error("a case resolves {0} daemons, where it states another count")]
    Daemons(usize),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn local(daemons: &str) -> Result<Document, DocumentError> { decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{daemons}]}}}}"#)) }

fn sync(fields: &str) -> Result<Document, DocumentError> { local(&format!(r#"{{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]{fields}}}"#)) }

fn daemons(document: &Document, os: Os) -> Result<Vec<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>>, Failure> {
    let Resources { containers: _, daemons, instances: _ } = resolved(document, os).map_err(Failure::Resolved)?;
    Ok(daemons)
}

fn sole(document: &Document, os: Os) -> Result<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>, Failure> {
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

fn rendered(os: Os, daemon: &Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>) -> Result<BTreeMap<PathBuf, File>, Failure> { Ok(files(os, &prefix()?, daemon, home(os))?) }

fn bytes(files: &BTreeMap<PathBuf, File>) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, file)| (path.clone(), file.bytes.clone())).collect() }

fn held(paths: &[&str]) -> BTreeMap<PathBuf, Vec<u8>> { paths.iter().map(|path| (PathBuf::from(path), b"<held>".to_vec())).collect() }

const fn shown(status: Status) -> Shown { Shown { status, reload: false, drop_ins: Vec::new() } }

fn staged(os: Os, wanted: &[Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>], files: &BTreeMap<PathBuf, Vec<u8>>, loaded: &[(&str, Scope, Status)]) -> Result<Vec<Vec<Change>>, Failure> {
    let listed = loaded.iter().map(|&(name, scope, status)| (JobKey::new(name.to_owned(), scope), shown(status))).collect();
    let observed = Observed { held: files.clone(), loaded: listed, ..Observed::default() };
    zirbana_supervisor::jobs::plan(os, &prefix()?, home(os), wanted, &observed, &Subject::Local).map_err(Failure::Planned)
}

fn plan(os: Os, wanted: &[Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>], files: &BTreeMap<PathBuf, Vec<u8>>, loaded: &[(&str, Scope, Status)]) -> Result<Vec<Change>, Failure> {
    Ok(staged(os, wanted, files, loaded)?.into_iter().flatten().collect())
}

fn removal(name: &str, scope: Scope, paths: &[&str]) -> Change { Change { job: JobKey::new(name.to_owned(), scope), act: Act::Remove(paths.iter().map(PathBuf::from).collect()), upload: None, ready: None } }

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
fn native_exit_evidence_distinguishes_a_running_exited_signalled_or_unloaded_job(#[case] os: Os, #[case] exit: u32, #[case] output: &str, #[case] want: Status) -> Result<(), SupervisorError> {
    let observed = match os {
        Os::Macos => zirbana_supervisor::launchd::decode_status(SYNC, exit, output),
        Os::Linux => zirbana_supervisor::systemd::decode_status(SYNC, exit, output),
    }?;
    assert_eq!(observed, shown(want), "{os:?} exited {exit} with {output:?}");
    assert_eq!(State::from(observed.status), match want { Status::Unloaded => State::Unloaded, _ => State::Loaded });
    Ok(())
}

#[rstest]
#[case::launchctl_exit_of_neither_list_nor_absence(Os::Macos, 5, "{\n\t\"PID\" = 42;\n};\n", Supervisor::Launchd)]
#[case::job_stopped_by_a_signal(Os::Macos, 0, "{\n\t\"LastExitStatus\" = 4991;\n};\n", Supervisor::Launchd)]
#[case::unit_trapped(Os::Linux, 0, "MainPID=0\nExecMainCode=4\nExecMainStatus=5\n", Supervisor::Systemd)]
#[case::unit_with_no_code(Os::Linux, 0, "MainPID=0\nExecMainStatus=0\n", Supervisor::Systemd)]
#[case::unreadable_reload_evidence(Os::Linux, 0, "MainPID=224\nExecMainCode=0\nExecMainStatus=0\nNeedDaemonReload=unknown\n", Supervisor::Systemd)]
fn unreadable_answer_fails_naming_its_supervisor_label_exit_and_output(#[case] os: Os, #[case] exit: u32, #[case] output: &str, #[case] by: Supervisor) {
    assert_matches!(
        match os { Os::Macos => zirbana_supervisor::launchd::decode_status(SYNC, exit, output), Os::Linux => zirbana_supervisor::systemd::decode_status(SYNC, exit, output) },
        Err(SupervisorError::Status { supervisor, label, exit: ended, output: printed }) if supervisor == by && label == SYNC && ended == exit && printed == output,
        "{by}, exit {exit}, output: {output}"
    );
}

#[rstest]
#[case::disabled("zirbana.tools.local.idler", true)]
#[case::start_of_a_disabled_label("zirbana.tools.local", false)]
fn override_database_holds_a_label_disabled_alone(#[case] label: &str, #[case] want: bool) {
    let printed = "\tdisabled services = {\n\t\t\"zirbana.tools.local.idler\" => disabled\n\t\t\"zirbana.tools.local.stray\" => enabled\n\t}\n";
    assert_eq!(zirbana_supervisor::launchd::disabled(printed, label), want, "`launchctl print-disabled` holding {label}");
}

#[test]
fn domain_answer_lists_the_loaded_labels_of_its_services_under_the_prefix_alone() -> Result<(), Refusal> {
    let printed = [
        "gui/501 = {",
        "\ttype = login",
        "\tendpoint destination = com.apple.xpc.launchd.domain.user.501",
        "\tservices = {",
        "\t\t   17473      1 \tcom.apple.Finder",
        "\t\t       0      - \tzirbana.tools.local.sync",
        "\t\t   20474     -1 \tzirbana.tools.local.idler",
        "\t\t       0      0 \tzirbana.tools.production.sync",
        "\t\t       0      0 \tzirbana.tools.local-two.sync",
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
    assert_eq!(zirbana_supervisor::launchd::labels(&printed, &prefix()?), want, "the loaded services of the tools backend's local environment");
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
    let written = resolve_programs(daemons(&local(daemon)?, Os::Linux)?, &found(programs), &Subject::Local).map_err(Failure::Resolved)?;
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
    let mut got = match resolve_programs(daemons(&document, Os::Linux)?, &answers, &searched) {
        Err(refused) => Ok(Vec::from(refused)),
        Ok(written) => Err(Failure::Daemons(written.len())),
    }?;
    got.sort_by_key(ToString::to_string);
    assert_eq!(got, want, "`syncd` found nowhere on machine `box`, `netd` answered with a glob, `watchd` answered from no root");
    Ok(())
}

// --- [CHANGES]

#[rstest]
#[case::no_job_or_file(Os::Macos, "", false, None, None, Act::Load)]
#[case::unloaded_job_with_a_matching_file(Os::Macos, "", true, None, Some(shown(Status::Unloaded)), Act::Load)]
#[case::signalled_job_beside_an_edited_file(
    Os::Macos,
    "",
    false,
    Some("/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist"),
    Some(shown(Status::Signalled { signal: const { NonZero::new(9).unwrap() } })),
    Act::Reload
)]
#[case::exited_job_with_no_file(Os::Macos, "", false, None, Some(shown(Status::Exited { code: 1 })), Act::Reload)]
#[case::running_job_beside_its_file(Os::Macos, "", true, None, Some(shown(RUNNING)), |_| Act::Unchanged)]
#[case::manual_unloaded_beside_an_edited_file(Os::Macos, MANUAL, false, Some("/Users/dev/.zirbana/daemons/zirbana.tools.local.sync.plist"), None, Act::Write)]
#[case::manual_unloaded_beside_its_file(Os::Macos, MANUAL, true, None, None, |_| Act::Unchanged)]
#[case::manual_started_by_hand_beside_an_edited_file(Os::Macos, MANUAL, false, Some("/Users/dev/.zirbana/daemons/zirbana.tools.local.sync.plist"), Some(shown(RUNNING)), Act::Reload)]
#[case::running_unit_with_only_environment_drift(Os::Linux, "", true, Some("/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env"), Some(shown(RUNNING)), Act::Reload)]
fn a_job_reconciles_file_drift_and_manager_state_independently(
    #[case] os: Os,
    #[case] fields: &str,
    #[case] installed: bool,
    #[case] edited: Option<&str>,
    #[case] running: Option<Shown>,
    #[case] want: fn(BTreeMap<PathBuf, File>) -> Act,
) -> Result<(), Failure> {
    let daemon = sole(&sync(fields)?, os)?;
    let wanted = rendered(os, &daemon)?;
    let mut on_disk = installed.then(|| bytes(&wanted)).unwrap_or_default();
    on_disk.extend(held(edited.as_slice()));
    let job = JobKey::new(SYNC.to_owned(), Scope::User);
    let observed = Observed { held: on_disk, loaded: running.map(|state| (job.clone(), state)).into_iter().collect(), ..Observed::default() };
    let changes = zirbana_supervisor::jobs::plan(os, &prefix()?, home(os), &[daemon], &observed, &Subject::Local).map_err(Failure::Planned)?;
    assert_eq!(changes, [vec![Change { job, act: want(wanted), upload: None, ready: None }]], "{os:?}, daemon fields {fields:?}, edited path {edited:?}, running {:?}", observed.loaded);
    Ok(())
}

#[rstest]
#[case::launchd_whose_engine_waits_on_the_probe(Os::Macos, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd", true)]
#[case::systemd_whose_unit_waits_on_the_probe(Os::Linux, "/home/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd", false)]
fn upload_and_probe_follow_first_load_and_binary_drift_but_never_an_unchanged_job(#[case] os: Os, #[case] copy: &str, #[case] gated: bool) -> Result<(), Failure> {
    let document = local(r#"{"id":"daemon:sync","command":["syncd","--watch"],"binary":{"file":"./bin/syncd"},"keep":{"ready":{"tcp":9100,"within":"30s"}}}"#)?;
    let daemon = sole(&document, os)?;
    let files = rendered(os, &daemon)?;
    let wanted = [daemon];
    let probe = Ready::Probe { probe: Probe::Tcp(const { NonZero::new(9100).unwrap() }), within: "30s".parse::<Duration>()? };
    let upload = (PathBuf::from(copy), PathBuf::from("./bin/syncd"));
    let copied = BTreeMap::from([(upload.0.clone(), [0x5A; 32]), (upload.1.clone(), [0x5A; 32])]);
    let ready = gated.then_some(Box::new(probe));
    let job = JobKey::new(SYNC.to_owned(), Scope::User);
    let change = |act| Change { job: job.clone(), act, upload: Some(upload.clone()), ready: ready.clone() };
    let unchanged = Change { job: job.clone(), act: Act::Unchanged, upload: None, ready: None };
    let prefix = prefix()?;
    let reconcile = |observed: &Observed| zirbana_supervisor::jobs::plan(os, &prefix, home(os), &wanted, observed, &Subject::Local).map_err(Failure::Planned);
    assert_eq!(reconcile(&Observed::default())?, [vec![change(Act::Load(files.clone()))]], "{os:?} first load");
    let mut current = Observed { held: bytes(&files), loaded: BTreeMap::from([(job.clone(), shown(RUNNING))]), digests: copied, ..Observed::default() };
    assert_eq!(reconcile(&current)?, [vec![unchanged]], "{os:?} matching files and executable");
    current.digests.insert(upload.1.clone(), [0xB7; 32]);
    assert_eq!(reconcile(&current)?, [vec![change(Act::Reload(files.clone()))]], "{os:?} changed source executable with identical job files");
    current.digests.remove(&upload.0);
    assert_eq!(reconcile(&current)?, [vec![change(Act::Reload(files))]], "{os:?} missing installed executable");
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
    let want = vec![removed, Change { job: JobKey::new(SYNC.to_owned(), scope), act: act(wanted), upload: None, ready: None }];
    let stages = staged(os, &[daemon], &held(paths), &[(SYNC, Scope::User, RUNNING)])?;
    assert_eq!(stages, want.into_iter().map(|change| vec![change]).collect::<Vec<_>>(), "{os:?}, fields `{fields}`, held {paths:?}, running under user scope");
    Ok(())
}

#[test]
fn an_override_blocks_its_unit_while_an_offline_manager_allows_only_file_writes() -> Result<(), Failure> {
    let document = local(
        r#"{"id":"daemon:sync","command":["/opt/sync/sync"],"scope":"system"},
           {"id":"daemon:scan","command":["/opt/scan/scan"],"scope":"system"},
           {"id":"daemon:report","command":["/opt/report/report"]}"#,
    )?;
    let overrides = ["/etc/systemd/system/zirbana.tools.local.sync.service.d/20-operator.conf", "/run/systemd/system/zirbana.tools.local.sync.service.d/30-incident.conf"];
    let native = format!("MainPID=4242\nExecMainCode=0\nExecMainStatus=0\nNeedDaemonReload=yes\nDropInPaths=/usr/lib/systemd/system/service.d/10-all.conf {}\n", overrides.join(" "));
    let observed = zirbana_supervisor::systemd::decode_status(SYNC, 0, &native)?;
    assert_eq!(observed, Shown {
        status: RUNNING,
        reload: true,
        drop_ins: ["/usr/lib/systemd/system/service.d/10-all.conf", overrides[0], overrides[1]].map(PathBuf::from).to_vec(),
    });
    let sync = JobKey::new(SYNC.to_owned(), Scope::System);
    let user_unit = "/home/dev/.config/systemd/user/zirbana.tools.local.sync.service";
    let daemons = daemons(&document, Os::Linux)?;
    let scan_name = "zirbana.tools.local.scan";
    let scan_daemon = Name::try_new("scan")?;
    let scan = daemons.iter().find(|daemon| daemon.id.name() == &scan_daemon).ok_or(Failure::Daemons(daemons.len()))?;
    let mut installed = bytes(&rendered(Os::Linux, scan)?);
    installed.extend(held(&[user_unit]));
    let observed = Observed {
        loaded: BTreeMap::from([
            (sync.clone(), observed),
            (JobKey::new(SYNC.to_owned(), Scope::User), shown(RUNNING)),
            (JobKey::new(scan_name.to_owned(), Scope::System), Shown { reload: true, ..shown(RUNNING) }),
        ]),
        held: installed,
        offline: BTreeSet::from([Scope::User]),
        ..Observed::default()
    };
    let planned = zirbana_supervisor::jobs::plan(Os::Linux, &prefix()?, home(Os::Linux), &daemons, &observed, &Subject::Local)
        .map_err(Failure::Planned)?;
    let [stage] = planned.as_slice() else { panic!("expected a single stage with no retirements, got {planned:?}") };
    let [report, scan, blocked] = stage.as_slice() else { panic!("expected report, scan and sync, got {stage:?}") };
    assert_eq!(blocked, &Change {
        job: sync,
        act: Act::Blocked(NEVec::from((PathBuf::from(overrides[0]), vec![PathBuf::from(overrides[1])]))),
        upload: None,
        ready: None,
    });
    assert_matches!(&report.act, Act::Write(files) if report.job == JobKey::new("zirbana.tools.local.report".to_owned(), Scope::User)
        && files.keys().map(PathBuf::as_path).eq([
            Path::new("/home/dev/.config/systemd/user/zirbana.tools.local.report.service"),
            Path::new("/home/dev/.zirbana/daemons/zirbana.tools.local.report.env"),
        ]), "{report:?}");
    assert_matches!(&scan.act, Act::Reload(files) if scan.job == JobKey::new(scan_name.to_owned(), Scope::System)
        && files.keys().map(PathBuf::as_path).eq([
            Path::new("/etc/systemd/system/zirbana.tools.local.scan.service"),
            Path::new("/var/lib/zirbana/daemons/zirbana.tools.local.scan.env"),
        ]), "{scan:?}");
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
    let order = stages.into_iter().map(|stage| stage.into_iter().map(|change| change.job.name).collect::<Vec<_>>()).collect::<Vec<_>>();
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
    let got = zirbana_supervisor::jobs::plan(Os::Linux, &prefix()?, home(Os::Linux), &daemons(&document, Os::Linux)?, &observed, &Subject::Local);
    assert_matches!(
        &got, Err(failures) if matches!(failures.split_first(), (SupervisorError::Refused(refusals), []) if refusals.iter().eq(&want)),
        "a user manager whose hard limit is 524288 open files"
    );
    Ok(())
}

#[rstest]
#[case::documents("/Users/dev/Documents/sync")]
#[case::below_the_desktop("/Users/dev/Desktop/tools/sync")]
#[case::downloads_itself("/Users/dev/Downloads")]
fn cwd_under_a_folder_tcc_guards_is_refused_on_a_mac(#[case] cwd: &str) -> Result<(), Failure> {
    let daemon = sole(&sync(&format!(r#","cwd":"{cwd}""#))?, Os::Macos)?;
    let got = zirbana_supervisor::jobs::plan(Os::Macos, &prefix()?, home(Os::Macos), &[daemon], &Observed::default(), &Subject::Local);
    let want = Refusal::Value { rule: Rule::WorkingDirectory, found: cwd.to_owned() };
    assert_matches!(&got, Err(failures) if matches!(failures.split_first(), (SupervisorError::Refused(refusals), []) if refusals.iter().eq([&want])), "`cwd: '{cwd}'` under home `/Users/dev`");
    Ok(())
}

#[rstest]
#[case::mac_name_extending_a_guarded_one(Os::Macos, "/Users/dev/Documentsync")]
#[case::mac_library(Os::Macos, "/Users/dev/Library/sync")]
#[case::mac_another_users_documents(Os::Macos, "/Users/ops/Documents/sync")]
#[case::linux_documents(Os::Linux, "/home/dev/Documents/sync")]
fn cwd_outside_the_folders_tcc_guards_on_a_mac_is_planned(#[case] os: Os, #[case] cwd: &str) -> Result<(), Failure> {
    let daemon = sole(&sync(&format!(r#","cwd":"{cwd}""#))?, os)?;
    let got = zirbana_supervisor::jobs::plan(os, &prefix()?, home(os), &[daemon], &Observed::default(), &Subject::Local);
    assert_matches!(got, Ok(_), "{os:?}, `cwd: '{cwd}'` under home {}", home(os).display());
    Ok(())
}

// --- [TIMER]

#[rstest]
fn home_of_no_utf_8_fails_naming_its_path(#[values(Os::Macos, Os::Linux)] os: Os) -> Result<(), Failure> {
    let unread = Path::new(OsStr::from_bytes(b"/home/\xFF"));
    let daemon = sole(&sync("")?, os)?;
    assert_matches!(files(os, &prefix()?, &daemon, unread), Err(SupervisorError::NonUtf8Path { path }) if path.starts_with(unread), "{os:?}: the daemon's files");
    assert_matches!(timer(os, EngineHome::User(unread)), Err(SupervisorError::NonUtf8Path { path }) if path.starts_with(unread), "{os:?}: the timer's files");
    Ok(())
}
