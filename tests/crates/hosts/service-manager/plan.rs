use core::num::NonZero;
use core::slice;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana_machine::files::Entry;
use zirbana_service_manager::plan::{Action, Change, Plan};
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Scope, Signal, Start, Stop};
use zirbana_service_manager::{ActiveState, Field, Manager, Observation, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{PREFIX, SYNC, home, service, services, sync};

// --- [FIXTURES] ------------------------------------------------------------------------

const RUNNING: ProcessState = ProcessState::Running { pid: NonZero::new(4_242).unwrap() };

const VARIABLES: &str = "/home/dev/.example/services/example.sync.env";

const UNIT: &str = "/home/dev/.config/systemd/user/example.sync.service";

fn supervisor(manager: Manager) -> ServiceManager { services(manager, Path::new(home(manager))) }

fn changes(manager: Manager, wanted: &[Service], observed: &Observation) -> Result<Vec<Change>, NEVec<ServiceError>> {
    Ok(supervisor(manager).plan(PREFIX, wanted, observed)?.stages().flatten().cloned().collect_vec())
}

fn stages(plan: &Plan) -> Vec<Vec<&Change>> { plan.stages().map(|stage| stage.sorted_by_key(|unit| &unit.service).collect_vec()).collect_vec() }

fn held(paths: &[&str]) -> BTreeMap<PathBuf, Entry> { paths.iter().map(|path| (PathBuf::from(path), Entry::File(b"<held>".to_vec()))).collect() }

fn shown(process: ProcessState) -> ServiceStatus { ServiceStatus { process, ..ServiceStatus::default() } }

fn active(process: ProcessState, active: ActiveState, enabled: bool) -> ServiceStatus { ServiceStatus { process, active: Some(active), enabled: Some(enabled), ..ServiceStatus::default() } }

fn id(name: &str, scope: Scope) -> ServiceId { ServiceId::new(format!("{PREFIX}{name}"), scope) }

const fn change(service: ServiceId, action: Action) -> Change { Change { service, action, upload: None, readiness: None } }

fn removal(name: &str, scope: Scope, paths: &[&str]) -> Change { change(id(name, scope), Action::Remove(paths.iter().map(PathBuf::from).collect())) }

fn manual() -> Service { Service { start: Start::Manual, ..sync() } }

fn installed(manager: Manager, present: &[&Service]) -> Result<Observation, ServiceError> {
    let native = supervisor(manager);
    let files = present.iter().map(|stated| native.files(stated)).collect::<Result<Vec<_>, _>>()?;
    let status = |stated: &Service| match manager {
        Manager::Launchd => shown(RUNNING),
        Manager::Systemd => ServiceStatus { fragment: Some(native.unit_path(&stated.id, stated.start)), ..active(RUNNING, ActiveState::Active, true) },
    };
    Ok(Observation { files: files.into_iter().flatten().collect(), services: present.iter().map(|stated| (stated.id.clone(), status(stated))).collect(), ..Observation::default() })
}

#[track_caller]
fn assert_unsupported(manager: Manager, wanted: &[Service], observed: &Observation, expected: &[(&str, Field, &str)]) {
    let order = |left: &(&str, Field, &str), right: &(&str, Field, &str)| (left.0, left.2).cmp(&(right.0, right.2));
    let plan = supervisor(manager).plan(PREFIX, wanted, observed);
    let actual = plan.as_ref().err().and_then(|errors| {
        errors
            .iter()
            .map(|error| match error {
                ServiceError::Unsupported { manager: by, service, field, found } if *by == manager => Some((service.as_str(), *field, found.as_str())),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
    });
    assert_eq!(actual.map(|refused| refused.into_iter().sorted_by(order).collect_vec()), Some(expected.iter().copied().sorted_by(order).collect_vec()), "{plan:?}");
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OWNERSHIP]

#[rstest]
#[case::launchd_parent(Manager::Launchd, PREFIX, service("x", Scope::User, &["/opt/worker"]), service("x.api-2", Scope::System, &["/opt/api"]))]
#[case::launchd_nested(Manager::Launchd, "example.x.", service("x.api-2", Scope::System, &["/opt/api"]), service("x", Scope::User, &["/opt/worker"]))]
#[case::systemd_parent(
    Manager::Systemd, PREFIX, service("x", Scope::User, &["/opt/worker"]), service("x.api-2", Scope::System, &["/opt/api"])
)]
#[case::systemd_nested(
    Manager::Systemd, "example.x.", service("x.api-2", Scope::System, &["/opt/api"]), service("x", Scope::User, &["/opt/worker"])
)]
fn a_project_changes_its_own_service_beside_a_parent_or_nested_one(#[case] manager: Manager, #[case] prefix: &str, #[case] own: Service, #[case] other: Service) -> Result<(), NEVec<ServiceError>> {
    let native = supervisor(manager);
    let files = native.files(&own)?;
    let (before, after) = (installed(manager, &[&other])?, installed(manager, &[&own, &other])?);
    let retired = change(own.id.clone(), Action::Remove(files.keys().cloned().collect()));
    let wanted = slice::from_ref(&own);
    assert_eq!(stages(&native.plan(prefix, wanted, &before)?), [[&change(own.id.clone(), Action::Start(files))]]);
    assert_eq!(stages(&native.plan(prefix, wanted, &after)?), [[&change(own.id.clone(), Action::Unchanged)]]);
    assert_eq!(stages(&native.plan(prefix, &[], &after)?), [[&retired]]);
    assert_eq!(stages(&native.plan(prefix, &[], &before)?), Vec::<Vec<&Change>>::new());
    Ok(())
}

