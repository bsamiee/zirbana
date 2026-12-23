mod launchd;
mod machine;
mod recovery;
mod schedule;
mod ssh;
mod systemd;

use core::assert_matches;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana::app::process::{Probe, Ready, Restart, Start, Supervision};
use zirbana::daemon::{CommandLine, Daemon, Program, Scope, Supervisor};
use zirbana::errors::{By, Field, Refusal, Rule, Subject};
use zirbana::host::Os;
use zirbana::host::paths::EngineHome;
use zirbana::names::Name;
use zirbana::project::{Document, DocumentError};
use zirbana::quantities::Duration;
use zirbana::reference::Kind;
use zirbana_placement::resources::resolved;
use zirbana_service_manager::SupervisorError;
use zirbana_service_manager::housekeeping::timer;
use zirbana_service_manager::jobs::{Act, Activity, Change, File, JobKey, Observed, Plan, Shown, Status, files, plan, prefixed, resolve_programs};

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
    #[error("expected a systemd section header")]
    Unit,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn local(daemons: &str) -> Result<Document, DocumentError> { decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{daemons}]}}}}"#)) }

fn sync(fields: &str) -> Result<Document, DocumentError> { local(&format!(r#"{{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]{fields}}}"#)) }

fn daemons(document: &Document, os: Os) -> Result<Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>, Failure> { Ok(resolved(document, os).map_err(Failure::Resolved)?.daemons) }

fn sole(document: &Document, os: Os) -> Result<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, Failure> {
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

fn rendered(os: Os, daemon: &Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>) -> Result<BTreeMap<PathBuf, File>, Failure> { Ok(files(os, &prefix()?, daemon, home(os))?) }

fn bytes(files: &BTreeMap<PathBuf, File>) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, file)| (path.clone(), file.bytes.clone())).collect() }

fn held(paths: &[&str]) -> BTreeMap<PathBuf, Vec<u8>> { paths.iter().map(|path| (PathBuf::from(path), b"<held>".to_vec())).collect() }

fn shown(status: Status) -> Shown { Shown { status, ..Shown::default() } }

fn staged(os: Os, wanted: &[Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>], files: BTreeMap<PathBuf, Vec<u8>>, loaded: &[(&str, Scope, Status)]) -> Result<Plan, Failure> {
    let listed = loaded.iter().map(|&(name, scope, status)| (JobKey::new(name.to_owned(), scope), shown(status))).collect();
    plan(os, &prefix()?, home(os), wanted, &Observed { held: files, loaded: listed, ..Observed::default() }, &Subject::Local).map_err(Failure::Planned)
}

fn removal(name: &str, scope: Scope, paths: &[&str]) -> Change {
    Change { job: JobKey::new(name.to_owned(), scope), act: Act::Remove(paths.iter().map(PathBuf::from).collect()), upload: None, ready: None }
}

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
#[case::unit_not_found(Os::Linux, 4, "LoadState=not-found\n", Status::Unloaded)]
fn native_exit_evidence_distinguishes_a_running_exited_signalled_or_unloaded_job(#[case] os: Os, #[case] exit: u32, #[case] output: &str, #[case] want: Status) -> Result<(), SupervisorError> {
    let observed = match os {
        Os::Macos => zirbana_service_manager::launchd::decode_status(SYNC, exit, output),
        Os::Linux => zirbana_service_manager::systemd::decode_status(SYNC, exit, output),
    }?;
    assert_eq!(observed, shown(want), "{os:?} exited {exit} with {output:?}");
    Ok(())
}

#[rstest]
#[case::launchctl_exit_of_neither_list_nor_absence(Os::Macos, 5, "{\n\t\"PID\" = 42;\n};", Supervisor::Launchd)]
#[case::job_stopped_by_a_signal(Os::Macos, 0, "{\n\t\"LastExitStatus\" = 4991;\n};", Supervisor::Launchd)]
#[case::unit_trapped(Os::Linux, 0, "MainPID=0\nExecMainCode=4\nExecMainStatus=5\n", Supervisor::Systemd)]
#[case::unit_with_no_code(Os::Linux, 0, "MainPID=0\nExecMainStatus=0\n", Supervisor::Systemd)]
#[case::unreadable_reload_evidence(Os::Linux, 0, "MainPID=224\nExecMainCode=0\nExecMainStatus=0\nNeedDaemonReload=unknown\n", Supervisor::Systemd)]
fn unreadable_answer_fails_naming_its_supervisor_label_exit_and_output(#[case] os: Os, #[case] exit: u32, #[case] output: &str, #[case] by: Supervisor) {
    assert_matches!(
        match os { Os::Macos => zirbana_service_manager::launchd::decode_status(SYNC, exit, output), Os::Linux => zirbana_service_manager::systemd::decode_status(SYNC, exit, output) },
        Err(SupervisorError::Status { supervisor, label, exit: ended, output: printed }) if supervisor == by && label == SYNC && ended == exit && printed == output,
        "{by}, exit {exit}, output: {output}"
    );
}

#[test]
fn override_database_disables_only_the_exact_marked_label() {
    let printed = "\tdisabled services = {\n\t\t\"zirbana.tools.local.idler\" => disabled\n\t\t\"zirbana.tools.local.stray\" => enabled\n\t}\n";
    let labels = ["zirbana.tools.local.idler", "zirbana.tools.local.stray", "zirbana.tools.local.id", "zirbana.tools.local.idler.old"];
    assert_eq!(labels.map(|label| zirbana_service_manager::launchd::disabled(printed, label)), [true, false, false, false], "{printed}");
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
    assert_eq!(zirbana_service_manager::launchd::labels(&printed, &prefix()?), want, "the loaded services of the tools backend's local environment");
    Ok(())
}

// --- [PROGRAMS]

#[test]
fn scoped_lookup_changes_only_bare_programs_already_present_on_the_host() -> Result<(), Failure> {
    let document = local(
        r#"{"id":"daemon:system-job","command":["syncd","--watch"],"scope":"system"},
           {"id":"daemon:user-job","command":["syncd","600"]},
           {"id":"daemon:absolute","command":["/opt/sync/syncd","absolute"]},
           {"id":"daemon:uploaded","command":["syncd","uploaded"],"binary":{"file":"./bin/syncd"}}"#,
    )?;
    let programs = found(&[(Scope::User, "syncd", "/usr/bin/syncd"), (Scope::System, "syncd", "/usr/sbin/syncd")]);
    let written = resolve_programs(daemons(&document, Os::Linux)?, &programs, &Subject::Local).map_err(Failure::Resolved)?;
    let commands = written.iter().map(|located| (located.id.name().as_ref(), &located.command)).collect::<BTreeMap<_, _>>();
    let command = |program: &str, arg: &str| Ok::<_, Refusal>(CommandLine { program: program.parse::<Program>()?, arguments: vec![arg.to_owned()] });
    assert_eq!(
        commands,
        BTreeMap::from([
            ("system-job", &command("/usr/sbin/syncd", "--watch")?),
            ("user-job", &command("/usr/bin/syncd", "600")?),
            ("absolute", &command("/opt/sync/syncd", "absolute")?),
            ("uploaded", &command("syncd", "uploaded")?),
        ]),
        "{programs:?}"
    );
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
#[case::failed_enabled_unit_with_current_files(
    Os::Linux, "", true, None, Some(Shown { status: Status::Exited { code: 1 }, activity: Some(Activity::Failed), enabled: Some(true), ..Shown::default() }), Act::Load
)]
#[case::finished_unit_with_explicitly_disabled_restarts(
    Os::Linux, r#", "keep":{"restart":"never"}"#, true, None,
    Some(Shown { status: Status::Exited { code: 0 }, activity: Some(Activity::Inactive), enabled: Some(true), ..Shown::default() }), |_| Act::Unchanged
)]
#[case::running_but_disabled_automatic_unit(
    Os::Linux, "", true, None, Some(Shown { status: RUNNING, activity: Some(Activity::Active), enabled: Some(false), ..Shown::default() }), Act::Load
)]
#[case::running_manual_unit_with_a_stale_enablement_link(
    Os::Linux, MANUAL, true, None, Some(Shown { status: RUNNING, activity: Some(Activity::Active), enabled: Some(true), ..Shown::default() }), Act::Write
)]
#[case::running_manual_unit_with_a_stale_enablement_link_and_environment_drift(
    Os::Linux, MANUAL, true, Some("/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env"),
    Some(Shown { status: RUNNING, activity: Some(Activity::Active), enabled: Some(true), ..Shown::default() }), Act::Reload
)]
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
    let mut on_disk = if installed { bytes(&wanted) } else { BTreeMap::new() };
    on_disk.extend(held(edited.as_slice()));
    let job = JobKey::new(SYNC.to_owned(), Scope::User);
    let observed = Observed { held: on_disk, loaded: running.map(|state| (job.clone(), state)).into_iter().collect(), ..Observed::default() };
    let planned = plan(os, &prefix()?, home(os), &[daemon], &observed, &Subject::Local).map_err(Failure::Planned)?;
    let want = Change { job, act: want(wanted), upload: None, ready: None };
    assert_eq!(planned.stages().map(Iterator::collect::<Vec<_>>).collect::<Vec<_>>(), [vec![&want]], "{os:?}, daemon fields {fields:?}, edited path {edited:?}, running {:?}", observed.loaded);
    Ok(())
}

