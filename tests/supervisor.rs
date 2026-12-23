mod launchd;
mod machine;
mod schedule;
pub(crate) mod ssh;
mod systemd;

use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::daemon::{CommandLine, Daemon, Program};
use zirbana::errors::{Refusal, Subject};
use zirbana::host::Os;
use zirbana::names::Name;
use zirbana::project::{Document, DocumentError};
use zirbana_deployment::machines::daemons::{manager, resolve_programs, service, service_prefix};
use zirbana_machine::Machine;
use zirbana_placement::resources::resolved;
use zirbana_service_manager::plan::{Action, Change, Plan};
use zirbana_service_manager::readiness::{Check, Readiness};
use zirbana_service_manager::{ActiveState, Field, File, FileKind, Manager, Observation, ProcessState, Scope, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus};

use crate::document::decode;

// --- [CONSTANTS] -----------------------------------------------------------------------

const SYNC: &str = "zirbana.tools.local.sync";

const MANUAL: &str = r#","keep":{"start":"manual"}"#;

const RUNNING: ProcessState = ProcessState::Running { pid: NonZero::new(4_242).unwrap() };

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
    Plan(#[from] ServiceError),
    #[error("a case meant to plan fails, first {}", .0.first())]
    Planned(NEVec<ServiceError>),
    #[error("a case resolves {0} daemons, where it states another count")]
    Daemons(usize),
    #[error("expected a systemd section header")]
    Unit,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn local(daemons: &str) -> Result<Document, DocumentError> { decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{daemons}]}}}}"#)) }

fn sync(fields: &str) -> Result<Document, DocumentError> { local(&format!(r#"{{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]{fields}}}"#)) }

fn daemons(document: &Document, os: Os) -> Result<Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, zirbana::daemon::Scope>>, Failure> {
    Ok(resolved(document, os).map_err(Failure::Resolved)?.daemons)
}

fn sole(document: &Document, os: Os) -> Result<Daemon<Supervision<Start, Restart, NonZero<u16>>, zirbana::daemon::Scope>, Failure> {
    let [daemon] = <[_; 1]>::try_from(daemons(document, os)?).map_err(|daemons| Failure::Daemons(daemons.len()))?;
    Ok(daemon)
}

fn prefix() -> Result<String, Refusal> { Ok(service_prefix(&Name::try_new("tools")?, &Name::try_new("local")?)) }

fn home(os: Os) -> &'static Path {
    Path::new(match os {
        Os::Macos => "/Users/dev",
        Os::Linux => "/home/dev",
    })
}

fn services(os: Os, home: &Path) -> ServiceManager {
    let native = match os {
        Os::Macos => Manager::Launchd,
        Os::Linux => Manager::Systemd,
    };
    ServiceManager { manager: native, ..manager(Machine::Local, home) }
}

fn stated(os: Os, daemon: &Daemon<Supervision<Start, Restart, NonZero<u16>>, zirbana::daemon::Scope>) -> Result<Service, Refusal> { Ok(service(&prefix()?, daemon, home(os))) }

fn rendered(os: Os, daemon: &Daemon<Supervision<Start, Restart, NonZero<u16>>, zirbana::daemon::Scope>) -> Result<BTreeMap<PathBuf, File>, Failure> {
    Ok(services(os, home(os)).files(&stated(os, daemon)?)?)
}

fn planned(os: Os, wanted: &[Daemon<Supervision<Start, Restart, NonZero<u16>>, zirbana::daemon::Scope>], observed: &Observation) -> Result<Plan, Failure> {
    let wanted = wanted.iter().map(|daemon| stated(os, daemon)).collect::<Result<Vec<_>, _>>()?;
    services(os, home(os)).plan(&prefix()?, &wanted, observed).map_err(Failure::Planned)
}

fn bytes(files: &BTreeMap<PathBuf, File>) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, file)| (path.clone(), file.bytes.clone())).collect() }

fn held(paths: &[&str]) -> BTreeMap<PathBuf, Vec<u8>> { paths.iter().map(|path| (PathBuf::from(path), b"<held>".to_vec())).collect() }

fn shown(process: ProcessState) -> ServiceStatus { ServiceStatus { process, ..ServiceStatus::default() } }

