use core::num::NonZero;
use core::slice;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana_service_manager::plan::{Action, Change, Plan};
use zirbana_service_manager::readiness::{Check, Readiness};
use zirbana_service_manager::{
    ActiveState, Attempts, Field, File, Limits, Manager, Observation, ProcessState, Restart, Schedule, ScheduledService, Scope, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus,
    Signal, Start, Stop,
};

use super::fixtures::{PREFIX, SYNC, home, service, services, sync};

// --- [FIXTURES] ------------------------------------------------------------------------

const RUNNING: ProcessState = ProcessState::Running { pid: NonZero::new(4_242).unwrap() };

const VARIABLES: &str = "/home/dev/.example/services/example.sync.env";

fn supervisor(manager: Manager) -> ServiceManager { services(manager, Path::new(home(manager))) }

fn changes(manager: Manager, wanted: &[Service], observed: &Observation) -> Result<Vec<Change>, NEVec<ServiceError>> {
    Ok(supervisor(manager).plan(PREFIX, wanted, observed)?.stages().flatten().cloned().collect_vec())
}

fn stages(plan: &Plan) -> Vec<Vec<&Change>> { plan.stages().map(|stage| stage.sorted_by_key(|unit| &unit.service).collect_vec()).collect_vec() }

fn bytes(files: &BTreeMap<PathBuf, File>) -> BTreeMap<PathBuf, Vec<u8>> { files.iter().map(|(path, file)| (path.clone(), file.bytes.clone())).collect() }

fn held(paths: &[&str]) -> BTreeMap<PathBuf, Vec<u8>> { paths.iter().map(|path| (PathBuf::from(path), b"<held>".to_vec())).collect() }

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
    Ok(Observation { files: files.iter().flat_map(bytes).collect(), services: present.iter().map(|stated| (stated.id.clone(), status(stated))).collect(), ..Observation::default() })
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
    Manager::Systemd, PREFIX, service("x", Scope::User, &["/opt/worker"]), service("x.api-2", Scope::System, &["/opt/api"]),
    "/home/dev/.config/systemd/user/default.target.wants/example.x.service"
)]
#[case::systemd_nested(
    Manager::Systemd, "example.x.", service("x.api-2", Scope::System, &["/opt/api"]), service("x", Scope::User, &["/opt/worker"]),
    "/etc/systemd/system/multi-user.target.wants/example.x.api-2.service"
)]
fn a_project_changes_its_own_service_beside_a_parent_or_nested_one(
    #[case] manager: Manager,
    #[case] prefix: &str,
    #[case] own: Service,
    #[case] other: Service,
    #[case(opt)] link: Option<&str>,
) -> Result<(), NEVec<ServiceError>> {
    let native = supervisor(manager);
    let files = native.files(&own)?;
    let (before, after) = (installed(manager, &[&other])?, installed(manager, &[&own, &other])?);
    let retired = change(own.id.clone(), Action::Remove(files.keys().cloned().chain(link.map(PathBuf::from)).collect()));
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
    &["/etc/systemd/system/example.sync.service", "/var/lib/example/services/example.sync.env", "/etc/systemd/system/multi-user.target.wants/example.sync.service"],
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
    let present = Observation { files: bytes(&files), services: status.map(|state| (stated.id.clone(), state)).into_iter().collect(), offline: absent.offline.clone(), ..Observation::default() };
    let wanted = slice::from_ref(&stated);
    assert_eq!(changes(manager, wanted, &absent)?, [change(stated.id.clone(), Action::Install(files))]);
    assert_eq!(changes(manager, wanted, &present)?, [change(stated.id.clone(), Action::Unchanged)]);
    assert_eq!(changes(manager, &[], &present)?, [removal("sync", stated.id.scope, removed)]);
    Ok(())
}