#[rstest]
#[case::launchd_whose_engine_waits_on_the_probe(Os::Macos, "/Users/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd", true)]
#[case::systemd_whose_unit_waits_on_the_probe(Os::Linux, "/home/dev/.zirbana/daemons/zirbana.tools.local.sync/syncd", false)]
fn upload_and_probe_follow_first_load_and_binary_drift_but_never_an_unchanged_job(#[case] os: Os, #[case] copy: &str, #[case] gated: bool) -> Result<(), Box<dyn core::error::Error>> {
    let document = local(r#"{"id":"daemon:sync","command":["syncd","--watch"],"binary":{"file":"./bin/syncd"},"keep":{"ready":{"tcp":9100,"within":"30s"}}}"#)?;
    let daemon = sole(&document, os)?;
    let files = rendered(os, &daemon)?;
    match os {
        Os::Macos => {
            let list = launchd::property_list(&files)?;
            assert_eq!(list.get("ProgramArguments"), Some(&serde_json::json!([copy, "--watch"])), "launchd runs the installed copy");
        }
        Os::Linux => {
            let unit = files.values().find(|file| file.kind == zirbana_service_manager::jobs::Kind::Service).ok_or("service for the uploaded binary")?;
            let directives = systemd::sections(str::from_utf8(&unit.bytes)?)?;
            let service = directives.get("Service").ok_or("service directives for the uploaded binary")?;
            let entry = format!("ExecStart=:{copy} --watch");
            assert_eq!(service.iter().copied().find(|line| line.starts_with("ExecStart=")), Some(entry.as_str()), "systemd runs the installed copy");
        }
    }
    let wanted = [daemon];
    let probe = Ready::Probe { probe: Probe::Tcp(const { NonZero::new(9100).unwrap() }), within: "30s".parse::<Duration>()? };
    let upload = (PathBuf::from(copy), PathBuf::from("./bin/syncd"));
    let copied = BTreeMap::from([(upload.0.clone(), [0x5A; 32]), (upload.1.clone(), [0x5A; 32])]);
    let ready = gated.then_some(Box::new(probe));
    let job = JobKey::new(SYNC.to_owned(), Scope::User);
    let change = |act| Change { job: job.clone(), act, upload: Some(upload.clone()), ready: ready.clone() };
    let unchanged = Change { job: job.clone(), act: Act::Unchanged, upload: None, ready: None };
    let prefix = prefix()?;
    let reconcile = |observed: &Observed| plan(os, &prefix, home(os), &wanted, observed, &Subject::Local).map_err(Failure::Planned);
    let first = reconcile(&Observed::default())?;
    assert_eq!(first.stages().flatten().collect::<Vec<_>>(), [&change(Act::Load(files.clone()))], "{os:?} first load");
    let mut current = Observed { held: bytes(&files), loaded: BTreeMap::from([(job.clone(), shown(RUNNING))]), digests: copied, ..Observed::default() };
    assert_eq!(reconcile(&current)?.stages().flatten().collect::<Vec<_>>(), [&unchanged], "{os:?} matching files and executable");
    current.digests.insert(upload.1.clone(), [0xB7; 32]);
    assert_eq!(reconcile(&current)?.stages().flatten().collect::<Vec<_>>(), [&change(Act::Reload(files.clone()))], "{os:?} changed source executable with identical job files");
    current.digests.remove(&upload.0);
    assert_eq!(reconcile(&current)?.stages().flatten().collect::<Vec<_>>(), [&change(Act::Reload(files))], "{os:?} missing installed executable");
    Ok(())
}

#[rstest]
#[case::unit_and_environment_file_with_its_link(
    Os::Linux,
    &[
        "/home/dev/.config/systemd/user/zirbana.tools.local.old.service",
        "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env",
        "/home/dev/.config/systemd/user/zirbana.tools.local.export.service",
        "/home/dev/.config/systemd/user/zirbana.tools.local.export.timer",
        "/home/dev/.config/systemd/user/zirbana.tools.local.notes.txt",
    ],
    &[
        ("zirbana.tools.local.old", Scope::User, RUNNING),
        ("zirbana.tools.local.export", Scope::User, Status::Exited { code: 0 }),
    ],
    None,
    vec![removal("zirbana.tools.local.old", Scope::User, &[
        "/home/dev/.config/systemd/user/zirbana.tools.local.old.service",
        "/home/dev/.zirbana/daemons/zirbana.tools.local.old.env",
        "/home/dev/.config/systemd/user/default.target.wants/zirbana.tools.local.old.service",
    ])]
)]
#[case::system_property_list(
    Os::Macos,
    &[
        "/Library/LaunchDaemons/zirbana.tools.local.old.plist",
        "/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist",
        "/Users/dev/.zirbana/daemons/zirbana.tools.local.old.plist",
        "/Users/dev/Library/LaunchAgents/zirbana.tools.local-two.old.plist",
        "/Users/dev/Library/LaunchAgents/zirbana.tools.local.Old.plist",
        "/Users/dev/Downloads/zirbana.tools.local.old.plist",
    ],
    &[
        ("zirbana.tools.local.lost", Scope::System, Status::Exited { code: 0 }),
        ("zirbana.tools.local.export", Scope::User, Status::Exited { code: 0 }),
    ],
    Some("/Users/dev/Library/LaunchAgents/zirbana.tools.local.export.plist"),
    vec![
        removal("zirbana.tools.local.lost", Scope::System, &[]),
        removal("zirbana.tools.local.old", Scope::User, &[
            "/Users/dev/.zirbana/daemons/zirbana.tools.local.old.plist",
            "/Users/dev/Library/LaunchAgents/zirbana.tools.local.old.plist",
        ]),
        removal("zirbana.tools.local.old", Scope::System, &["/Library/LaunchDaemons/zirbana.tools.local.old.plist"]),
    ]
)]
fn retirement_groups_owned_native_files_and_preserves_scheduled_jobs(
    #[case] os: Os,
    #[case] paths: &[&str],
    #[case] loaded: &[(&str, Scope, Status)],
    #[case] interval_plist: Option<&str>,
    #[case] want: Vec<Change>,
) -> Result<(), Failure> {
    let mut installed = held(paths);
    installed.extend(interval_plist.map(|path| {
        (
            PathBuf::from(path),
            br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>Label</key><string>zirbana.tools.local.export</string><key>StartInterval</key><integer>91</integer></dict></plist>"#
                .to_vec(),
        )
    }));
    let planned = staged(os, &[], installed, loaded)?;
    let mut changes = planned.stages().flatten().collect::<Vec<_>>();
    let mut expected = want.iter().collect::<Vec<_>>();
    changes.sort_unstable_by(|left, right| left.job.cmp(&right.job));
    expected.sort_unstable_by(|left, right| left.job.cmp(&right.job));
    assert_eq!(changes, expected, "{os:?}, held {paths:?}, loaded {loaded:?}");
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
#[case::moved_to_user_scope(
    Os::Linux,
    "",
    &["/etc/systemd/system/zirbana.tools.local.sync.service", "/var/lib/zirbana/daemons/zirbana.tools.local.sync.env"],
    removal(SYNC, Scope::System, &[
        "/etc/systemd/system/zirbana.tools.local.sync.service",
        "/var/lib/zirbana/daemons/zirbana.tools.local.sync.env",
        "/etc/systemd/system/multi-user.target.wants/zirbana.tools.local.sync.service",
    ]),
    Act::Load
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
    let old_scope = removed.job.scope;
    let want = [removed, Change { job: JobKey::new(SYNC.to_owned(), scope), act: act(wanted), upload: None, ready: None }];
    let planned = staged(os, &[daemon], held(paths), &[(SYNC, old_scope, RUNNING)])?;
    assert_eq!(planned.stages().map(Iterator::collect::<Vec<_>>).collect::<Vec<_>>(), [want.iter().collect::<Vec<_>>()], "{os:?}, fields `{fields}`, held {paths:?}, running under {old_scope:?}");
    Ok(())
}