fn staged(
    os: Os,
    wanted: &[Daemon<Supervision<Start, Restart, NonZero<u16>>, zirbana::daemon::Scope>],
    files: BTreeMap<PathBuf, Vec<u8>>,
    loaded: &[(&str, Scope, ProcessState)],
) -> Result<Plan, Failure> {
    let listed = loaded.iter().map(|&(name, scope, status)| (ServiceId::new(name.to_owned(), scope), shown(status))).collect();
    planned(os, wanted, &Observation { files, services: listed, ..Observation::default() })
}

fn removal(name: &str, scope: Scope, paths: &[&str]) -> Change {
    Change { service: ServiceId::new(name.to_owned(), scope), action: Action::Remove(paths.iter().map(PathBuf::from).collect()), upload: None, readiness: None }
}

fn found(programs: &[(zirbana::daemon::Scope, &str, &str)]) -> BTreeMap<(zirbana::daemon::Scope, String), PathBuf> {
    programs.iter().map(|(scope, program, path)| ((*scope, (*program).to_owned()), PathBuf::from(path))).collect()
}

// --- [STATUS]

#[rstest]
#[case::job_running_beside_a_failed_run(
    Manager::Launchd,
    0,
    "{\n\t\"Label\" = \"zirbana.tools.local.sync\";\n\t\"LastExitStatus\" = 512;\n\t\"PID\" = 71692;\n};\n",
    ProcessState::Running { pid: const { NonZero::new(71_692).unwrap() } }
)]
#[case::job_exited_three_beside_a_nested_process_id(Manager::Launchd, 0, "{\n\t\"_AdditionalProperties\" = {\n\t\t\"PID\" = 999;\n\t};\n\t\"LastExitStatus\" = 768;\n};\n", ProcessState::Exited { code: 3 })]
#[case::job_aborted_with_a_core_dump(Manager::Launchd, 0, "{\n\t\"LastExitStatus\" = 134;\n};\n", ProcessState::Signalled { signal: const { NonZero::new(6).unwrap() } })]
#[case::job_not_loaded(Manager::Launchd, 113, "Could not find service \"zirbana.tools.local.sync\" in domain for port\n", ProcessState::NotLoaded)]
#[case::unit_exited_two(Manager::Systemd, 0, "MainPID=0\nExecMainCode=1\nExecMainStatus=2\n", ProcessState::Exited { code: 2 })]
#[case::unit_dumped_by_abort_in_another_order(Manager::Systemd, 0, "ExecMainStatus=6\nNeedDaemonReload=no\nExecMainCode=3\nMainPID=0\n", ProcessState::Signalled { signal: const { NonZero::new(6).unwrap() } })]
#[case::unit_never_loaded(Manager::Systemd, 0, "MainPID=0\nExecMainCode=0\nExecMainStatus=0\n", ProcessState::NotLoaded)]
#[case::unit_not_found(Manager::Systemd, 4, "LoadState=not-found\n", ProcessState::NotLoaded)]
fn native_exit_evidence_distinguishes_a_running_exited_signalled_or_unloaded_job(
    #[case] manager: Manager,
    #[case] exit: u32,
    #[case] output: &str,
    #[case] want: ProcessState,
) -> Result<(), ServiceError> {
    assert_eq!(manager.decode_status(SYNC, exit, output)?, shown(want), "{manager} exited {exit} with {output:?}");
    Ok(())
}

#[rstest]
#[case::launchctl_exit_of_neither_list_nor_absence(Manager::Launchd, 5, "{\n\t\"PID\" = 42;\n};")]
#[case::job_stopped_by_a_signal(Manager::Launchd, 0, "{\n\t\"LastExitStatus\" = 4991;\n};")]
#[case::unit_with_no_code(Manager::Systemd, 0, "MainPID=0\nExecMainStatus=0\n")]
#[case::unreadable_reload_evidence(Manager::Systemd, 0, "MainPID=224\nExecMainCode=0\nExecMainStatus=0\nNeedDaemonReload=unknown\n")]
fn unreadable_answer_fails_naming_its_manager_service_exit_and_output(#[case] manager: Manager, #[case] exit: u32, #[case] output: &str) {
    assert_matches!(
        manager.decode_status(SYNC, exit, output),
        Err(ServiceError::Status { manager: by, service, exit: ended, output: printed }) if by == manager && service == SYNC && ended == exit && printed == output,
        "{manager}, exit {exit}, output: {output}"
    );
}

