use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Itertools, iproduct};
use nonempty_collections::nev;
use proptest::collection::vec;
use proptest::prelude::{ProptestConfig, Strategy, any};
use proptest::sample::select;
use proptest::{option, prop_assert, prop_assert_eq, property_test};
use rstest::rstest;
use zirbana_machine::files::Entry;
use zirbana_service_manager::plan::{Action, Change, Plan};
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Logs, Scope, Signal, Start, Stop};
use zirbana_service_manager::{ActiveState, Field, FileKind, Manager, Observation, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{PREFIX, first, home, service, services, sync};

// --- [FIXTURES] ------------------------------------------------------------------------

const CASES: u32 = 128;

const NAMES: [&str; 10] = ["example.api", "example.db", "example.web-2", "example.web", "example.web.api", "example.web.", "example.2web", "example.Web", "example.web_2", "examples.web"];

const OWNED: [(&str, &[&str]); 3] = [(PREFIX, &["example.api", "example.db", "example.web-2", "example.web"]), ("example.web.", &["example.web.api"]), ("example.web", &["example.web"])];

const UNRELATED: [&str; 4] =
    ["/Users/dev/Downloads/example.web.plist", "/Users/dev/.example/services/example.web.env", "/home/dev/.config/systemd/user/example.web.txt", "/etc/systemd/system/example.web.env"];

const SOURCES: [(&str, [u8; 32]); 2] = [("/src/first", [0x5A; 32]), ("/src/second", [0xB7; 32])];

const PROGRAM: &str = "run";

const PERIOD: Duration = Duration::from_secs(90);

const GLOBAL: &str = "/usr/lib/systemd/system/service.d/10-all.conf";

fn supervisor(manager: Manager) -> ServiceManager { services(manager, Path::new(home(manager))) }

fn running() -> ServiceStatus { ServiceStatus { process: ProcessState::Running { pid: NonZero::<u32>::MAX }, ..ServiceStatus::default() } }

fn check(runner: &[&str]) -> Readiness { Readiness::Check { check: Check::Tcp(NonZero::<u16>::MAX), within: Duration::from_secs(30), runner: runner.iter().map(|word| (*word).to_owned()).collect() } }

fn confined() -> Service {
    Service {
        limits: Limits { memory: NonZero::new(1 << 20), cpus: NonZero::new(2), files: NonZero::new(4_096) },
        after: BTreeSet::from(["example.net".to_owned()]),
        attempts: Attempts::Count(NonZero::<u32>::MIN),
        readiness: Some(Readiness::Notify { within: Duration::from_secs(1) }),
        stop: Stop { signal: Some(Signal::Hup), within: Duration::from_secs(1) },
        ..sync()
    }
}

fn opening(scope: Scope, files: u32) -> Service { Service { limits: Limits { files: NonZero::new(files), ..Limits::default() }, ..service("sync", scope, &["/opt/sync"]) } }

// --- [HOSTS]

struct Layout {
    services: ServiceManager,
    owners: BTreeMap<PathBuf, ServiceId>,
}

impl Layout {
    fn of(manager: Manager) -> Result<Self, ServiceError> {
        let services = supervisor(manager);
        let forms = iproduct!(NAMES, Scope::ALL, [(Start::Login, None), (Start::Login, Some(PERIOD)), (Start::Manual, None)]).map(|(name, scope, (start, every))| {
            let id = ServiceId::new(name.to_owned(), scope);
            let form = Service { id: id.clone(), start, schedule: every.map(Schedule::Interval), logs: Some(Logs::default()), ..sync() };
            Ok(services.files(&form)?.into_keys().chain([copy(&services, &id)]).map(|path| (path, id.clone())).collect_vec())
        });
        Ok(Self { owners: forms.flatten_ok().collect::<Result<_, ServiceError>>()?, services })
    }

    fn installation(&self, service: &Service) -> Result<Change, ServiceError> {
        let upload = service.upload.clone().map(|source| (copy(&self.services, &service.id), source));
        Ok(Change { service: service.id.clone(), action: Action::Start(self.services.files(service)?), upload, readiness: None })
    }

    fn goal(&self, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> { Ok(Host::default().changed(self, &self.installation(service)?).files) }
}

fn copy(services: &ServiceManager, ServiceId { name, scope }: &ServiceId) -> PathBuf { services.folders(*scope).programs.join(name).join(PROGRAM) }

fn read(mut files: BTreeMap<PathBuf, Entry>) -> BTreeMap<PathBuf, Entry> {
    files.retain(|path, entry| matches!(entry, Entry::File(_)) && FileKind::of(path) != Some(FileKind::Logs));
    files
}

fn is_scheduled(files: &BTreeMap<PathBuf, Entry>) -> bool { files.keys().any(|path| FileKind::of(path) == Some(FileKind::Timer)) }

#[derive(Debug, Clone, PartialEq, Eq)]
struct Process {
    read: BTreeMap<PathBuf, Entry>,
    is_disabled: bool,
    is_former: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Running,
    Stopped,
    Disabled,
    Outdated,
    Uncopied,
    Unwritten,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Host {
    files: BTreeMap<PathBuf, Entry>,
    processes: BTreeMap<ServiceId, Process>,
}

impl Host {
    fn installed(&self, layout: &Layout, id: &ServiceId) -> BTreeMap<PathBuf, Entry> {
        self.files.iter().filter(|(path, _)| layout.owners.get(*path) == Some(id)).map(|(path, entry)| (path.clone(), entry.clone())).collect()
    }

    fn without(mut self, layout: &Layout, is_left_out: impl Fn(&ServiceId) -> bool) -> Self {
        self.files.retain(|path, _| layout.owners.get(path).is_none_or(|id| !is_left_out(id)));
        self.processes.retain(|id, _| !is_left_out(id));
        self
    }

    fn found(mut self, layout: &Layout, id: &ServiceId, found: Found) -> Self {
        let is_systemd = layout.services.manager == Manager::Systemd;
        self.files.retain(|path, entry| {
            layout.owners.get(path) != Some(id)
                || match found {
                    Found::Running | Found::Stopped | Found::Outdated => true,
                    Found::Disabled => matches!(entry, Entry::File(_)),
                    Found::Uncopied => !path.ends_with(PROGRAM),
                    Found::Unwritten => false,
                }
        });
        self.processes.retain(|held, _| held != id || found != Found::Stopped);
        if let Some(process) = self.processes.get_mut(id) {
            process.is_former = true;
            process.is_disabled = !is_systemd && found == Found::Disabled;
            process.read.values_mut().filter(|_| is_systemd && found == Found::Outdated).for_each(|entry| *entry = Entry::File(b"<former>".to_vec()));
        }
        self
    }

    fn changed(mut self, layout: &Layout, Change { service, action, upload, .. }: &Change) -> Self {
        let (former, held) = (self.processes.get(service).cloned(), self.installed(layout, service));
        let files = match action {
            Action::Unchanged | Action::Overridden(_) => return self,
            Action::Remove(paths) => {
                self.files.retain(|path, _| !paths.contains(path) && *path != copy(&layout.services, service));
                self.processes.remove(service);
                return self;
            }
            Action::Start(files) | Action::Restart(files) | Action::Install(files) => files,
        };
        let uploaded = upload.iter().filter_map(|(copy, source)| Some((copy.clone(), Entry::File(SOURCES.iter().find(|(path, _)| Path::new(path) == source)?.1.to_vec()))));
        let mut host = self.without(layout, |id| id == service);
        host.files.extend(files.clone().into_iter().chain(uploaded));
        let installed = host.installed(layout, service);
        let process = match (action, former) {
            (Action::Start(_), Some(former)) => Some(Process { is_disabled: false, ..former }),
            (Action::Restart(_), Some(former)) if !held.is_empty() && is_scheduled(&held) != is_scheduled(&installed) => Some(former),
            (Action::Start(_) | Action::Restart(_), _) => Some(Process { read: read(installed), is_disabled: false, is_former: false }),
            (_, former) => former,
        };
        host.processes.extend(process.map(|process| (service.clone(), process)));
        host
    }

    fn observed(&self, layout: &Layout, offline: Option<Scope>) -> Observation {
        let reported = |id: &ServiceId| {
            let (installed, process, unit) = (self.installed(layout, id), self.processes.get(id), layout.services.unit_path(id, Start::Login));
            match (layout.services.manager, process) {
                (Manager::Systemd, None) => installed.contains_key(&unit).then(|| ServiceStatus { active: Some(ActiveState::Inactive), ..ServiceStatus::default() }),
                (Manager::Systemd, Some(process)) => Some(ServiceStatus {
                    process: if is_scheduled(&process.read) { ProcessState::NotLoaded } else { running().process },
                    active: Some(ActiveState::Active),
                    enabled: Some(installed.values().any(|entry| matches!(entry, Entry::Link(_)))),
                    needs_reload: process.read.iter().any(|(path, entry)| !path.ends_with(PROGRAM) && installed.get(path) != Some(entry)),
                    fragment: Some(unit),
                    ..ServiceStatus::default()
                }),
                (Manager::Launchd, process) => Some(ServiceStatus { enabled: process?.is_disabled.then_some(false), ..running() }),
            }
        };
        let copies = self.files.iter().filter(|(path, _)| path.ends_with(PROGRAM));
        let copies = copies.filter_map(|(path, entry)| if let Entry::File(digest) = entry { Some((path.clone(), digest.as_slice().try_into().ok()?)) } else { None });
        let ids = iproduct!(NAMES, Scope::ALL).map(|(name, scope)| ServiceId::new(name.to_owned(), scope)).filter(|id| Some(id.scope) != offline);
        Observation {
            files: self.files.clone(),
            services: ids.filter_map(|id| reported(&id).map(|status| (id, status))).collect(),
            digests: SOURCES.into_iter().map(|(source, digest)| (PathBuf::from(source), digest)).chain(copies).collect(),
            offline: offline.into_iter().collect(),
            ..Observation::default()
        }
    }
}

// --- [SCENES]

#[derive(Debug, Clone, Copy)]
enum Edit {
    Start,
    Variable,
    Program(&'static str),
    Schedule,
    Logs,
    Check(&'static [&'static str]),
}

impl Edit {
    fn applied(self, service: Service) -> Service {
        match self {
            Self::Start => Service { start: if service.start == Start::Manual { Start::Login } else { Start::Manual }, ..service },
            Self::Variable => Service { environment: BTreeMap::from([("REGION".to_owned(), "west".to_owned())]), ..service },
            Self::Program(source) => Service { program: PROGRAM.to_owned(), upload: Some(source.into()), ..service },
            Self::Schedule => Service { schedule: service.schedule.is_none().then_some(Schedule::Interval(PERIOD)), readiness: None, ..service },
            Self::Logs => Service { logs: service.logs.is_none().then(Logs::default), ..service },
            Self::Check(runner) => Service { readiness: service.schedule.is_none().then(|| check(runner)), ..service },
        }
    }
}

#[derive(Debug, Clone)]
struct Drawn {
    name: &'static str,
    wanted: Option<Scope>,
    edits: Vec<Edit>,
    held: [Option<(Option<Edit>, Found)>; 2],
    after: Vec<bool>,
}

#[derive(Debug, Clone)]
struct Scene {
    manager: Manager,
    owner: (&'static str, &'static [&'static str]),
    offline: Option<Scope>,
    drawn: [Drawn; NAMES.len()],
}

fn scene() -> impl Strategy<Value = Scene> {
    let any_scope = || select(Scope::ALL.to_vec());
    let [first_source, second_source] = SOURCES.map(|(source, _)| Edit::Program(source));
    let any_edit = move || select(vec![Edit::Start, Edit::Variable, first_source, second_source, Edit::Schedule, Edit::Logs, Edit::Check(&[]), Edit::Check(&["/opt/ready"])]);
    let any_state = || select(vec![Found::Running, Found::Running, Found::Stopped, Found::Disabled, Found::Outdated, Found::Uncopied, Found::Unwritten]);
    let any_unit = move || option::of((option::of(any_edit()), any_state()));
    let names = NAMES.map(|name| {
        let parts = (option::weighted(0.7, any_scope()), vec(any_edit(), 0..3), [any_unit(), any_unit()], vec(any::<bool>(), NAMES.len()));
        parts.prop_map(move |(wanted, edits, held, after)| Drawn { name, wanted, edits, held, after })
    });
    let parts = (select(vec![Manager::Launchd, Manager::Systemd]), select(OWNED.to_vec()), option::weighted(0.2, any_scope()), names.prop_shuffle());
    parts.prop_map(|(manager, owner, offline, drawn)| Scene { manager, owner, offline: offline.filter(|_| manager == Manager::Systemd), drawn })
}

struct Planned {
    layout: Layout,
    wanted: Vec<Service>,
    before: Host,
    plan: Plan,
    after: Host,
}

impl Scene {
    fn stated(&self, position: usize, drawn: &Drawn, scope: Scope, later: Option<Edit>) -> Service {
        let after = iter::zip(self.drawn.iter().take(position), &drawn.after).filter(|(_, is_awaited)| **is_awaited && self.manager == Manager::Systemd);
        let named = Service { id: ServiceId::new(drawn.name.to_owned(), scope), after: after.map(|(earlier, _)| earlier.name.to_owned()).collect(), ..service("", scope, &["/opt/run"]) };
        let edited = drawn.edits.iter().copied().chain(later).fold(named, |stated, edit| edit.applied(stated));
        Service { logs: edited.logs.filter(|_| self.manager == Manager::Launchd), ..edited }
    }

    fn planned(&self) -> Result<Planned, ServiceError> {
        let (layout, (prefix, owned)) = (Layout::of(self.manager)?, self.owner);
        let positions = || self.drawn.iter().enumerate();
        let mut units =
            positions().flat_map(|(position, drawn)| iter::zip(Scope::ALL, drawn.held).filter_map(move |(scope, held)| held.map(|(later, found)| (self.stated(position, drawn, scope, later), found))));
        let unrelated = Host { files: UNRELATED.map(|path| (PathBuf::from(path), Entry::File(b"<unrelated>".to_vec()))).into(), ..Host::default() };
        let mut before = units.try_fold(unrelated, |host, (unit, found)| Ok::<_, ServiceError>(host.changed(&layout, &layout.installation(&unit)?).found(&layout, &unit.id, found)))?;
        before.processes.retain(|id, _| Some(id.scope) != self.offline);
        let declared = positions().filter(|(_, drawn)| owned.contains(&drawn.name));
        let wanted = declared.filter_map(|(position, drawn)| Some(self.stated(position, drawn, drawn.wanted?, None))).collect::<Vec<_>>();
        let plan = layout.services.plan(prefix, &wanted, &before.observed(&layout, self.offline)).map_err(first)?;
        let after = plan.stages().flatten().fold(before.clone(), |host, change| host.changed(&layout, change));
        Ok(Planned { layout, wanted, before, plan, after })
    }

    fn is_settled(&self, layout: &Layout, host: &Host, service: &Service) -> Result<bool, ServiceError> {
        let (goal, is_offline, is_manual) = (layout.goal(service)?, self.offline == Some(service.id.scope), service.start == Start::Manual);
        let is_running = match host.processes.get(&service.id) {
            None => is_offline || is_manual,
            Some(process) => !is_offline && process.read == read(goal.clone()) && (is_manual || !process.is_disabled),
        };
        Ok(is_running && host.installed(layout, &service.id) == goal)
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONVERGENCE]

#[property_test(config = ProptestConfig::with_cases(CASES))]
fn one_plan_reaches_what_is_wanted_and_leaves_other_owners_alone(#[strategy = scene()] scene: Scene) {
    let (Planned { layout, wanted, before, plan, after }, (prefix, owned)) = (scene.planned()?, scene.owner);
    let others = before.without(&layout, |id| owned.contains(&id.name.as_str()));
    prop_assert_eq!(after.clone().without(&layout, |id| wanted.iter().any(|service| service.id == *id)), others);
    for service in &wanted {
        prop_assert!(scene.is_settled(&layout, &after, service)?, "{} after {:?}", service.id, plan);
    }
    let again = layout.services.plan(prefix, &wanted, &after.observed(&layout, scene.offline)).map_err(first)?;
    prop_assert_eq!(again.stages().flatten().find(|change| change.action != Action::Unchanged), None);
}

#[property_test(config = ProptestConfig::with_cases(CASES))]
fn a_service_changes_where_it_differs_and_restarts_for_what_its_process_reads(#[strategy = scene()] scene: Scene) {
    let Planned { layout, wanted, before, plan, after } = scene.planned()?;
    for service in &wanted {
        let (id, goal) = (&service.id, read(layout.goal(service)?));
        let actions = plan.stages().flatten().filter(|change| change.service == *id).map(|change| &change.action).collect_vec();
        prop_assert_eq!(actions == [&Action::Unchanged], scene.is_settled(&layout, &before, service)?, "{}: {:?}", id, actions);
        let (former, process) = (before.processes.get(id), after.processes.get(id));
        let is_current = read(before.installed(&layout, id)) == goal && former.is_some_and(|former| former.read == goal);
        prop_assert!(process.is_none_or(|process| process.is_former == is_current), "{}: {:?}", id, actions);
        prop_assert!(service.start != Start::Manual || former.is_some() || process.is_none(), "{} starts without a request: {:?}", id, actions);
    }
}

#[rstest]
#[case::failed(Start::Login, ExitStatus::Exited(1), ActiveState::Failed, Action::Start)]
#[case::finished_by_request(Start::Manual, ExitStatus::Exited(0), ActiveState::Inactive, Action::Install)]
#[case::failed_by_request(Start::Manual, ExitStatus::Exited(1), ActiveState::Failed, Action::Install)]
fn an_ended_service_starts_with_its_change_unless_it_waits_for_a_request(
    #[case] start: Start,
    #[case] ended: ExitStatus,
    #[case] active: ActiveState,
    #[case] want: fn(BTreeMap<PathBuf, Entry>) -> Action,
) -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let stated = Service { start, ..sync() };
    let status = ServiceStatus { process: ProcessState::Ended(ended), active: Some(active), enabled: Some(start != Start::Manual), ..ServiceStatus::default() };
    let files = services.files(&Service { arguments: Vec::new(), ..stated.clone() })?;
    let observed = Observation { files, services: BTreeMap::from([(stated.id.clone(), status)]), ..Observation::default() };
    let plan = services.plan(PREFIX, slice::from_ref(&stated), &observed).map_err(first)?;
    assert_eq!(plan.stages().flatten().map(|change| &change.action).collect_vec(), [&want(services.files(&stated)?)]);
    Ok(())
}

// --- [ORDER]

#[property_test(config = ProptestConfig::with_cases(CASES))]
fn a_service_starts_right_after_its_dependencies_and_the_one_it_replaces(#[strategy = scene()] scene: Scene) {
    let Planned { wanted, plan, .. } = scene.planned()?;
    let stages = plan.stages().map(Itertools::collect_vec).collect_vec();
    let is_wanted = |name: &str| wanted.iter().any(|service| service.id.name == name);
    let stage = |name: &str| stages.iter().position(|changes| changes.iter().any(|change| change.service.name == name));
    let earliest = usize::from(stages.iter().flatten().any(|change| !is_wanted(&change.service.name)));
    for service in &wanted {
        let dependencies = service.after.iter().filter(|name| is_wanted(name)).filter_map(|name| stage(name));
        prop_assert_eq!(stage(&service.id.name), Some(dependencies.max().map_or(earliest, |last| last + 1)), "{} in {:?}", service.id, stages);
    }
    for changes in &stages {
        prop_assert!(changes.iter().map(|change| &change.service.name).dedup().all_unique(), "{:?}", changes);
    }
}

#[property_test(config = ProptestConfig::with_cases(CASES))]
fn a_start_is_awaited_by_its_unit_or_by_the_manager_and_never_by_both(#[strategy = scene()] scene: Scene) {
    let Planned { wanted, plan, .. } = scene.planned()?;
    for change in plan.stages().flatten() {
        let is_awaiting = |entry: &Entry| matches!(entry, Entry::File(unit) if unit.windows(14).any(|text| text == b"ExecStartPost="));
        let is_left = matches!(&change.action, Action::Start(files) | Action::Restart(files) if !files.values().any(is_awaiting));
        let stated = wanted.iter().find(|service| service.id == change.service).and_then(|service| service.readiness.as_ref());
        prop_assert_eq!(change.readiness.as_deref(), stated.filter(|_| is_left), "{:?}", change);
    }
}

// --- [OWNERSHIP]

#[test]
fn an_owner_declares_and_recovers_the_names_of_its_prefix_alone() -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let wanted = NAMES.map(|name| Service { id: ServiceId::new(name.to_owned(), Scope::User), ..sync() });
    let journals = NAMES.map(|name| (services.user.state.join(format!("{name}.journal")), Entry::File(Vec::new())));
    let interrupted = Observation { files: journals.into(), ..Observation::default() };
    for (prefix, owned) in OWNED {
        let refusals = services.plan(prefix, &wanted, &Observation::default()).err().into_iter().flatten();
        let refused = refusals.filter_map(|refusal| if let ServiceError::Unowned { service, .. } = refusal { Some(service) } else { None }).collect::<BTreeSet<_>>();
        let declared = NAMES.into_iter().filter(|name| !refused.contains(*name)).collect_vec();
        let plan = services.plan(prefix, &[], &interrupted).map_err(first)?;
        let recovered = plan.interrupted().filter_map(|journal| journal.file_stem()?.to_str()).collect_vec();
        assert_eq!((declared.as_slice(), recovered.as_slice()), (owned, owned), "`{prefix}`");
    }
    Ok(())
}

#[rstest]
#[case::drop_in("/run/systemd/system/example.web.service.d/30-incident.conf", |file| ServiceStatus { drop_ins: vec![GLOBAL.into(), file], ..running() })]
#[case::unit_of_a_package("/usr/lib/systemd/system/example.web.service", |file| ServiceStatus { fragment: Some(file), ..running() })]
#[case::mask("/etc/systemd/system/example.web.service", |_| ServiceStatus { masked: true, ..running() })]
#[case::mask_under_an_offline_manager("/etc/systemd/system/example.web.service", |_| ServiceStatus::default())]
fn a_unit_another_file_overrides_is_left_alone_beside_the_others(#[case] path: &str, #[case] reported: fn(PathBuf) -> ServiceStatus) -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let [web, former, api] = [("web", Scope::System), ("web", Scope::User), ("api", Scope::User)].map(|(name, scope)| service(name, scope, &["/opt/run"]));
    let (path, copy, files) = (PathBuf::from(path), services.files(&former)?, services.files(&api)?);
    let overridden = Some(reported(path.clone())).filter(|status| *status != ServiceStatus::default());
    let mask = overridden.is_none().then(|| (path.clone(), Entry::Link("/dev/null".into())));
    let global = ServiceStatus { drop_ins: vec![GLOBAL.into()], needs_reload: true, ..running() };
    let observed = Observation {
        offline: mask.iter().map(|_| Scope::System).collect(),
        files: copy.clone().into_iter().chain(files.clone()).chain(mask).collect(),
        services: overridden.map(|status| (web.id.clone(), status)).into_iter().chain([(api.id.clone(), global)]).collect(),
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
#[case::confined_by_launchd(Manager::Launchd, confined(), &[Field::Memory, Field::Cpus, Field::After, Field::Attempts, Field::Readiness, Field::StopSignal])]
#[case::confined_by_systemd(Manager::Systemd, confined(), &[])]
#[case::folder_macos_guards(Manager::Launchd, Service { working_directory: Some("/Users/dev/Documents/sync".into()), ..sync() }, &[Field::WorkingDirectory])]
#[case::folder_beside_a_guarded_one(Manager::Launchd, Service { working_directory: Some("/Users/dev/Documentsync".into()), ..sync() }, &[])]
#[case::documents_on_linux(Manager::Systemd, Service { working_directory: Some("/home/dev/Documents/sync".into()), ..sync() }, &[])]
#[case::log_limits_of_the_journal(Manager::Systemd, Service { logs: Some(Logs::default()), ..sync() }, &[Field::Logs])]
#[case::open_files_at_the_limit(Manager::Systemd, opening(Scope::User, 524_288), &[])]
#[case::open_files_past_the_limit(Manager::Systemd, opening(Scope::User, 524_289), &[Field::OpenFiles])]
#[case::open_files_of_the_system(Manager::Systemd, opening(Scope::System, 524_289), &[])]
#[case::readiness_of_a_timer(Manager::Systemd, Service { schedule: Some(Schedule::Interval(PERIOD)), readiness: Some(check(&[])), ..sync() }, &[Field::Readiness])]
fn every_setting_a_manager_has_no_form_for_is_refused_at_once(#[case] manager: Manager, #[case] stated: Service, #[case] want: &[Field]) {
    let observed = Observation { open_file_limit: Some(524_288), ..Observation::default() };
    let planned = supervisor(manager).plan(PREFIX, slice::from_ref(&stated), &observed);
    let refused = planned.as_ref().err().into_iter().flatten().map(|refusal| match refusal {
        ServiceError::Unsupported { manager: by, field, .. } if *by == manager => Some(field.to_string()),
        _ => None,
    });
    assert_eq!(refused.collect::<Option<BTreeSet<_>>>(), Some(want.iter().map(ToString::to_string).collect()), "{planned:?}");
}

#[test]
fn services_in_a_circle_and_names_given_twice_are_refused() {
    let refused = |wanted: &[Service]| supervisor(Manager::Systemd).plan(PREFIX, wanted, &Observation::default()).err().map(Vec::from).unwrap_or_default();
    let circle = [("api", "db"), ("db", "api"), ("web", "api"), ("own", "own")];
    let circle = circle.map(|(name, before)| Service { after: BTreeSet::from([format!("{PREFIX}{before}")]), ..service(name, Scope::User, &["/opt/run"]) });
    assert_matches!(refused(&circle).as_slice(), [ServiceError::DependencyCycle { services }] if *services == ["example.api", "example.db", "example.own"]);
    let twice = Scope::ALL.map(|scope| service("web", scope, &["/opt/run"]));
    assert_matches!(refused(&twice).as_slice(), [ServiceError::Duplicate { service }] if service == "example.web");
}