#[rstest]
#[case::launchd(Manager::Launchd, &[])]
#[case::systemd(Manager::Systemd, &["/home/dev/.config/systemd/user/default.target.wants/example.sync.service"])]
fn withdrawal_stops_a_loaded_service_even_after_its_files_disappear(#[case] manager: Manager, #[case] links: &[&str]) -> Result<(), NEVec<ServiceError>> {
    let observed = Observation { files: BTreeMap::new(), ..installed(manager, &[&sync()])? };
    assert_eq!(changes(manager, &[], &observed)?, [removal("sync", Scope::User, links)]);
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
#[case::units_and_variables_with_their_link(
    Manager::Systemd,
    &[
        "/home/dev/.config/systemd/user/example.old.service",
        "/home/dev/.example/services/example.old.env",
        "/home/dev/.config/systemd/user/example.notes.txt",
        "/home/dev/.config/systemd/user/example.web.api.service",
        "/etc/systemd/system/example.old.env",
    ],
    &["/home/dev/.config/systemd/user/example.old.service", "/home/dev/.example/services/example.old.env", "/home/dev/.config/systemd/user/default.target.wants/example.old.service"]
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
#[case::launchd(Manager::Launchd, "/Users/dev/Library/LaunchAgents/example.export.plist")]
#[case::systemd(Manager::Systemd, "/home/dev/.config/systemd/user/example.export.timer")]
fn a_timer_reserves_its_name_only_in_its_own_scope(#[case] manager: Manager, #[case] timer: PathBuf) -> Result<(), NEVec<ServiceError>> {
    let scheduled = ScheduledService {
        id: id("export", Scope::User),
        schedule: Schedule::Interval(Duration::from_hours(1)),
        program: "/opt/export".to_owned(),
        arguments: Vec::new(),
        environment: BTreeMap::from([("REGION".to_owned(), "west".to_owned())]),
        working_directory: None,
        background: true,
    };
    let native = supervisor(manager);
    let files = bytes(&native.schedule_files(&scheduled)?);
    let observed = Observation { files, services: BTreeMap::from([(scheduled.id.clone(), shown(ProcessState::Exited { code: 0 }))]), ..Observation::default() };
    let job = |scope| service("export", scope, &["/opt/daemon"]);
    let system = job(Scope::System);
    assert_eq!(changes(manager, &[job(Scope::User)], &observed)?, [change(scheduled.id, Action::Overridden(nev![timer]))]);
    assert_eq!(changes(manager, slice::from_ref(&system), &observed)?, [change(system.id.clone(), Action::Start(native.files(&system)?))]);
    assert_eq!(changes(manager, &[], &observed)?, []);
    Ok(())
}

// --- [OVERRIDES]

#[test]
fn an_offline_manager_preserves_a_mask_on_install_and_removal() -> Result<(), NEVec<ServiceError>> {
    let unit = PathBuf::from("/home/dev/.config/systemd/user/example.sync.service");
    let observed = Observation { files: BTreeMap::from([(unit.clone(), Vec::new())]), offline: BTreeSet::from([Scope::User]), ..Observation::default() };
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
        files: bytes(&files).into_iter().chain(held(&["/home/dev/.config/systemd/user/example.sync.service"])).collect(),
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
    let user = removal("sync", Scope::User, &["/home/dev/.config/systemd/user/example.sync.service", "/home/dev/.config/systemd/user/default.target.wants/example.sync.service"]);
    assert_eq!(stages(&retired), [vec![&mask, &vendor, &user, &operator], vec![&restart]]);
    Ok(())
}

// --- [CONVERGENCE]

#[rstest]
#[case::unloaded_agent(Manager::Launchd, sync(), Action::Start, shown(ProcessState::NotLoaded))]
#[case::signalled_agent_after_an_edit(
    Manager::Launchd, sync(), Action::Restart, shown(ProcessState::Signalled { signal: const { NonZero::new(9).unwrap() } }), "/Users/dev/Library/LaunchAgents/example.sync.plist"
)]
#[case::manual_agent_after_an_edit(Manager::Launchd, manual(), Action::Install, _, "/Users/dev/.example/services/example.sync.plist")]
#[case::edited_variables(Manager::Systemd, sync(), Action::Restart, shown(RUNNING), VARIABLES)]
#[case::failed_unit(Manager::Systemd, sync(), Action::Start, active(ProcessState::Exited { code: 1 }, ActiveState::Failed, true))]
#[case::finished_unit_without_restart(
    Manager::Systemd, Service { restart: Restart::Never, ..sync() }, |_| Action::Unchanged, active(ProcessState::Exited { code: 0 }, ActiveState::Inactive, true)
)]
#[case::running_but_disabled(Manager::Systemd, sync(), Action::Start, active(RUNNING, ActiveState::Active, false))]
#[case::disabled_and_edited(Manager::Systemd, sync(), Action::Restart, active(RUNNING, ActiveState::Active, false), VARIABLES)]
#[case::stale_link_on_a_manual_unit(Manager::Systemd, manual(), Action::Install, active(RUNNING, ActiveState::Active, true))]
#[case::stale_link_and_edited_variables(Manager::Systemd, manual(), Action::Restart, active(RUNNING, ActiveState::Active, true), VARIABLES)]
fn a_service_converges_from_its_files_and_running_state(
    #[case] manager: Manager,
    #[case] stated: Service,
    #[case] want: fn(BTreeMap<PathBuf, File>) -> Action,
    #[case(opt)] status: Option<ServiceStatus>,
    #[case(opt)] edited: Option<&str>,
) -> Result<(), NEVec<ServiceError>> {
    let files = supervisor(manager).files(&stated)?;
    let observed = Observation {
        files: bytes(&files).into_iter().chain(held(edited.as_slice())).collect(),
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
    let old = removal("old", Scope::User, &["/home/dev/.config/systemd/user/example.old.service", "/home/dev/.config/systemd/user/default.target.wants/example.old.service"]);
    assert_eq!(stages(&plan), [vec![&old], vec![&start(&db)?, &start(&web)?], vec![&start(&api)?], vec![&start(&cache)?]]);
    Ok(())
}

// --- [REFUSALS]

#[test]
fn the_user_manager_limit_allows_equality_and_leaves_system_units_unrestricted() {
    let limited = |name, scope, files| Service { limits: Limits { open_files: NonZero::new(files), ..Limits::default() }, ..service(name, scope, &["/opt/run"]) };
    let wanted = [limited("net", Scope::User, 524_289), limited("sync", Scope::User, 600_000), limited("watch", Scope::User, 524_288), limited("log", Scope::System, 1_048_576)];
    let observed = Observation { open_file_limit: Some(524_288), ..Observation::default() };
    assert_unsupported(Manager::Systemd, &wanted, &observed, &[("example.net", Field::OpenFiles, "524289"), (SYNC, Field::OpenFiles, "600000")]);
}

#[test]
fn launchd_reports_every_unsupported_setting_for_the_service() {
    let stated = Service {
        working_directory: Some(PathBuf::from("/Users/dev/Documents/sync")),
        limits: Limits { memory: NonZero::new(1 << 20), cpus: NonZero::new(2), open_files: NonZero::new(4096) },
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

#[rstest]
#[case::name_extending_a_guarded_one(Manager::Launchd, "/Users/dev/Documentsync")]
#[case::documents_of_a_linux_host(Manager::Systemd, "/home/dev/Documents/sync")]
fn a_working_directory_outside_the_managers_restrictions_is_installed(#[case] manager: Manager, #[case] folder: &str) -> Result<(), NEVec<ServiceError>> {
    let stated = Service { working_directory: Some(PathBuf::from(folder)), ..sync() };
    let files = supervisor(manager).files(&stated)?;
    assert_eq!(changes(manager, slice::from_ref(&stated), &Observation::default())?, [change(stated.id, Action::Start(files))]);
    Ok(())
}