#[rstest]
#[case::manual_daemon(Manager::Launchd, Service { start: Start::Manual, ..service("sync", Scope::System, &["/opt/sync"]) }, &["/var/lib/example/services/example.sync.plist"])]
#[case::manual_agent(Manager::Launchd, manual(), &["/Users/dev/.example/services/example.sync.plist"])]
#[case::stopped_user_manager(
    Manager::Systemd, sync(), &["/home/dev/.config/systemd/user/example.sync.service", VARIABLES, "/home/dev/.config/systemd/user/default.target.wants/example.sync.service"], Scope::User
)]
#[case::manual_unit(
    Manager::Systemd, Service { start: Start::Manual, ..service("sync", Scope::System, &["/opt/sync"]) },
    &["/etc/systemd/system/example.sync.service", "/var/lib/example/services/example.sync.env"],
    _, active(ProcessState::NotLoaded, ActiveState::Inactive, false)
)]
fn withdrawal_finds_an_installation_before_its_first_start(
    #[case] manager: Manager,
    #[case] stated: Service,
    #[case] removed: &[&str],
    #[case(opt)] offline: Option<Scope>,
    #[case(opt)] status: Option<ServiceStatus>,
) -> Result<(), NEVec<ServiceError>> {
    let files = supervisor(manager).files(&stated)?;
    let absent = Observation { offline: offline.into_iter().collect(), ..Observation::default() };
    let present = Observation { files: files.clone(), services: status.map(|state| (stated.id.clone(), state)).into_iter().collect(), offline: absent.offline.clone(), ..Observation::default() };
    let wanted = slice::from_ref(&stated);
    assert_eq!(changes(manager, wanted, &absent)?, [change(stated.id.clone(), Action::Install(files))]);
    assert_eq!(changes(manager, wanted, &present)?, [change(stated.id.clone(), Action::Unchanged)]);
    assert_eq!(changes(manager, &[], &present)?, [removal("sync", stated.id.scope, removed)]);
    Ok(())
}

#[rstest]
#[case::launchd(Manager::Launchd)]
#[case::systemd(Manager::Systemd)]
fn withdrawal_stops_a_loaded_service_even_after_its_files_disappear(#[case] manager: Manager) -> Result<(), NEVec<ServiceError>> {
    let observed = Observation { files: BTreeMap::new(), ..installed(manager, &[&sync()])? };
    assert_eq!(changes(manager, &[], &observed)?, [removal("sync", Scope::User, &[])]);
    Ok(())
}

