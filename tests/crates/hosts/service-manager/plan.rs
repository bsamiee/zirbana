use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana_service_manager::plan::{Action, Change, Plan};
use zirbana_service_manager::readiness::{Check, Readiness};
use zirbana_service_manager::{ActiveState, Attempts, Field, File, Limits, Manager, Observation, ProcessState, Restart, Scope, Service, ServiceError, ServiceId, ServiceStatus, Signal, Start, Stop};

use super::fixtures::{PREFIX, SYNC, home, service, services, sync};

// --- [FIXTURES] ------------------------------------------------------------------------

const RUNNING: ProcessState = ProcessState::Running { pid: NonZero::new(4_242).unwrap() };

const VARIABLES: &str = "/home/dev/.example/services/example.sync.env";

fn planned(manager: Manager, wanted: &[Service], observed: &Observation) -> Result<Plan, NEVec<ServiceError>> { services(manager, Path::new(home(manager))).plan(PREFIX, wanted, observed) }

fn converged(manager: Manager, wanted: &[Service], observed: &Observation) -> Result<Plan, String> { planned(manager, wanted, observed).map_err(|failures| failures.first().to_string()) }

fn files(manager: Manager, service: &Service) -> Result<BTreeMap<PathBuf, File>, ServiceError> { services(manager, Path::new(home(manager))).files(service) }

fn bytes(files: &BTreeMap<PathBuf, File>) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, file)| (path.clone(), file.bytes.clone())).collect() }

fn held(paths: &[&str]) -> BTreeMap<PathBuf, Vec<u8>> { paths.iter().map(|path| (PathBuf::from(path), b"<held>".to_vec())).collect() }

fn shown(process: ProcessState) -> ServiceStatus { ServiceStatus { process, ..ServiceStatus::default() } }

fn active(process: ProcessState, active: ActiveState, enabled: bool) -> ServiceStatus { ServiceStatus { process, active: Some(active), enabled: Some(enabled), ..ServiceStatus::default() } }

fn id(name: &str, scope: Scope) -> ServiceId { ServiceId::new(format!("{PREFIX}{name}"), scope) }

const fn change(service: ServiceId, action: Action) -> Change { Change { service, action, upload: None, readiness: None } }

fn removal(name: &str, scope: Scope, paths: &[&str]) -> Change { change(id(name, scope), Action::Remove(paths.iter().map(PathBuf::from).collect())) }

fn manual() -> Service { Service { start: Start::Manual, ..sync() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::unloaded_job_beside_its_file(Manager::Launchd, sync(), true, None, Some(shown(ProcessState::NotLoaded)), Action::Start)]
#[case::signalled_job_beside_an_edited_file(
    Manager::Launchd, sync(), false, Some("/Users/dev/Library/LaunchAgents/example.sync.plist"), Some(shown(ProcessState::Signalled { signal: const { NonZero::new(9).unwrap() } })), Action::Restart
)]
#[case::running_job_beside_its_file(Manager::Launchd, sync(), true, None, Some(shown(RUNNING)), |_| Action::Unchanged)]
#[case::manual_job_beside_an_edited_file(Manager::Launchd, manual(), false, Some("/Users/dev/.example/services/example.sync.plist"), None, Action::Install)]
#[case::manual_job_beside_its_file(Manager::Launchd, manual(), true, None, None, |_| Action::Unchanged)]
#[case::running_unit_with_edited_variables(Manager::Systemd, sync(), true, Some(VARIABLES), Some(shown(RUNNING)), Action::Restart)]
#[case::failed_unit_with_current_files(Manager::Systemd, sync(), true, None, Some(active(ProcessState::Exited { code: 1 }, ActiveState::Failed, true)), Action::Start)]
#[case::finished_unit_that_never_restarts(
    Manager::Systemd, Service { restart: Restart::Never, ..sync() }, true, None, Some(active(ProcessState::Exited { code: 0 }, ActiveState::Inactive, true)), |_| Action::Unchanged
)]
#[case::running_but_disabled_unit(Manager::Systemd, sync(), true, None, Some(active(RUNNING, ActiveState::Active, false)), Action::Start)]
#[case::manual_unit_with_a_stale_enablement_link(Manager::Systemd, manual(), true, None, Some(active(RUNNING, ActiveState::Active, true)), Action::Install)]
#[case::manual_unit_with_a_stale_link_and_edited_variables(Manager::Systemd, manual(), true, Some(VARIABLES), Some(active(RUNNING, ActiveState::Active, true)), Action::Restart)]
fn a_service_converges_from_its_files_and_its_running_state(
    #[case] manager: Manager,
    #[case] stated: Service,
    #[case] installed: bool,
    #[case] edited: Option<&str>,
    #[case] running: Option<ServiceStatus>,
    #[case] want: fn(BTreeMap<PathBuf, File>) -> Action,
) -> Result<(), Box<dyn Error>> {
    let wanted = files(manager, &stated)?;
    let mut on_disk = if installed { bytes(&wanted) } else { BTreeMap::new() };
    on_disk.extend(held(edited.as_slice()));
    let observed = Observation { files: on_disk, services: running.map(|state| (stated.id.clone(), state)).into_iter().collect(), ..Observation::default() };
    let plan = converged(manager, core::slice::from_ref(&stated), &observed)?;
    assert_eq!(plan.stages().map(Iterator::collect::<Vec<_>>).collect::<Vec<_>>(), [[&change(stated.id, want(wanted))]]);
    Ok(())
}