#[tokio::test]
async fn launchd_observation_keeps_the_loaded_labels_of_its_prefix_and_marks_only_the_disabled_one() -> Result<(), Box<dyn core::error::Error>> {
    let domain = [
        "gui/501 = {",
        "\ttype = login",
        "\tendpoint destination = com.apple.xpc.launchd.domain.user.501",
        "\tservices = {",
        "\t\t   17473      1 \tcom.apple.Finder",
        "\t\t       0      - \tzirbana.tools.local.sync",
        "\t\t   20474     -1 \tzirbana.tools.local.idler",
        "\t\t       0      0 \tzirbana.tools.local.idler-old",
        "\t\t       0      0 \tzirbana.tools.local.stray",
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
    let reply = move |command: &str| match command {
        "id -u" => (0, b"501\n".to_vec()),
        "launchctl print gui/501" => (0, domain.clone().into_bytes()),
        "launchctl print system" => (0, b"system = {\n\tservices = {\n\t}\n}".to_vec()),
        listed if listed.starts_with("launchctl list ") => (0, b"{\n\t\"LastExitStatus\" = 0;\n};\n".to_vec()),
        read if read.starts_with("sh -c ") => (0, Vec::new()),
        other => (127, other.as_bytes().to_vec()),
    };
    ssh::with_host(reply, async |host| {
        let services = ServiceManager { machine: Machine::from(host), ..services(Os::Macos, home(Os::Macos)) };
        let observed = services.observe(&prefix()?, &[], NonZero::<usize>::MIN).await.map_err(Failure::Planned)?;
        let enabled = observed.services.into_iter().map(|(id, status)| (id.scope, id.name, status.enabled)).collect::<Vec<_>>();
        let want = [("idler", Some(false)), ("idler-old", None), ("stray", None), ("sync", None)].map(|(name, enabled)| (Scope::User, format!("zirbana.tools.local.{name}"), enabled));
        assert_eq!(enabled, want, "the loaded services of the tools backend's local environment");
        Ok(())
    })
    .await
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
    let programs = found(&[(zirbana::daemon::Scope::User, "syncd", "/usr/bin/syncd"), (zirbana::daemon::Scope::System, "syncd", "/usr/sbin/syncd")]);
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

// --- [CHANGES]

#[rstest]
#[case::unloaded_job_with_a_matching_file(Os::Macos, "", true, None, Some(shown(ProcessState::NotLoaded)), Action::Start)]
#[case::signalled_job_beside_an_edited_file(
    Os::Macos,
    "",
    false,
    Some("/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist"),
    Some(shown(ProcessState::Signalled { signal: const { NonZero::new(9).unwrap() } })),
    Action::Restart
)]
#[case::running_job_beside_its_file(Os::Macos, "", true, None, Some(shown(RUNNING)), |_| Action::Unchanged)]
#[case::manual_unloaded_beside_an_edited_file(Os::Macos, MANUAL, false, Some("/Users/dev/.zirbana/daemons/zirbana.tools.local.sync.plist"), None, Action::Install)]
#[case::manual_unloaded_beside_its_file(Os::Macos, MANUAL, true, None, None, |_| Action::Unchanged)]
#[case::running_unit_with_only_environment_drift(Os::Linux, "", true, Some("/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env"), Some(shown(RUNNING)), Action::Restart)]
#[case::failed_enabled_unit_with_current_files(
    Os::Linux, "", true, None, Some(ServiceStatus { process: ProcessState::Exited { code: 1 }, active: Some(ActiveState::Failed), enabled: Some(true), ..ServiceStatus::default() }), Action::Start
)]
#[case::finished_unit_with_explicitly_disabled_restarts(
    Os::Linux, r#", "keep":{"restart":"never"}"#, true, None,
    Some(ServiceStatus { process: ProcessState::Exited { code: 0 }, active: Some(ActiveState::Inactive), enabled: Some(true), ..ServiceStatus::default() }), |_| Action::Unchanged
)]
#[case::running_but_disabled_automatic_unit(
    Os::Linux, "", true, None, Some(ServiceStatus { process: RUNNING, active: Some(ActiveState::Active), enabled: Some(false), ..ServiceStatus::default() }), Action::Start
)]
#[case::running_manual_unit_with_a_stale_enablement_link(
    Os::Linux, MANUAL, true, None, Some(ServiceStatus { process: RUNNING, active: Some(ActiveState::Active), enabled: Some(true), ..ServiceStatus::default() }), Action::Install
)]
#[case::running_manual_unit_with_a_stale_enablement_link_and_environment_drift(
    Os::Linux, MANUAL, true, Some("/home/dev/.zirbana/daemons/zirbana.tools.local.sync.env"),
    Some(ServiceStatus { process: RUNNING, active: Some(ActiveState::Active), enabled: Some(true), ..ServiceStatus::default() }), Action::Restart
)]
fn a_job_reconciles_file_drift_and_manager_state_independently(
    #[case] os: Os,
    #[case] fields: &str,
    #[case] installed: bool,
    #[case] edited: Option<&str>,
    #[case] running: Option<ServiceStatus>,
    #[case] want: fn(BTreeMap<PathBuf, File>) -> Action,
) -> Result<(), Failure> {
    let daemon = sole(&sync(fields)?, os)?;
    let wanted = rendered(os, &daemon)?;
    let mut on_disk = if installed { bytes(&wanted) } else { BTreeMap::new() };
    on_disk.extend(held(edited.as_slice()));
    let job = ServiceId::new(SYNC.to_owned(), Scope::User);
    let observed = Observation { files: on_disk, services: running.map(|state| (job.clone(), state)).into_iter().collect(), ..Observation::default() };
    let changes = planned(os, &[daemon], &observed)?;
    let want = Change { service: job, action: want(wanted), upload: None, readiness: None };
    assert_eq!(changes.stages().map(Iterator::collect::<Vec<_>>).collect::<Vec<_>>(), [vec![&want]], "{os:?}, daemon fields {fields:?}, edited path {edited:?}, running {:?}", observed.services);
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
            let unit = files.values().find(|file| file.kind == FileKind::Service).ok_or("service for the uploaded binary")?;
            let directives = systemd::sections(str::from_utf8(&unit.bytes)?)?;
            let service = directives.get("Service").ok_or("service directives for the uploaded binary")?;
            let entry = format!("ExecStart=:{copy} --watch");
            assert_eq!(service.iter().copied().find(|line| line.starts_with("ExecStart=")), Some(entry.as_str()), "systemd runs the installed copy");
        }
    }
    let readiness = stated(os, &daemon)?.readiness;
    assert_matches!(&readiness, Some(Readiness::Check { check: Check::Tcp(port), within, .. }) if port.get() == 9100 && *within == Duration::from_secs(30));
    let wanted = [daemon];
    let upload = (PathBuf::from(copy), PathBuf::from("./bin/syncd"));
    let copied = BTreeMap::from([(upload.0.clone(), [0x5A; 32]), (upload.1.clone(), [0x5A; 32])]);
    let ready = readiness.filter(|_| gated).map(Box::new);
    let job = ServiceId::new(SYNC.to_owned(), Scope::User);
    let change = |action| Change { service: job.clone(), action, upload: Some(upload.clone()), readiness: ready.clone() };
    let unchanged = Change { service: job.clone(), action: Action::Unchanged, upload: None, readiness: None };
    let reconcile = |observed: &Observation| planned(os, &wanted, observed);
    let first = reconcile(&Observation::default())?;
    assert_eq!(first.stages().flatten().collect::<Vec<_>>(), [&change(Action::Start(files.clone()))], "{os:?} first load");
    let mut current = Observation { files: bytes(&files), services: BTreeMap::from([(job.clone(), shown(RUNNING))]), digests: copied, ..Observation::default() };
    assert_eq!(reconcile(&current)?.stages().flatten().collect::<Vec<_>>(), [&unchanged], "{os:?} matching files and executable");
    current.digests.insert(upload.1.clone(), [0xB7; 32]);
    assert_eq!(reconcile(&current)?.stages().flatten().collect::<Vec<_>>(), [&change(Action::Restart(files.clone()))], "{os:?} changed source executable with identical job files");
    current.digests.remove(&upload.0);
    assert_eq!(reconcile(&current)?.stages().flatten().collect::<Vec<_>>(), [&change(Action::Restart(files))], "{os:?} missing installed executable");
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
        ("zirbana.tools.local.export", Scope::User, ProcessState::Exited { code: 0 }),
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
        ("zirbana.tools.local.lost", Scope::System, ProcessState::Exited { code: 0 }),
        ("zirbana.tools.local.export", Scope::User, ProcessState::Exited { code: 0 }),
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
    #[case] loaded: &[(&str, Scope, ProcessState)],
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
    changes.sort_unstable_by(|left, right| left.service.cmp(&right.service));
    expected.sort_unstable_by(|left, right| left.service.cmp(&right.service));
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
    Action::Start
)]
#[case::turned_manual_while_running(
    Os::Macos,
    MANUAL,
    &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist"],
    removal(SYNC, Scope::User, &["/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist"]),
    Action::Install
)]
fn daemon_leaves_the_files_it_no_longer_wants_before_its_own_change(
    #[case] os: Os,
    #[case] fields: &str,
    #[case] paths: &[&str],
    #[case] removed: Change,
    #[case] action: fn(BTreeMap<PathBuf, File>) -> Action,
) -> Result<(), Failure> {
    let daemon = sole(&sync(fields)?, os)?;
    let (job, wanted) = (stated(os, &daemon)?.id, rendered(os, &daemon)?);
    let old_scope = removed.service.scope;
    let want = [removed, Change { service: job, action: action(wanted), upload: None, readiness: None }];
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
    let observed = Manager::Systemd.decode_status(SYNC, 0, &native)?;
    assert_eq!(
        observed,
        ServiceStatus {
            process: RUNNING,
            needs_reload: true,
            drop_ins: ["/usr/lib/systemd/system/service.d/10-all.conf", overrides[0], overrides[1]].map(PathBuf::from).to_vec(),
            active: Some(ActiveState::Active),
            enabled: Some(true),
            fragment: Some(PathBuf::from("/etc/systemd/system/zirbana.tools.local.sync.service")),
            masked: false,
            restarts: Some(3),
        }
    );
    let sync = ServiceId::new(SYNC.to_owned(), Scope::System);
    let masked = ServiceId::new("zirbana.tools.local.mask".to_owned(), Scope::System);
    let packaged = ServiceId::new("zirbana.tools.local.packaged".to_owned(), Scope::System);
    let packaged_fragment = PathBuf::from("/usr/lib/systemd/system/zirbana.tools.local.packaged.service");
    let user_unit = "/home/dev/.config/systemd/user/zirbana.tools.local.sync.service";
    let daemons = daemons(&document, Os::Linux)?;
    let scan_name = "zirbana.tools.local.scan";
    let scan_daemon = Name::try_new("scan")?;
    let declared_scan = daemons.iter().find(|daemon| daemon.id.name() == &scan_daemon).ok_or(Failure::Daemons(daemons.len()))?;
    let mut installed = bytes(&rendered(Os::Linux, declared_scan)?);
    installed.extend(held(&[user_unit]));
    let observed = Observation {
        services: BTreeMap::from([
            (sync.clone(), observed),
            (masked.clone(), Manager::Systemd.decode_status(&masked.name, 4, "LoadState=masked\nUnitFileState=masked\n")?),
            (packaged.clone(), ServiceStatus { fragment: Some(packaged_fragment.clone()), ..shown(RUNNING) }),
            (ServiceId::new(SYNC.to_owned(), Scope::User), shown(RUNNING)),
            (ServiceId::new(scan_name.to_owned(), Scope::System), ServiceStatus { needs_reload: true, ..shown(RUNNING) }),
        ]),
        files: installed,
        offline: BTreeSet::from([Scope::User]),
        ..Observation::default()
    };
    let planned = planned(Os::Linux, &daemons, &observed)?;
    let stages = planned.stages().map(Iterator::collect::<Vec<_>>).collect::<Vec<_>>();
    assert_eq!(stages.len(), 1, "expected a single stage with no retirements, got {planned:?}");
    let stage = stages.first().ok_or(Failure::Daemons(0))?;
    let changes = stage.iter().map(|change| (&change.service, *change)).collect::<BTreeMap<_, _>>();
    assert_eq!(stage.len(), 5, "{stage:?}");
    let blocked = |job, paths| Change { service: job, action: Action::Overridden(paths), upload: None, readiness: None };
    assert_eq!(changes.get(&sync).copied(), Some(&blocked(sync.clone(), NEVec::from((PathBuf::from(overrides[0]), vec![PathBuf::from(overrides[1])])))));
    assert_eq!(changes.get(&masked).copied(), Some(&blocked(masked.clone(), NEVec::new(PathBuf::from("/etc/systemd/system/zirbana.tools.local.mask.service")))));
    assert_eq!(changes.get(&packaged).copied(), Some(&blocked(packaged.clone(), NEVec::new(packaged_fragment))));
    let report = changes.get(&ServiceId::new("zirbana.tools.local.report".to_owned(), Scope::User)).ok_or(Failure::Daemons(changes.len()))?;
    let scan = changes.get(&ServiceId::new(scan_name.to_owned(), Scope::System)).ok_or(Failure::Daemons(changes.len()))?;
    assert_matches!(&report.action, Action::Install(files) if report.service == ServiceId::new("zirbana.tools.local.report".to_owned(), Scope::User)
        && files.keys().map(PathBuf::as_path).eq([
            Path::new("/home/dev/.config/systemd/user/zirbana.tools.local.report.service"),
            Path::new("/home/dev/.zirbana/daemons/zirbana.tools.local.report.env"),
        ]), "{report:?}");
    assert_matches!(&scan.action, Action::Restart(files) if scan.service == ServiceId::new(scan_name.to_owned(), Scope::System)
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
    let order = planned.stages().map(|stage| stage.map(|change| change.service.name.as_str()).collect::<BTreeSet<_>>()).collect::<Vec<_>>();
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
    let observed = Observation { open_file_limit: Some(524_288), ..Observation::default() };
    let Err(Failure::Planned(failures)) = planned(Os::Linux, &daemons(&document, Os::Linux)?, &observed) else { return Err(Failure::Daemons(0)) };
    let refused = failures.iter().map(|failure| match failure {
        ServiceError::Unsupported { service, field: Field::OpenFiles, manager: Manager::Systemd, found } => Some((service.as_str(), found.as_str())),
        _ => None,
    });
    assert_eq!(
        refused.collect::<BTreeSet<_>>(),
        BTreeSet::from([Some(("zirbana.tools.local.net", "524289")), Some((SYNC, "524289"))]),
        "a user manager whose hard limit is 524288 open files: {failures:?}"
    );
    Ok(())
}

#[rstest]
#[case::documents("/Users/dev/Documents/sync")]
#[case::below_the_desktop("/Users/dev/Desktop/tools/sync")]
#[case::downloads_itself("/Users/dev/Downloads")]
fn cwd_under_a_folder_tcc_guards_is_refused_on_a_mac(#[case] cwd: &str) -> Result<(), Failure> {
    let daemon = sole(&sync(&format!(r#","cwd":"{cwd}""#))?, Os::Macos)?;
    let got = planned(Os::Macos, &[daemon], &Observation::default());
    assert_matches!(
        &got,
        Err(Failure::Planned(failures))
            if matches!(failures.split_first(), (ServiceError::Unsupported { service, field: Field::WorkingDirectory, manager: Manager::Launchd, found }, []) if service == SYNC && found == cwd),
        "`cwd: '{cwd}'` under home `/Users/dev`"
    );
    Ok(())
}

#[rstest]
#[case::mac_name_extending_a_guarded_one(Os::Macos, "/Users/dev/Documentsync")]
#[case::linux_documents(Os::Linux, "/home/dev/Documents/sync")]
fn cwd_outside_the_folders_tcc_guards_on_a_mac_is_planned(#[case] os: Os, #[case] cwd: &str) -> Result<(), Failure> {
    let daemon = sole(&sync(&format!(r#","cwd":"{cwd}""#))?, os)?;
    let want = Change { service: ServiceId::new(SYNC.to_owned(), Scope::User), action: Action::Start(rendered(os, &daemon)?), upload: None, readiness: None };
    let changes = planned(os, &[daemon], &Observation::default())?;
    assert_eq!(changes.stages().flatten().collect::<Vec<_>>(), [&want], "{os:?}, `cwd: '{cwd}'` under home {}", home(os).display());
    Ok(())
}