#[rstest]
#[case::child_and_neighbor(Manager::Systemd, PREFIX, "example.db.primary", "examples.sync")]
#[case::project_and_prefix(Manager::Launchd, "example.web.", "example.web", "example.web.")]
#[case::initial_character(Manager::Launchd, PREFIX, "example.2sync", "example.Sync")]
#[case::punctuation(Manager::Systemd, PREFIX, "example.sync_worker", "example.sync@1")]
fn a_request_reports_each_unowned_name_and_its_prefix(#[case] manager: Manager, #[case] prefix: &str, #[case] first: &str, #[case] second: &str) {
    let named = |name: &str| Service { id: ServiceId::new(name.to_owned(), Scope::User), ..sync() };
    let existing = named(first);
    let observed = Observation { services: BTreeMap::from([(existing.id.clone(), shown(RUNNING))]), ..Observation::default() };
    let wanted = [existing, named(&format!("{prefix}sync")), named(second)];
    let refused = supervisor(manager).plan(prefix, &wanted, &observed);
    let names = refused.as_ref().err().and_then(|errors| {
        errors
            .iter()
            .map(|error| match error {
                ServiceError::Unowned { service, prefix: missed } => Some((service.as_str(), missed.as_str())),
                _ => None,
            })
            .sorted()
            .collect::<Option<Vec<_>>>()
    });
    assert_eq!(names, Some([first, second].map(|name| (name, prefix)).into_iter().sorted().collect_vec()), "{refused:?}");
}

#[rstest]
#[case::units_and_variables(
    Manager::Systemd,
    &[
        "/home/dev/.config/systemd/user/example.old.service",
        "/home/dev/.example/services/example.old.env",
        "/home/dev/.config/systemd/user/example.notes.txt",
        "/home/dev/.config/systemd/user/example.web.api.service",
        "/etc/systemd/system/example.old.env",
    ],
    &["/home/dev/.config/systemd/user/example.old.service", "/home/dev/.example/services/example.old.env"]
)]
#[case::automatic_and_manual_property_lists(
    Manager::Launchd,
    &[
        "/Users/dev/Library/LaunchAgents/example.old.plist",
        "/Users/dev/.example/services/example.old.plist",
        "/Users/dev/.example/services/example.old.env",
        "/Users/dev/Library/LaunchAgents/examples.old.plist",
        "/Users/dev/Library/LaunchAgents/example.Old.plist",
        "/Users/dev/Downloads/example.old.plist",
    ],
    &["/Users/dev/.example/services/example.old.plist", "/Users/dev/Library/LaunchAgents/example.old.plist"]
)]
fn retirement_ignores_other_owners_and_foreign_files(#[case] manager: Manager, #[case] paths: &[&str], #[case] removed: &[&str]) -> Result<(), NEVec<ServiceError>> {
    let foreign = ["example.web.api", "examples.old", "example.sync_worker", "example.Old"].map(|name| (ServiceId::new(name.to_owned(), Scope::System), shown(RUNNING)));
    let observed = Observation { files: held(paths), services: foreign.into(), ..Observation::default() };
    assert_eq!(changes(manager, &[], &observed)?, [removal("old", Scope::User, removed)]);
    Ok(())
}

#[rstest]
#[case::launchd(Manager::Launchd, shown(ProcessState::Ended(ExitStatus::Exited(0))), &[])]
#[case::systemd(Manager::Systemd, active(ProcessState::Ended(ExitStatus::Exited(0)), ActiveState::Active, true), &["/home/dev/.config/systemd/user/example.export.timer"])]
fn a_timer_changes_in_its_own_scope_and_leaves_before_a_service_takes_its_name(#[case] manager: Manager, #[case] status: ServiceStatus, #[case] stray: &[&str]) -> Result<(), NEVec<ServiceError>> {
    let native = supervisor(manager);
    let environment = BTreeMap::from([("REGION".to_owned(), "west".to_owned())]);
    let timer = Service { schedule: Some(Schedule::Interval(Duration::from_hours(1))), environment, background: true, ..service("export", Scope::User, &["/opt/export"]) };
    let files = native.files(&timer)?;
    let retired = change(timer.id.clone(), Action::Remove(files.keys().cloned().collect()));
    let observed = Observation { files, services: BTreeMap::from([(timer.id.clone(), status)]), ..Observation::default() };
    let [user, system] = [Scope::User, Scope::System].map(|scope| service("export", scope, &["/opt/daemon"]));
    assert_eq!(changes(manager, slice::from_ref(&timer), &observed)?, [change(timer.id.clone(), Action::Unchanged)]);
    assert_eq!(changes(manager, &[], &observed)?, slice::from_ref(&retired));
    assert_eq!(changes(manager, slice::from_ref(&system), &observed)?, [retired, change(system.id.clone(), Action::Start(native.files(&system)?))]);
    let replaced = native.files(&user)?;
    let want = if stray.is_empty() { vec![change(user.id.clone(), Action::Restart(replaced))] } else { vec![removal("export", Scope::User, stray), change(user.id.clone(), Action::Start(replaced))] };
    assert_eq!(changes(manager, &[user], &observed)?, want);
    Ok(())
}