#[rstest]
#[case::launchd_whose_caller_waits(Manager::Launchd, Vec::new(), true)]
#[case::systemd_whose_caller_waits(Manager::Systemd, Vec::new(), true)]
#[case::systemd_whose_unit_runs_the_check(Manager::Systemd, vec!["/opt/example/ready".to_owned()], false)]
fn an_upload_follows_its_digest_and_a_check_follows_each_start(#[case] manager: Manager, #[case] runner: Vec<String>, #[case] waits: bool) -> Result<(), Box<dyn Error>> {
    let readiness = Readiness::Check { check: Check::Tcp(const { NonZero::new(9_100).unwrap() }), within: Duration::from_secs(30), runner };
    let stated = Service { program: "syncd".to_owned(), upload: Some(PathBuf::from("./bin/syncd")), readiness: Some(readiness.clone()), ..sync() };
    let copy = format!("{}/.example/programs/example.sync/syncd", home(manager));
    let files = files(manager, &stated)?;
    assert!(files.values().any(|file| String::from_utf8_lossy(&file.bytes).contains(&copy)), "the unit runs the installed copy");
    let upload = (PathBuf::from(copy), PathBuf::from("./bin/syncd"));
    let loads = |action| Change { upload: Some(upload.clone()), readiness: waits.then(|| Box::new(readiness.clone())), ..change(stated.id.clone(), action) };
    let planned = |observed: &Observation| Ok::<_, String>(converged(manager, core::slice::from_ref(&stated), observed)?.stages().flatten().cloned().collect::<Vec<_>>());
    assert_eq!(planned(&Observation::default())?, [loads(Action::Start(files.clone()))]);
    let digests = BTreeMap::from([(upload.0.clone(), [0x5A; 32]), (upload.1.clone(), [0x5A; 32])]);
    let mut current = Observation { files: bytes(&files), services: BTreeMap::from([(stated.id.clone(), shown(RUNNING))]), digests, ..Observation::default() };
    assert_eq!(planned(&current)?, [change(stated.id.clone(), Action::Unchanged)]);
    current.digests.insert(upload.1.clone(), [0xB7; 32]);
    assert_eq!(planned(&current)?, [loads(Action::Restart(files.clone()))], "the source program changed");
    current.digests.remove(&upload.0);
    assert_eq!(planned(&current)?, [loads(Action::Restart(files))], "the installed program is gone");
    Ok(())
}

