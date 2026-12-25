use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::nev;
use proptest::array::uniform2;
use proptest::prelude::{Strategy, TestCaseError, any};
use proptest::sample::select;
use proptest::{option, prop_assert, prop_assert_eq, property_test};
use rstest::rstest;
use zirbana_machine::files::Entry;
use zirbana_service_manager::plan::{Action, Plan};
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Logs, Restart, Scope, Signal, Start, Stop};
use zirbana_service_manager::{ActiveState, Field, FileKind, Manager, Observation, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus, Timing};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{HOURLY, PREFIX, first, home, service, services, sync};

// --- [FIXTURES] ------------------------------------------------------------------------

const NAMES: [&str; 10] = ["example.api", "example.db", "example.web-2", "example.web", "example.web.api", "example.web.", "example.2web", "example.Web", "example.web_2", "examples.web"];

const OWNED: [(&str, &[&str]); 3] = [(PREFIX, &["example.api", "example.db", "example.web-2", "example.web"]), ("example.web.", &["example.web.api"]), ("example.web", &["example.web"])];

const UNRELATED: [&str; 3] = ["/Users/dev/.example/services/example.web.env", "/home/dev/.config/systemd/user/example.web.txt", "/etc/systemd/system/example.web.env"];

const SOURCE: &str = "/src/run";

const PERIOD: Duration = Duration::from_secs(90);

const SCHEDULE: Schedule = Schedule { timing: Timing::Interval(HOURLY), within: PERIOD };

const TRAITS: usize = 8;

const GLOBAL: &str = "/usr/lib/systemd/system/service.d/10-all.conf";

const UNIT: &str = "/home/dev/.config/systemd/user/example.sync.service";

const VARIABLES: &str = "/home/dev/.example/services/example.sync.env";

fn supervisor(manager: Manager) -> ServiceManager { services(manager, Path::new(home(manager))) }

fn running() -> ServiceStatus { ServiceStatus { process: ProcessState::Running { pid: NonZero::<u32>::MAX }, ..ServiceStatus::default() } }

fn seen(active: ActiveState, enabled: bool) -> ServiceStatus { ServiceStatus { active: Some(active), enabled: Some(enabled), ..running() } }

fn confined() -> Service {
    Service {
        limits: Limits { memory: NonZero::new(1 << 20), cpus: NonZero::new(2), files: NonZero::new(4_096) },
        after: BTreeSet::from(["postgresql".to_owned()]),
        attempts: Attempts::Count(NonZero::<u32>::MIN),
        readiness: Some(Readiness::Notify { within: PERIOD }),
        stop: Stop { signal: Some(Signal::Hup), within: PERIOD },
        ..sync()
    }
}

fn opening(scope: Scope, files: u32) -> Service { Service { limits: Limits { files: NonZero::new(files), ..Limits::default() }, ..service("sync", scope, &["/opt/sync"]) } }

fn reading(variables: &[(&str, &str)]) -> Service { Service { environment: variables.iter().map(|&(name, value)| (name.to_owned(), value.to_owned())).collect(), ..sync() } }

// --- [SCENES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Running,
    Disabled,
    Outdated,
    Unwritten,
    Stopped,
    Failed,
    Finished,
}

#[derive(Debug)]
struct Unit {
    files: BTreeMap<PathBuf, Entry>,
    copy: Option<PathBuf>,
    found: Found,
}

#[derive(Debug, Clone)]
struct Drawn {
    name: &'static str,
    wanted: Option<Scope>,
    traits: [bool; TRAITS],
    held: [Option<(usize, Found)>; 2],
    after: [bool; NAMES.len()],
}