#[test]
fn a_whole_name_claims_itself_and_no_longer_one() -> Result<(), NEVec<ServiceError>> {
    let (own, longer) = (service("export", Scope::User, &["/opt/export"]), service("exporter", Scope::User, &["/opt/export"]));
    let native = supervisor(Manager::Systemd);
    let observed = installed(Manager::Systemd, &[&own, &longer])?;
    let planned = |wanted: &[Service]| Ok::<_, NEVec<ServiceError>>(native.plan(&own.id.name, wanted, &observed)?.stages().flatten().cloned().collect_vec());
    assert_eq!(planned(slice::from_ref(&own))?, [change(own.id.clone(), Action::Unchanged)]);
    assert_eq!(planned(&[])?, [change(own.id.clone(), Action::Remove(native.files(&own)?.into_keys().collect()))]);
    assert!(matches!(planned(slice::from_ref(&longer)).map_err(|refused| refused.first().to_string()), Err(message) if message.contains("example.exporter")));
    Ok(())
}

// --- [OVERRIDES]

#[test]
fn an_offline_manager_preserves_a_mask_on_install_and_removal() -> Result<(), NEVec<ServiceError>> {
    let unit = PathBuf::from("/home/dev/.config/systemd/user/example.sync.service");
    let observed = Observation { files: BTreeMap::from([(unit.clone(), Entry::Link(PathBuf::from("/dev/null")))]), offline: BTreeSet::from([Scope::User]), ..Observation::default() };
    let plan = |wanted: &[Service]| changes(Manager::Systemd, wanted, &observed);
    let blocked = change(sync().id, Action::Overridden(nev![unit]));
    assert_eq!((plan(&[sync()])?, plan(&[])?), (vec![blocked.clone()], vec![blocked]));
    Ok(())
}

#[test]
fn overrides_block_replacement_and_retirement_without_blocking_other_units() -> Result<(), NEVec<ServiceError>> {
    let overrides = ["/etc/systemd/system/example.sync.service.d/20-operator.conf", "/run/systemd/system/example.sync.service.d/30-incident.conf"].map(PathBuf::from);
    let packaged = PathBuf::from("/usr/lib/systemd/system/example.packaged.service");
    let system = |name| service(name, Scope::System, &["/opt/run"]);
    let (scan, report) = (system("scan"), service("report", Scope::User, &["/opt/run"]));
    let global = PathBuf::from("/usr/lib/systemd/system/service.d/10-all.conf");
    let drop_ins = core::iter::once(global.clone()).chain(overrides.clone()).collect();
    let native = supervisor(Manager::Systemd);
    let files = native.files(&scan)?;
    let observed = Observation {
        services: BTreeMap::from([
            (id("sync", Scope::System), ServiceStatus { drop_ins, fragment: Some(PathBuf::from("/etc/systemd/system/example.sync.service")), ..shown(RUNNING) }),
            (id("mask", Scope::System), ServiceStatus { masked: true, ..ServiceStatus::default() }),
            (id("packaged", Scope::System), ServiceStatus { fragment: Some(packaged.clone()), ..shown(RUNNING) }),
            (scan.id.clone(), ServiceStatus { needs_reload: true, drop_ins: vec![global], ..shown(RUNNING) }),
        ]),
        files: files.clone().into_iter().chain(held(&["/home/dev/.config/systemd/user/example.sync.service"])).collect(),
        offline: BTreeSet::from([Scope::User]),
        ..Observation::default()
    };
    let blocked = |name, paths| change(id(name, Scope::System), Action::Overridden(paths));
    let [first, second] = overrides;
    let mask = blocked("mask", nev![PathBuf::from("/etc/systemd/system/example.mask.service")]);
    let vendor = blocked("packaged", nev![packaged]);
    let operator = blocked("sync", nev![first, second]);
    let wanted = [system("sync"), scan.clone(), report.clone(), system("mask"), system("packaged")];
    let proposed = native.plan(PREFIX, &wanted, &observed)?;
    let install = change(report.id.clone(), Action::Install(native.files(&report)?));
    let restart = change(scan.id.clone(), Action::Restart(files));
    assert_eq!(stages(&proposed), [[&mask, &vendor, &install, &restart, &operator]]);
    let retired = native.plan(PREFIX, &[scan], &observed)?;
    let user = removal("sync", Scope::User, &["/home/dev/.config/systemd/user/example.sync.service"]);
    assert_eq!(stages(&retired), [vec![&mask, &vendor, &user, &operator], vec![&restart]]);
    Ok(())
}