#[test]
fn an_override_only_blocks_the_affected_unit_while_other_scopes_converge() -> Result<(), Failure> {
    let document = local(
        r#"{"id":"daemon:sync","command":["/opt/sync/sync"],"scope":"system"},
           {"id":"daemon:scan","command":["/opt/scan/scan"],"scope":"system"},
           {"id":"daemon:report","command":["/opt/report/report"]},
           {"id":"daemon:mask","command":["/opt/mask/mask"],"scope":"system"},
           {"id":"daemon:packaged","command":["/opt/packaged/run"],"scope":"system"}"#,
    )?;
    let overrides = ["/etc/systemd/system/zirbana.tools.local.sync.service.d/20-operator.conf", "/run/systemd/system/zirbana.tools.local.sync.service.d/30-incident.conf"];
    let native = format!(
        concat!(
            "MainPID=4242\nExecMainCode=1\nExecMainStatus=17\nNeedDaemonReload=yes\nActiveState=active\nUnitFileState=enabled\nNRestarts=3\n",
            "FragmentPath=/etc/systemd/system/zirbana.tools.local.sync.service\nDropInPaths=/usr/lib/systemd/system/service.d/10-all.conf {}\n",
        ),
        overrides.join(" ")
    );
    let observed = zirbana_service_manager::systemd::decode_status(SYNC, 0, &native)?;
    assert_eq!(
        observed,
        Shown {
            status: RUNNING,
            reload: true,
            drop_ins: ["/usr/lib/systemd/system/service.d/10-all.conf", overrides[0], overrides[1]].map(PathBuf::from).to_vec(),
            activity: Some(Activity::Active),
            enabled: Some(true),
            fragment: Some(PathBuf::from("/etc/systemd/system/zirbana.tools.local.sync.service")),
            masked: false,
            restarts: Some(3),
        }
    );
    let sync = JobKey::new(SYNC.to_owned(), Scope::System);
    let masked = JobKey::new("zirbana.tools.local.mask".to_owned(), Scope::System);
    let packaged = JobKey::new("zirbana.tools.local.packaged".to_owned(), Scope::System);
    let packaged_fragment = PathBuf::from("/usr/lib/systemd/system/zirbana.tools.local.packaged.service");
    let user_unit = "/home/dev/.config/systemd/user/zirbana.tools.local.sync.service";
    let daemons = daemons(&document, Os::Linux)?;
    let scan_name = "zirbana.tools.local.scan";
    let scan_daemon = Name::try_new("scan")?;
    let declared_scan = daemons.iter().find(|daemon| daemon.id.name() == &scan_daemon).ok_or(Failure::Daemons(daemons.len()))?;
    let mut installed = bytes(&rendered(Os::Linux, declared_scan)?);
    installed.extend(held(&[user_unit]));
    let observed = Observed {
        loaded: BTreeMap::from([
            (sync.clone(), observed),
            (masked.clone(), zirbana_service_manager::systemd::decode_status(&masked.name, 4, "LoadState=masked\nUnitFileState=masked\n")?),
            (packaged.clone(), Shown { fragment: Some(packaged_fragment.clone()), ..shown(RUNNING) }),
            (JobKey::new(SYNC.to_owned(), Scope::User), shown(RUNNING)),
            (JobKey::new(scan_name.to_owned(), Scope::System), Shown { reload: true, ..shown(RUNNING) }),
        ]),
        held: installed,
        offline: BTreeSet::from([Scope::User]),
        ..Observed::default()
    };
    let planned = plan(Os::Linux, &prefix()?, home(Os::Linux), &daemons, &observed, &Subject::Local).map_err(Failure::Planned)?;
    let stages = planned.stages().map(Iterator::collect::<Vec<_>>).collect::<Vec<_>>();
    assert_eq!(stages.len(), 1, "expected a single stage with no retirements, got {planned:?}");
    let stage = stages.first().ok_or(Failure::Daemons(0))?;
    let changes = stage.iter().map(|change| (&change.job, *change)).collect::<BTreeMap<_, _>>();
    assert_eq!(stage.len(), 5, "{stage:?}");
    let blocked = |job, paths| Change { job, act: Act::Blocked(paths), upload: None, ready: None };
    assert_eq!(changes.get(&sync).copied(), Some(&blocked(sync.clone(), NEVec::from((PathBuf::from(overrides[0]), vec![PathBuf::from(overrides[1])])))));
    assert_eq!(changes.get(&masked).copied(), Some(&blocked(masked.clone(), NEVec::new(PathBuf::from("/etc/systemd/system/zirbana.tools.local.mask.service")))));
    assert_eq!(changes.get(&packaged).copied(), Some(&blocked(packaged.clone(), NEVec::new(packaged_fragment))));
    let report = changes.get(&JobKey::new("zirbana.tools.local.report".to_owned(), Scope::User)).ok_or(Failure::Daemons(changes.len()))?;
    let scan = changes.get(&JobKey::new(scan_name.to_owned(), Scope::System)).ok_or(Failure::Daemons(changes.len()))?;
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
    let planned = staged(Os::Linux, &daemons(&document, Os::Linux)?, stray, &[])?;
    let order = planned.stages().map(|stage| stage.map(|change| change.job.name.as_str()).collect::<BTreeSet<_>>()).collect::<Vec<_>>();
    assert_eq!(
        order,
        [
            BTreeSet::from(["zirbana.tools.local.old"]),
            BTreeSet::from(["zirbana.tools.local.db", "zirbana.tools.local.web"]),
            BTreeSet::from(["zirbana.tools.local.api"]),
            BTreeSet::from(["zirbana.tools.local.cache"]),
        ],
        "the stray `old`, then db and web, api after db, cache after api"
    );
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
    let got = plan(Os::Linux, &prefix()?, home(Os::Linux), &daemons(&document, Os::Linux)?, &observed, &Subject::Local);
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
    let got = plan(Os::Macos, &prefix()?, home(Os::Macos), &[daemon], &Observed::default(), &Subject::Local);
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
    let want = Change { job: JobKey::new(SYNC.to_owned(), Scope::User), act: Act::Load(rendered(os, &daemon)?), upload: None, ready: None };
    let planned = plan(os, &prefix()?, home(os), &[daemon], &Observed::default(), &Subject::Local).map_err(Failure::Planned)?;
    assert_eq!(planned.stages().flatten().collect::<Vec<_>>(), [&want], "{os:?}, `cwd: '{cwd}'` under home {}", home(os).display());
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