#[derive(Debug, Clone)]
struct Scene {
    manager: Manager,
    owner: (&'static str, &'static [&'static str]),
    offline: Option<Scope>,
    drawn: [Drawn; NAMES.len()],
}

fn scene() -> impl Strategy<Value = Scene> {
    let names = NAMES.map(|name| {
        let found = select(vec![Found::Running, Found::Disabled, Found::Outdated, Found::Unwritten, Found::Stopped, Found::Failed, Found::Finished]);
        let parts = (option::weighted(0.7, select(Scope::ALL.to_vec())), any::<[bool; TRAITS]>(), uniform2(option::of((0..2 * TRAITS, found))), any::<[bool; NAMES.len()]>());
        parts.prop_map(move |(wanted, traits, held, after)| Drawn { name, wanted, traits, held, after })
    });
    let parts = (select(vec![Manager::Launchd, Manager::Systemd]), select(OWNED.to_vec()), option::weighted(0.2, select(Scope::ALL.to_vec())), names.prop_shuffle());
    parts.prop_map(|(manager, owner, offline, drawn)| Scene { manager, owner, offline: offline.filter(|_| manager == Manager::Systemd), drawn })
}

impl Scene {
    fn wanted(&self, drawn: &Drawn) -> Option<Scope> { drawn.wanted.filter(|_| self.owner.1.contains(&drawn.name)) }

    fn stated(&self, position: usize, drawn: &Drawn, scope: Scope, flipped: usize) -> Service {
        let mut traits = drawn.traits;
        traits.iter_mut().skip(flipped).take(1).for_each(|is_stated| *is_stated = !*is_stated);
        let [is_manual, is_scheduled, has_variable, has_limits, is_uploaded, is_renamed, is_checked, has_runner] = traits;
        let earlier = iter::zip(self.drawn.iter().take(position), drawn.after).filter(|(other, is_awaited)| *is_awaited && self.manager == Manager::Systemd && self.wanted(other).is_some());
        let runner = has_runner.then(|| "/opt/ready".to_owned()).into_iter().collect();
        Service {
            id: ServiceId::new(drawn.name.to_owned(), scope),
            program: if is_renamed { "/opt/relay" } else { "/opt/run" }.to_owned(),
            upload: is_uploaded.then(|| SOURCE.into()),
            environment: has_variable.then(|| ("REGION".to_owned(), "west".to_owned())).into_iter().collect(),
            logs: (has_limits && self.manager == Manager::Launchd).then(Logs::default),
            after: earlier.map(|(other, _)| other.name.to_owned()).collect(),
            start: if is_manual { Start::Manual } else { Start::Login },
            schedule: is_scheduled.then_some(SCHEDULE),
            readiness: (is_checked && !is_scheduled).then_some(Readiness::Check { check: Check::Tcp(NonZero::<u16>::MAX), within: PERIOD, runner }),
            ..sync()
        }
    }

    fn planned(&self) -> Result<(ServiceManager, Vec<Service>, BTreeMap<ServiceId, Unit>, Plan), ServiceError> {
        let (services, is_systemd) = (supervisor(self.manager), self.manager == Manager::Systemd);
        let positions = || self.drawn.iter().enumerate();
        let units = positions().flat_map(|(position, drawn)| iter::zip(Scope::ALL, drawn.held).filter_map(move |(scope, unit)| Some((position, drawn, scope, unit?))));
        let units = units.filter(|(_, _, scope, (_, found))| *found != Found::Unwritten || self.offline != Some(*scope)).map(|(position, drawn, scope, (flipped, found))| {
            let stated = self.stated(position, drawn, scope, flipped);
            let (files, copy) = if found == Found::Unwritten { (BTreeMap::new(), None) } else { (services.files(&stated)?, copied(&services, &stated)) };
            Ok((stated.id, Unit { files, copy, found }))
        });
        let held = units.collect::<Result<BTreeMap<_, _>, ServiceError>>()?;
        let ended = |code, active, finished| ServiceStatus { process: ProcessState::Ended(ExitStatus::Exited(code)), active: is_systemd.then_some(active), finished, ..ServiceStatus::default() };
        let status = |found| match found {
            Found::Stopped => is_systemd.then(|| ended(0, ActiveState::Inactive, false)),
            Found::Failed => Some(ended(1, ActiveState::Failed, false)),
            Found::Finished => Some(ended(0, ActiveState::Inactive, true)),
            Found::Disabled => Some(ServiceStatus { enabled: Some(false), ..running() }),
            Found::Running | Found::Outdated | Found::Unwritten => Some(running()),
        };
        let copies = held.values().filter_map(|unit| Some((unit.copy.clone()?, [u8::from(unit.found == Found::Outdated); 32])));
        let observed = Observation {
            files: held.values().flat_map(|unit| unit.files.clone()).chain(UNRELATED.map(|path| (path.into(), Entry::File(Vec::new())))).collect(),
            services: held.iter().filter(|(id, _)| self.offline != Some(id.scope)).filter_map(|(id, unit)| Some((id.clone(), status(unit.found)?))).collect(),
            digests: copies.chain([(SOURCE.into(), [0; 32])]).collect(),
            offline: self.offline.into_iter().collect(),
            ..Observation::default()
        };
        let wanted = positions().filter_map(|(position, drawn)| Some(self.stated(position, drawn, self.wanted(drawn)?, TRAITS))).collect_vec();
        let plan = services.plan(self.owner.0, &wanted, &observed).map_err(first)?;
        Ok((services, wanted, held, plan))
    }
}

fn copied(services: &ServiceManager, Service { id, program, upload, .. }: &Service) -> Option<PathBuf> {
    upload.as_ref()?;
    Some(services.folders(id.scope).programs.join(&id.name).join(Path::new(program).file_name()?))
}

fn read(files: &BTreeMap<PathBuf, Entry>) -> BTreeMap<&PathBuf, &Entry> { files.iter().filter(|(path, entry)| matches!(entry, Entry::File(_)) && FileKind::of(path) != Some(FileKind::Logs)).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CHANGES]

#[property_test]
fn each_service_gets_the_change_its_state_calls_for_and_other_owners_get_none(#[strategy = scene()] scene: Scene) {
    let (services, wanted, held, plan) = scene.planned()?;
    let is_wanted = |id: &ServiceId| wanted.iter().any(|service| service.id == *id);
    let retired = held.iter().filter(|(id, _)| scene.owner.1.contains(&id.name.as_str()) && !is_wanted(id)).map(|(id, unit)| (id, Action::Remove(unit.files.keys().cloned().collect())));
    let removed = plan.stages().flatten().filter(|change| !is_wanted(&change.service)).map(|change| (&change.service, change.action.clone()));
    prop_assert_eq!(removed.collect::<BTreeMap<_, _>>(), retired.collect::<BTreeMap<_, _>>());

    let absent = Unit { files: BTreeMap::new(), copy: None, found: Found::Stopped };
    for service in &wanted {
        let (unit, files, copy) = (held.get(&service.id).unwrap_or(&absent), services.files(service)?, copied(&services, service));
        let (is_manual, is_offline, is_systemd) = (service.start == Start::Manual, scene.offline == Some(service.id.scope), scene.manager == Manager::Systemd);
        let is_waiting = is_manual || service.schedule.is_some();
        let is_ended = unit.found == Found::Stopped || (is_systemd && (unit.found == Found::Failed || (unit.found == Found::Finished && is_waiting)));
        let is_loaded = !is_offline && !is_ended;
        let is_sent = copy.is_some() && (unit.copy != copy || unit.found == Found::Outdated);
        let is_current = !is_sent && read(&unit.files) == read(&files);
        let is_settled = !is_sent && unit.files == files && (is_manual || is_offline || (is_loaded && unit.found != Found::Disabled));

        let changes = plan.stages().flatten().filter(|change| change.service == service.id).collect_vec();
        let last = changes.iter().copied().exactly_one().map_err(|changes| TestCaseError::fail(format!("{} has {} changes", service.id, changes.len())))?;
        let (is_due, written) = match &last.action {
            Action::Unchanged => (is_settled, None),
            Action::Start(written) => (!is_settled && !is_manual && !is_offline, Some(written)),
            Action::Restart(written) => (is_loaded && !is_current, Some(written)),
            Action::Install(written) => (!is_settled && (is_manual || is_offline), Some(written)),
            Action::Remove(_) | Action::Overridden(_) => (false, None),
        };
        prop_assert!(is_due && written.is_none_or(|written| *written == files), "{:?} for {:?}", changes, unit);

        let is_stopped = !last.removed.is_empty() || matches!(last.action, Action::Restart(_));
        prop_assert!(!is_loaded || is_stopped != is_current, "a process ends for what it reads alone: {:?} for {:?}", changes, unit);
        let folder = services.folders(service.id.scope).programs.join(&service.id.name);
        prop_assert_eq!(last.removed.contains(&folder), unit.copy.is_some() && unit.copy != copy, "a program leaves with its last reader: {:?} for {:?}", changes, unit);
        prop_assert_eq!(&last.upload, &copy.filter(|_| is_sent).zip(service.upload.clone()));
        let is_inside = files.values().any(|entry| matches!(entry, Entry::File(text) if text.windows(14).any(|part| part == b"ExecStartPost=")));
        let is_left = !is_inside && matches!(last.action, Action::Start(_) | Action::Restart(_));
        prop_assert_eq!(last.readiness.as_deref(), service.readiness.as_ref().filter(|_| is_left), "the unit or the manager awaits it: {:?}", last);
    }
}

#[property_test]
fn a_service_starts_right_after_its_dependencies_and_the_one_it_replaces(#[strategy = scene()] scene: Scene) {
    let (_, wanted, _, plan) = scene.planned()?;
    let stages = plan.stages().map(Itertools::collect_vec).collect_vec();
    let stage = |name: &str| stages.iter().position(|changes| changes.iter().any(|change| change.service.name == name));
    let earliest = usize::from(stages.iter().flatten().any(|change| wanted.iter().all(|service| service.id.name != change.service.name)));
    for service in &wanted {
        let dependencies = service.after.iter().filter_map(|name| stage(name));
        prop_assert_eq!(stage(&service.id.name), Some(dependencies.max().map_or(earliest, |last| last + 1)), "{} in {:?}", service.id, stages);
    }
    for changes in &stages {
        prop_assert!(changes.iter().map(|change| &change.service.name).dedup().all_unique(), "{:?}", changes);
    }
}

// --- [OWNERSHIP]

#[test]
fn an_owner_declares_and_recovers_the_names_of_its_prefix_alone() -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let wanted = iter::chain(NAMES, ["../../etc/web"]).map(|name| Service { id: ServiceId::new(name.to_owned(), Scope::User), ..sync() }).collect_vec();
    let journals = NAMES.map(|name| (services.user.state.join(format!("{name}.journal")), Entry::File(Vec::new())));
    let interrupted = Observation { files: journals.into(), ..Observation::default() };
    for (prefix, owned) in iter::chain(OWNED, [("../../etc/web", &[][..])]) {
        let refusals = services.plan(prefix, &wanted, &Observation::default()).err().into_iter().flatten();
        let refused = refusals.filter_map(|refusal| if let ServiceError::Unowned { service, .. } = refusal { Some(service) } else { None }).collect::<BTreeSet<_>>();
        let declared = wanted.iter().map(|service| service.id.name.as_str()).filter(|name| !refused.contains(*name)).collect::<BTreeSet<_>>();
        let plan = services.plan(prefix, &[], &interrupted).map_err(first)?;
        let recovered = plan.interrupted().map(|service| service.name.as_str()).collect::<BTreeSet<_>>();
        let owned = owned.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!((&declared, &recovered), (&owned, &owned), "`{prefix}`");
    }
    Ok(())
}

#[rstest]
#[case::drop_in("/run/systemd/system/example.web.service.d/30-incident.conf", |file| ServiceStatus { drop_ins: vec![GLOBAL.into(), file], ..running() })]
#[case::drop_in_of_its_timer("/etc/systemd/system/example.web.timer.d/10-operator.conf", |file| ServiceStatus { drop_ins: vec![file], ..running() })]
#[case::unit_of_a_package("/usr/lib/systemd/system/example.web.service", |file| ServiceStatus { fragment: Some(file), ..running() })]
#[case::mask("/etc/systemd/system/example.web.service", |_| ServiceStatus { masked: true, ..running() })]
#[case::mask_its_manager_has_not_read("/etc/systemd/system/example.web.service", |_| ServiceStatus::default())]
#[case::mask_of_its_timer("/etc/systemd/system/example.web.timer", |_| ServiceStatus::default())]
fn a_unit_another_file_overrides_is_left_alone_beside_the_others(#[case] path: &str, #[case] reported: fn(PathBuf) -> ServiceStatus) -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let [web, former, api] = [("web", Scope::System), ("web", Scope::User), ("api", Scope::User)].map(|(name, scope)| service(name, scope, &["/opt/run"]));
    let (path, copy, files) = (PathBuf::from(path), services.files(&former)?, services.files(&api)?);
    let status = reported(path.clone());
    let mask = (status == ServiceStatus::default()).then(|| (path.clone(), Entry::Link("/dev/null".into())));
    let global = ServiceStatus { drop_ins: vec![GLOBAL.into()], needs_reload: true, ..running() };
    let observed = Observation {
        files: copy.clone().into_iter().chain(files.clone()).chain(mask).collect(),
        services: BTreeMap::from([(web.id.clone(), status), (api.id.clone(), global)]),
        ..Observation::default()
    };
    let planned = |wanted: &[Service]| {
        let plan = services.plan(PREFIX, wanted, &observed).map_err(first)?;
        Ok::<_, ServiceError>(plan.stages().flatten().map(|change| (change.service.clone(), change.action.clone())).collect_vec())
    };
    let left = (web.id.clone(), Action::Overridden(nev![path]));
    let restarted = (api.id.clone(), Action::Restart(files));
    assert_eq!(planned(&[web, api.clone()])?, [restarted.clone(), left.clone()], "what the overridden unit would replace stays");
    assert_eq!(planned(&[api])?, [(former.id, Action::Remove(copy.into_keys().collect())), left, restarted]);
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::confined_by_launchd(Manager::Launchd, confined(), &[Field::After, Field::Attempts, Field::Cpus, Field::Memory, Field::Readiness, Field::StopSignal])]
#[case::confined_by_systemd(Manager::Systemd, confined(), &[])]
#[case::dependency_nobody_states(Manager::Systemd, Service { after: BTreeSet::from(["example.absent".to_owned()]), ..sync() }, &[Field::After])]
#[case::folder_macos_guards(Manager::Launchd, Service { working_directory: Some("/Users/dev/Documents/sync".into()), ..sync() }, &[Field::WorkingDirectory])]
#[case::folder_beside_a_guarded_one(Manager::Launchd, Service { working_directory: Some("/Users/dev/Documentsync".into()), ..sync() }, &[])]
#[case::log_limits_of_the_journal(Manager::Systemd, Service { logs: Some(Logs::default()), ..sync() }, &[Field::Logs])]
#[case::login_of_a_user_service(Manager::Launchd, Service { user: Some("backup".to_owned()), ..sync() }, &[Field::User])]
#[case::open_files_at_the_limit(Manager::Systemd, opening(Scope::User, 524_288), &[])]
#[case::open_files_past_the_limit(Manager::Systemd, opening(Scope::User, 524_289), &[Field::OpenFiles])]
#[case::open_files_of_the_system(Manager::Systemd, opening(Scope::System, 524_289), &[])]
#[case::open_files_of_a_whole_mac(Manager::Launchd, opening(Scope::System, 4_096), &[Field::OpenFiles])]
#[case::variables_no_program_can_read(Manager::Launchd, reading(&[("", "a"), ("1ST", "b"), ("LOG-LEVEL", "c"), ("REGION", "we\0st"), ("_ZONE2", "d")]), &[Field::Environment; 4])]
#[case::supervision_of_a_timer(
    Manager::Systemd, Service { schedule: Some(SCHEDULE), restart: Restart::Always, ..confined() }, &[Field::Attempts, Field::Readiness, Field::Restart]
)]
fn every_setting_its_manager_cannot_keep_is_refused_at_once(#[case] manager: Manager, #[case] stated: Service, #[case] want: &[Field]) {
    let observed = Observation { open_file_limit: Some(524_288), ..Observation::default() };
    let planned = supervisor(manager).plan(PREFIX, slice::from_ref(&stated), &observed);
    let refused = planned.as_ref().err().into_iter().flatten().map(|refusal| match refusal {
        ServiceError::Unsupported { manager: by, field, .. } if *by == manager => Some(field.to_string()),
        _ => None,
    });
    assert_eq!(refused.sorted().collect::<Option<Vec<_>>>(), Some(want.iter().map(ToString::to_string).collect()), "{planned:?}");
}