#[rstest]
#[case::drop_in("/etc/systemd/system/example.export.timer.d/10-operator.conf", None)]
#[case::mask("/etc/systemd/system/example.export.timer", Some("/dev/null"))]
fn an_override_of_a_timer_blocks_its_service(#[case] path: &str, #[case] masked: Option<&str>) -> Result<(), NEVec<ServiceError>> {
    let timer = Service { schedule: Some(Schedule::Interval(Duration::from_hours(1))), ..service("export", Scope::System, &["/opt/export"]) };
    let path = PathBuf::from(path);
    let status = ServiceStatus { drop_ins: if masked.is_none() { vec![path.clone()] } else { Vec::new() }, ..ServiceStatus::default() };
    let observed = Observation {
        files: masked.map(|target| (path.clone(), Entry::Link(PathBuf::from(target)))).into_iter().collect(),
        services: BTreeMap::from([(timer.id.clone(), status)]),
        ..Observation::default()
    };
    assert_eq!(changes(Manager::Systemd, slice::from_ref(&timer), &observed)?, [change(timer.id, Action::Overridden(nev![path]))]);
    Ok(())
}

// --- [CONVERGENCE]

#[rstest]
#[case::unloaded_agent(Manager::Launchd, sync(), Action::Start, shown(ProcessState::NotLoaded))]
#[case::signalled_agent_after_an_edit(Manager::Launchd, sync(), Action::Restart, shown(ProcessState::Ended(ExitStatus::Signalled(9))), "/Users/dev/Library/LaunchAgents/example.sync.plist")]
#[case::manual_agent_after_an_edit(Manager::Launchd, manual(), Action::Install, _, "/Users/dev/.example/services/example.sync.plist")]
#[case::edited_variables(Manager::Systemd, sync(), Action::Restart, shown(RUNNING), VARIABLES)]
#[case::failed_unit(Manager::Systemd, sync(), Action::Start, active(ProcessState::Ended(ExitStatus::Exited(1)), ActiveState::Failed, true))]
#[case::finished_unit(Manager::Systemd, sync(), |_| Action::Unchanged, ServiceStatus { finished: true, ..active(ProcessState::Ended(ExitStatus::Exited(0)), ActiveState::Inactive, true) })]
#[case::stopped_unit(Manager::Systemd, sync(), Action::Start, active(ProcessState::Ended(ExitStatus::Exited(0)), ActiveState::Inactive, true))]
#[case::finished_manual_unit_after_an_edit(
    Manager::Systemd, manual(), Action::Install, ServiceStatus { finished: true, ..active(ProcessState::Ended(ExitStatus::Exited(0)), ActiveState::Inactive, false) }, VARIABLES
)]
#[case::running_but_disabled(Manager::Systemd, sync(), Action::Start, active(RUNNING, ActiveState::Active, false))]
#[case::disabled_and_edited(Manager::Systemd, sync(), Action::Restart, active(RUNNING, ActiveState::Active, false), VARIABLES)]
#[case::stale_link_on_a_manual_unit(Manager::Systemd, manual(), Action::Install, active(RUNNING, ActiveState::Active, true))]
#[case::stale_link_and_edited_variables(Manager::Systemd, manual(), Action::Restart, active(RUNNING, ActiveState::Active, true), VARIABLES)]
fn a_service_converges_from_its_files_and_running_state(
    #[case] manager: Manager,
    #[case] stated: Service,
    #[case] want: fn(BTreeMap<PathBuf, Entry>) -> Action,
    #[case(opt)] status: Option<ServiceStatus>,
    #[case(opt)] edited: Option<&str>,
) -> Result<(), NEVec<ServiceError>> {
    let files = supervisor(manager).files(&stated)?;
    let observed = Observation {
        files: files.clone().into_iter().chain(held(edited.as_slice())).collect(),
        services: status.map(|state| (stated.id.clone(), state)).into_iter().collect(),
        ..Observation::default()
    };
    assert_eq!(changes(manager, slice::from_ref(&stated), &observed)?, [change(stated.id, want(files))]);
    Ok(())
}