#[rstest]
#[case::units_and_variables_with_their_link(
    Manager::Systemd,
    held(&[
        "/home/dev/.config/systemd/user/example.old.service",
        "/home/dev/.example/services/example.old.env",
        "/home/dev/.config/systemd/user/example.export.service",
        "/home/dev/.config/systemd/user/example.export.timer",
        "/home/dev/.config/systemd/user/example.notes.txt",
    ]),
    &[("old", Scope::User, RUNNING), ("export", Scope::User, ProcessState::Exited { code: 0 })],
    vec![removal("old", Scope::User, &[
        "/home/dev/.config/systemd/user/example.old.service",
        "/home/dev/.example/services/example.old.env",
        "/home/dev/.config/systemd/user/default.target.wants/example.old.service",
    ])]
)]
#[case::property_lists_of_each_scope_and_a_job_with_no_file(
    Manager::Launchd,
    held(&[
        "/Library/LaunchDaemons/example.old.plist",
        "/Users/dev/Library/LaunchAgents/example.old.plist",
        "/Users/dev/.example/services/example.old.plist",
        "/Users/dev/Library/LaunchAgents/examples.old.plist",
        "/Users/dev/Library/LaunchAgents/example.Old.plist",
        "/Users/dev/Downloads/example.old.plist",
    ])
    .into_iter()
    .chain([(
        PathBuf::from("/Users/dev/Library/LaunchAgents/example.export.plist"),
        br#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>Label</key><string>example.export</string><key>StartInterval</key><integer>91</integer></dict></plist>"#.to_vec(),
    )])
    .collect(),
    &[("lost", Scope::System, ProcessState::Exited { code: 0 }), ("export", Scope::User, ProcessState::Exited { code: 0 })],
    vec![
        removal("lost", Scope::System, &[]),
        removal("old", Scope::User, &["/Users/dev/.example/services/example.old.plist", "/Users/dev/Library/LaunchAgents/example.old.plist"]),
        removal("old", Scope::System, &["/Library/LaunchDaemons/example.old.plist"]),
    ]
)]
fn services_no_longer_wanted_are_removed_and_timers_and_other_owners_stay(
    #[case] manager: Manager,
    #[case] files: BTreeMap<PathBuf, Vec<u8>>,
    #[case] loaded: &[(&str, Scope, ProcessState)],
    #[case] want: Vec<Change>,
) -> Result<(), Box<dyn Error>> {
    let services = loaded.iter().map(|&(name, scope, process)| (id(name, scope), shown(process))).collect();
    let plan = converged(manager, &[], &Observation { files, services, ..Observation::default() })?;
    let mut changes = plan.stages().flatten().cloned().collect::<Vec<_>>();
    changes.sort_unstable_by(|left, right| left.service.cmp(&right.service));
    assert_eq!(changes, want);
    Ok(())
}

#[rstest]
#[case::moved_to_system_scope(
    Manager::Systemd,
    service("sync", Scope::System, &["/opt/sync/sync"]),
    &["/home/dev/.config/systemd/user/example.sync.service", VARIABLES],
    &["/home/dev/.config/systemd/user/example.sync.service", VARIABLES, "/home/dev/.config/systemd/user/default.target.wants/example.sync.service"],
    Action::Start
)]
#[case::turned_manual_while_running(
    Manager::Launchd, manual(), &["/Users/dev/Library/LaunchAgents/example.sync.plist"], &["/Users/dev/Library/LaunchAgents/example.sync.plist"], Action::Install
)]
fn a_service_leaves_its_former_files_before_its_own_change(
    #[case] manager: Manager,
    #[case] stated: Service,
    #[case] paths: &[&str],
    #[case] removed: &[&str],
    #[case] action: fn(BTreeMap<PathBuf, File>) -> Action,
) -> Result<(), Box<dyn Error>> {
    let want = [removal("sync", Scope::User, removed), change(stated.id.clone(), action(files(manager, &stated)?))];
    let observed = Observation { files: held(paths), services: BTreeMap::from([(id("sync", Scope::User), shown(RUNNING))]), ..Observation::default() };
    assert_eq!(converged(manager, &[stated], &observed)?.stages().map(|stage| stage.cloned().collect::<Vec<_>>()).collect::<Vec<_>>(), [want]);
    Ok(())
}

#[test]
fn an_override_blocks_its_own_unit_while_other_scopes_converge() -> Result<(), Box<dyn Error>> {
    let overrides = ["/etc/systemd/system/example.sync.service.d/20-operator.conf", "/run/systemd/system/example.sync.service.d/30-incident.conf"].map(PathBuf::from);
    let packaged = PathBuf::from("/usr/lib/systemd/system/example.packaged.service");
    let system = |name| service(name, Scope::System, &["/opt/run"]);
    let (scan, report) = (system("scan"), service("report", Scope::User, &["/opt/run"]));
    let drop_ins = core::iter::once(PathBuf::from("/usr/lib/systemd/system/service.d/10-all.conf")).chain(overrides.clone()).collect();
    let observed = Observation {
        services: BTreeMap::from([
            (id("sync", Scope::System), ServiceStatus { drop_ins, fragment: Some(PathBuf::from("/etc/systemd/system/example.sync.service")), ..shown(RUNNING) }),
            (id("mask", Scope::System), ServiceStatus { masked: true, ..ServiceStatus::default() }),
            (id("packaged", Scope::System), ServiceStatus { fragment: Some(packaged.clone()), ..shown(RUNNING) }),
            (id("sync", Scope::User), shown(RUNNING)),
            (scan.id.clone(), ServiceStatus { needs_reload: true, ..shown(RUNNING) }),
        ]),
        files: bytes(&files(Manager::Systemd, &scan)?).into_iter().chain(held(&["/home/dev/.config/systemd/user/example.sync.service"])).collect(),
        offline: BTreeSet::from([Scope::User]),
        ..Observation::default()
    };
    let plan = converged(Manager::Systemd, &[system("sync"), scan.clone(), report.clone(), system("mask"), system("packaged")], &observed)?;
    let blocked = |name, paths| change(id(name, Scope::System), Action::Overridden(paths));
    let [first, second] = overrides;
    let want = [
        blocked("mask", nev![PathBuf::from("/etc/systemd/system/example.mask.service")]),
        blocked("packaged", nev![packaged]),
        change(report.id.clone(), Action::Install(files(Manager::Systemd, &report)?)),
        change(scan.id.clone(), Action::Restart(files(Manager::Systemd, &scan)?)),
        blocked("sync", nev![first, second]),
    ];
    assert_eq!(plan.stages().map(|stage| stage.cloned().collect::<Vec<_>>()).collect::<Vec<_>>(), [want], "the unit of the stopped user manager is installed for the next login");
    Ok(())
}