#[test]
fn services_in_a_circle_and_names_given_twice_are_refused() {
    let refused = |wanted: &[Service]| supervisor(Manager::Systemd).plan(PREFIX, wanted, &Observation::default()).err().map_or_default(Vec::from);
    let circle = [("api", "db"), ("db", "api"), ("web", "api"), ("own", "own")];
    let circle = circle.map(|(name, before)| Service { after: BTreeSet::from([format!("{PREFIX}{before}")]), ..service(name, Scope::User, &["/opt/run"]) });
    assert_matches!(refused(&circle).as_slice(), [ServiceError::DependencyCycle { services }] if *services == ["example.api", "example.db", "example.own"]);
    let twice = Scope::ALL.map(|scope| service("web", scope, &["/opt/run"]));
    assert_matches!(refused(&twice).as_slice(), [ServiceError::Duplicate { service }] if service == "example.web");
}

#[rstest]
#[case::as_declared(&[], seen(ActiveState::Active, true), &[])]
#[case::edited_setting(&[(UNIT, "Restart=on-failure", "Restart=always")], seen(ActiveState::Active, true), &["Restart"])]
#[case::added_setting(&[(UNIT, "[Service]", "[Service]\nMemoryMax=1024")], seen(ActiveState::Active, true), &["MemoryMax"])]
#[case::edited_variable(&[(VARIABLES, "PATH=", "PATH=/opt:")], seen(ActiveState::Active, true), &["variable PATH"])]
#[case::stopped(&[], ServiceStatus { process: ProcessState::Ended(ExitStatus::Exited(1)), ..seen(ActiveState::Failed, true) }, &["process"])]
#[case::disabled(&[], seen(ActiveState::Active, false), &["enablement"])]
#[case::changed_since_it_was_loaded(&[], ServiceStatus { needs_reload: true, ..seen(ActiveState::Active, true) }, &["loaded unit"])]
fn a_comparison_names_what_differs_from_the_declaration(#[case] edits: &[(&str, &str, &str)], #[case] status: ServiceStatus, #[case] want: &[&str]) -> Result<(), ServiceError> {
    let (native, stated) = (supervisor(Manager::Systemd), sync());
    let mut files = native.files(&stated)?;
    for (path, from, to) in edits {
        if let Some(Entry::File(bytes)) = files.get_mut(Path::new(path)) {
            *bytes = String::from_utf8_lossy(bytes).replacen(from, to, 1).into_bytes();
        }
    }
    let observed = Observation { files, services: BTreeMap::from([(stated.id.clone(), status)]), digests: BTreeMap::from([("/opt/sync/sync".into(), [7; 32])]), ..Observation::default() };
    let compared = native.compare(&stated, &observed)?;
    assert_eq!(compared.differences.iter().map(ToString::to_string).collect_vec(), want);
    assert_eq!((compared.is_installed, compared.program), (true, Some([7; 32])));
    Ok(())
}