#[rstest]
#[case::launchd_waits_after_start(Manager::Launchd, Vec::new(), true)]
#[case::systemd_waits_after_start(Manager::Systemd, Vec::new(), true)]
#[case::systemd_runs_the_check_inside_the_unit(Manager::Systemd, vec!["/opt/example/ready".to_owned()], false)]
fn a_changed_or_missing_program_restarts_with_the_installed_copy_and_its_readiness_check(
    #[case] manager: Manager,
    #[case] runner: Vec<String>,
    #[case] waits: bool,
) -> Result<(), NEVec<ServiceError>> {
    let readiness = Readiness::Check { check: Check::Tcp(const { NonZero::new(9_100).unwrap() }), within: Duration::from_secs(30), runner };
    let source = PathBuf::from("./bin/syncd");
    let copy = format!("{}/.example/programs/example.sync/syncd", home(manager));
    let stated = Service { program: "syncd".to_owned(), upload: Some(source.clone()), readiness: Some(readiness.clone()), ..sync() };
    let direct = Service { program: copy.clone(), upload: None, ..stated.clone() };
    let files = supervisor(manager).files(&direct)?;
    let copy = PathBuf::from(copy);
    let loads = |action| Change { upload: Some((copy.clone(), source.clone())), readiness: waits.then(|| Box::new(readiness.clone())), ..change(stated.id.clone(), action) };
    let plan = |observed: &Observation| changes(manager, slice::from_ref(&stated), observed);
    let running = |digests| plan(&Observation { digests, ..installed(manager, &[&direct])? });
    let original = [0x5A; 32];
    let updated = [0xB7; 32];
    assert_eq!(plan(&Observation::default())?, [loads(Action::Start(files.clone()))]);
    assert_eq!(running(BTreeMap::from([(copy.clone(), original), (source.clone(), original)]))?, [change(stated.id.clone(), Action::Unchanged)]);
    assert_eq!(running(BTreeMap::from([(copy.clone(), original), (source.clone(), updated)]))?, [loads(Action::Restart(files.clone()))], "source changed");
    assert_eq!(running(BTreeMap::from([(source.clone(), original)]))?, [loads(Action::Restart(files))], "installed copy missing");
    Ok(())
}

#[rstest]
#[case::launchd(Manager::Launchd)]
#[case::systemd(Manager::Systemd)]
fn an_uploaded_program_stays_until_its_service_runs_another(#[case] manager: Manager) -> Result<(), NEVec<ServiceError>> {
    let native = supervisor(manager);
    let (source, folder) = (PathBuf::from("./bin/syncd"), Path::new(home(manager)).join(".example/programs/example.sync"));
    let held = Service { program: "syncd".to_owned(), upload: Some(source.clone()), ..sync() };
    let digests = [folder.join("syncd"), folder.join("relayd"), source.clone()].map(|path| (path, [0x5A; 32])).into();
    let observed = Observation { digests, ..installed(manager, &[&held])? };
    let edited = Service { environment: BTreeMap::from([("REGION".to_owned(), "west".to_owned())]), ..held.clone() };
    let renamed = Service { program: "relayd".to_owned(), ..held.clone() };
    let native_program = Service { upload: None, ..sync() };
    let restart = |stated: &Service| native.files(stated).map(|files| change(stated.id.clone(), Action::Restart(files)));
    let emptied = change(held.id, Action::Remove(BTreeSet::from([folder.clone()])));
    assert_eq!(changes(manager, slice::from_ref(&edited), &observed)?, [restart(&edited)?]);
    assert_eq!(changes(manager, slice::from_ref(&renamed), &observed)?, [emptied.clone(), Change { upload: Some((folder.join("relayd"), source)), ..restart(&renamed)? }]);
    assert_eq!(changes(manager, slice::from_ref(&native_program), &observed)?, [emptied, restart(&native_program)?]);
    Ok(())
}