#[test]
fn removals_come_first_then_each_service_after_those_it_starts_after() -> Result<(), Box<dyn Error>> {
    let named = |name, after: &[&str]| Service { after: after.iter().map(|before| format!("{PREFIX}{before}")).collect(), ..service(name, Scope::User, &["/opt/run"]) };
    let wanted = [named("api", &["db"]), named("cache", &["api"]), named("db", &[]), named("web", &[])];
    let plan = converged(Manager::Systemd, &wanted, &Observation { files: held(&["/home/dev/.config/systemd/user/example.old.service"]), ..Observation::default() })?;
    let order = plan.stages().map(|stage| stage.map(|change| change.service.name.as_str()).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(order, [vec!["example.old"], vec!["example.db", "example.web"], vec!["example.api"], vec!["example.cache"]]);
    Ok(())
}

#[test]
fn a_user_unit_past_its_manager_s_open_file_limit_is_refused() {
    let limited = |name, scope, files| Service { limits: Limits { open_files: NonZero::new(files), ..Limits::default() }, ..service(name, scope, &["/opt/run"]) };
    let wanted = [limited("net", Scope::User, 524_289), limited("sync", Scope::User, 524_289), limited("watch", Scope::User, 524_288), limited("log", Scope::System, 1_048_576)];
    let refused = planned(Manager::Systemd, &wanted, &Observation { open_file_limit: Some(524_288), ..Observation::default() });
    assert_matches!(refused.err().map(Vec::from).as_deref(), Some([
        ServiceError::Unsupported { service: net, field: Field::OpenFiles, .. },
        ServiceError::Unsupported { service: sync, field: Field::OpenFiles, .. },
    ]) if net == "example.net" && sync == SYNC);
}

#[test]
fn launchd_refuses_each_setting_it_has_no_key_for() {
    let stated = Service {
        working_directory: Some(PathBuf::from("/Users/dev/Documents/sync")),
        limits: Limits { memory: NonZero::new(1 << 20), cpus: NonZero::new(2), open_files: NonZero::new(4096) },
        after: BTreeSet::from(["example.net".to_owned()]),
        attempts: Attempts::Count(NonZero::<u32>::MIN),
        readiness: Some(Readiness::Notify { within: Duration::from_secs(1) }),
        stop: Stop { signal: Some(Signal::Hup), within: Duration::from_secs(1) },
        ..sync()
    };
    let refused = planned(Manager::Launchd, &[stated], &Observation::default()).err().into_iter().flatten();
    let fields = refused.filter_map(|failure| if let ServiceError::Unsupported { field, manager: Manager::Launchd, .. } = failure { Some(field) } else { None }).collect::<Vec<_>>();
    assert_eq!(fields, [Field::WorkingDirectory, Field::Memory, Field::Cpus, Field::After, Field::Attempts, Field::Readiness, Field::StopSignal]);
}

#[rstest]
#[case::name_extending_a_guarded_one(Manager::Launchd, "/Users/dev/Documentsync")]
#[case::documents_of_a_linux_host(Manager::Systemd, "/home/dev/Documents/sync")]
fn a_folder_the_host_leaves_open_to_services_is_planned(#[case] manager: Manager, #[case] folder: &str) -> Result<(), Box<dyn Error>> {
    let stated = Service { working_directory: Some(PathBuf::from(folder)), ..sync() };
    assert_eq!(converged(manager, core::slice::from_ref(&stated), &Observation::default())?.stages().flatten().count(), 1);
    Ok(())
}