#[rstest]
#[case::moved_to_system_scope(
    Manager::Systemd,
    service("sync", Scope::System, &["/opt/sync/sync"]),
    &["/home/dev/.config/systemd/user/example.sync.service", VARIABLES],
    &["/home/dev/.config/systemd/user/example.sync.service", VARIABLES],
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
    #[case] action: fn(BTreeMap<PathBuf, Entry>) -> Action,
) -> Result<(), NEVec<ServiceError>> {
    let native = supervisor(manager);
    let want = [removal("sync", Scope::User, removed), change(stated.id.clone(), action(native.files(&stated)?))];
    let observed = Observation { files: held(paths), services: BTreeMap::from([(id("sync", Scope::User), shown(RUNNING))]), ..Observation::default() };
    let proposed = native.plan(PREFIX, &[stated], &observed)?;
    assert_eq!(proposed.stages().map(|stage| stage.cloned().collect_vec()).collect_vec(), [want]);
    Ok(())
}

// --- [DEPENDENCIES]

#[test]
fn retirement_precedes_start_and_each_dependency_precedes_its_dependents() -> Result<(), NEVec<ServiceError>> {
    let named = |name, after: &[&str]| Service { after: after.iter().map(|before| format!("{PREFIX}{before}")).collect(), ..service(name, Scope::User, &["/opt/run"]) };
    let wanted = [named("api", &["db"]), named("cache", &["api", "db"]), named("db", &[]), named("web", &[])];
    let native = supervisor(Manager::Systemd);
    let observed = Observation { files: held(&["/home/dev/.config/systemd/user/example.old.service"]), ..Observation::default() };
    let plan = native.plan(PREFIX, &wanted, &observed)?;
    let start = |stated: &Service| native.files(stated).map(|files| change(stated.id.clone(), Action::Start(files)));
    let [api, cache, db, web] = wanted;
    let old = removal("old", Scope::User, &["/home/dev/.config/systemd/user/example.old.service"]);
    assert_eq!(stages(&plan), [vec![&old], vec![&start(&db)?, &start(&web)?], vec![&start(&api)?], vec![&start(&cache)?]]);
    Ok(())
}

// --- [REFUSALS]

#[test]
fn the_user_manager_limit_allows_equality_and_leaves_system_units_unrestricted() {
    let limited = |name, scope, files| Service { limits: Limits { files: NonZero::new(files), ..Limits::default() }, ..service(name, scope, &["/opt/run"]) };
    let wanted = [limited("net", Scope::User, 524_289), limited("sync", Scope::User, 600_000), limited("watch", Scope::User, 524_288), limited("log", Scope::System, 1_048_576)];
    let observed = Observation { open_file_limit: Some(524_288), ..Observation::default() };
    assert_unsupported(Manager::Systemd, &wanted, &observed, &[("example.net", Field::OpenFiles, "524289"), (SYNC, Field::OpenFiles, "600000")]);
}

#[test]
fn launchd_reports_every_unsupported_setting_for_the_service() {
    let stated = Service {
        working_directory: Some(PathBuf::from("/Users/dev/Documents/sync")),
        limits: Limits { memory: NonZero::new(1 << 20), cpus: NonZero::new(2), files: NonZero::new(4096) },
        after: BTreeSet::from(["example.net".to_owned()]),
        attempts: Attempts::Count(NonZero::<u32>::MIN),
        readiness: Some(Readiness::Notify { within: Duration::from_secs(1) }),
        stop: Stop { signal: Some(Signal::Hup), within: Duration::from_secs(1) },
        ..sync()
    };
    assert_unsupported(
        Manager::Launchd,
        &[stated],
        &Observation::default(),
        &[
            (SYNC, Field::WorkingDirectory, "/Users/dev/Documents/sync"),
            (SYNC, Field::Memory, "1048576"),
            (SYNC, Field::Cpus, "2"),
            (SYNC, Field::After, "example.net"),
            (SYNC, Field::Attempts, "1"),
            (SYNC, Field::Readiness, "notify"),
            (SYNC, Field::StopSignal, "SIGHUP"),
        ],
    );
}

#[test]
fn an_unstated_dependency_is_refused_inside_the_prefix_and_left_to_its_owner_outside() {
    let stated = Service { after: ["example.absent", "postgresql"].map(str::to_owned).into(), ..sync() };
    assert_unsupported(Manager::Systemd, &[stated], &Observation::default(), &[(SYNC, Field::After, "example.absent")]);
}

#[rstest]
#[case::launchd(Manager::Launchd)]
#[case::systemd(Manager::Systemd)]
fn a_login_in_user_scope_and_a_variable_no_program_can_read_are_refused(#[case] manager: Manager) {
    let environment = [("", "a"), ("1ST", "b"), ("LOG-LEVEL", "c"), ("REGION", "we\0st"), ("_ZONE2", "d")].map(|(name, value)| (name.to_owned(), value.to_owned())).into();
    let stated = Service { user: Some("backup".to_owned()), environment, ..sync() };
    let expected = [
        (SYNC, Field::User, "backup"),
        (SYNC, Field::Environment, ""),
        (SYNC, Field::Environment, "1ST"),
        (SYNC, Field::Environment, "LOG-LEVEL"),
        (SYNC, Field::Environment, "REGION, whose value holds NUL"),
    ];
    assert_unsupported(manager, &[stated], &Observation::default(), &expected);
}

#[rstest]
#[case::name_extending_a_guarded_one(Manager::Launchd, "/Users/dev/Documentsync")]
#[case::documents_of_a_linux_host(Manager::Systemd, "/home/dev/Documents/sync")]
fn a_working_directory_outside_the_managers_restrictions_is_installed(#[case] manager: Manager, #[case] folder: &str) -> Result<(), NEVec<ServiceError>> {
    let stated = Service { working_directory: Some(PathBuf::from(folder)), ..sync() };
    let files = supervisor(manager).files(&stated)?;
    assert_eq!(changes(manager, slice::from_ref(&stated), &Observation::default())?, [change(stated.id, Action::Start(files))]);
    Ok(())
}

// --- [COMPARISON]

#[rstest]
#[case::as_declared(&[], None, &[])]
#[case::edited_setting(&[(UNIT, "Restart=on-failure", "Restart=always")], None, &["Restart"])]
#[case::added_setting(&[(UNIT, "[Service]", "[Service]\nMemoryMax=1024")], None, &["MemoryMax"])]
#[case::edited_variable(&[(VARIABLES, "PATH=", "PATH=/opt:")], None, &["variable PATH"])]
#[case::stopped(&[], Some(active(ProcessState::Ended(ExitStatus::Exited(1)), ActiveState::Failed, true)), &["process"])]
#[case::disabled(&[], Some(active(RUNNING, ActiveState::Active, false)), &["enablement"])]
#[case::changed_since_it_was_loaded(&[], Some(ServiceStatus { needs_reload: true, ..active(RUNNING, ActiveState::Active, true) }), &["loaded unit"])]
fn a_comparison_names_what_differs_from_the_declaration(#[case] edits: &[(&str, &str, &str)], #[case] status: Option<ServiceStatus>, #[case] expected: &[&str]) -> Result<(), ServiceError> {
    let (native, stated) = (supervisor(Manager::Systemd), sync());
    let mut observed = installed(Manager::Systemd, &[&stated])?;
    for (path, from, to) in edits {
        if let Some(Entry::File(bytes)) = observed.files.get_mut(Path::new(path)) {
            *bytes = String::from_utf8_lossy(bytes).replacen(from, to, 1).into_bytes();
        }
    }
    observed.services.extend(status.map(|status| (stated.id.clone(), status)));
    observed.digests.insert(PathBuf::from("/opt/sync/sync"), [7; 32]);
    let compared = native.compare(&stated, &observed)?;
    assert_eq!(compared.differences.iter().map(ToString::to_string).collect_vec(), expected);
    assert_eq!((compared.is_installed, compared.program), (true, Some([7; 32])));
    Ok(())
}
