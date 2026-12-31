use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Itertools, iproduct};
use nonempty_collections::nev;
use proptest::array::uniform2;
use proptest::prelude::{Strategy, any};
use proptest::sample::select;
use proptest::{option, prop_assert, prop_assert_eq, prop_assert_ne, property_test};
use rstest::rstest;
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Entry, Node, Ownership};
use zirbana_service_manager::plan::{Action, Change, Difference, Exchange, Plan, Process, Program};
use zirbana_service_manager::supervision::{Check, Limits, Logs, OnChange, Reload, Restart, Scope, ServiceReload, Signal};
use zirbana_service_manager::units::{ServiceUnit, Unit};
use zirbana_service_manager::{
    Activation, ActiveState, Field, File, FileKind, Manager, Observation, ProcessState, Readiness, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus, Trigger,
};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{HOURLY, PREFIX, first, home, service, services, sync};

// --- [FIXTURES] ------------------------------------------------------------------------

const NAMES: [&str; 10] = ["example.api", "example.db", "example.web-2", "example.web", "example.web.api", "example.web.", "example.2web", "example.Web", "example.web_2", "examples.web"];

const OWNED: [(&str, &[&str]); 3] = [(PREFIX, &["example.api", "example.db", "example.web-2", "example.web"]), ("example.web.", &["example.web.api"]), ("example.web", &["example.web"])];

const UNRELATED: [&str; 3] = ["/Users/dev/.example/services/example.web.env", "/home/dev/.config/systemd/user/example.web.txt", "/etc/systemd/system/example.web.env"];

const SOURCE: &str = "/src/run";

const TLS: &str = "/etc/shop/tls.pem";

const HANGUP: Process = Process::Reload { by: Some(ServiceReload::Program(Reload::Signal(Signal::Hup))), within: PERIOD };

const WATCHED: Process = Process::Reload { by: None, within: PERIOD };

const PERIOD: Duration = Duration::from_secs(90);

fn supervisor(manager: Manager) -> ServiceManager { services(manager, Path::new(home(manager))) }

fn running() -> ServiceStatus { ServiceStatus { process: ProcessState::Running { pid: NonZero::<u32>::MAX }, ..ServiceStatus::default() } }

fn ended() -> ServiceStatus { ServiceStatus { process: ProcessState::Ended(ExitStatus::Exited(0)), active: Some(ActiveState::Inactive), finished: true, ..ServiceStatus::default() } }

fn planned(services: &ServiceManager, declared: &[Service], observed: &Observation) -> Result<Vec<Change>, ServiceError> {
    Ok(Plan::new(services, PREFIX, declared, observed).map_err(first)?.stages().flatten().cloned().collect())
}

fn processes(changes: &[Change]) -> Vec<Option<&Process>> { changes.iter().map(|change| Some(&change.exchange()?.transition.process)).collect() }

fn exporting(source: &str, other: &str) -> Service {
    let environment = [("SOURCE", source), (other, ""), ("STABLE", r"a\b")].map(|(name, value)| (name.to_owned(), value.to_owned())).into();
    Service { environment, limits: Limits { files: NonZero::new(4_096), .. }, working_directory: Some(r"/var/lib/example\\".into()), ..sync() }
}

fn declared() -> Service { exporting("a=b\nc=\"d\"", "EMPTY") }

fn variable(name: &str) -> Difference { Difference::Variable(name.to_owned()) }

fn replacing(from: &'static str, to: &'static str) -> impl Fn(Entry) -> Option<Entry> {
    move |entry| match entry {
        Entry::File(bytes) => Some(Entry::File(String::from_utf8_lossy(&bytes).replace(from, to).into_bytes())),
        Entry::Link(target) => Some(Entry::Link(target)),
    }
}

const fn scheduled() -> Trigger { Trigger::Schedule { schedule: HOURLY, .. } }

fn opening(scope: Scope, files: u32) -> Service { Service { limits: Limits { files: NonZero::new(files), ..Limits::default() }, ..service("sync", scope, &["/opt/sync"]) } }

fn holding(path: &str) -> Service { Service { files: [(path.into(), tls("", OnChange::Restart))].into(), ..service("sync", Scope::System, &["/opt/sync"]) } }

fn notifying() -> Service {
    Service { trigger: Trigger::Continuous { readiness: Some(Readiness::Notify { within: PERIOD }), reload: ServiceReload::Notify, .. }, ..service("sync", Scope::System, &["/opt/sync"]) }
}

fn tls(text: &str, on_change: OnChange) -> File { File { bytes: text.into(), on_change, .. } }

fn reading(file: impl IntoIterator<Item = File>) -> Service { Service { files: file.into_iter().map(|file| (TLS.into(), file)).collect(), ..service("web", Scope::System, &["/opt/run"]) } }

fn placed(text: &str) -> Node<[u8; 32]> {
    let owner = Ownership { user: 1000, user_name: "example".to_owned(), group: 1000, group_name: "example".to_owned(), login_group: 1000 };
    Node::File(zirbana_machine::files::File { owner, is_own: true, mode: 0o600, content: Sha256::digest(text).0 })
}

fn copied(services: &ServiceManager, Service { id, program, upload, .. }: &Service) -> Option<PathBuf> {
    upload.as_ref().and_then(|_| Path::new(program).file_name()).map(|name| services.folders(id.scope).programs.join(&id.name).join(name))
}

fn applied(services: &ServiceManager, observed: Observation, plan: &Plan) -> Observation {
    let started = ServiceStatus { process: ProcessState::Running { pid: NonZero::<u32>::MIN }, ..ServiceStatus::default() };
    plan.stages().flatten().fold(observed, |mut host, change| {
        let (id, Some(Exchange { units, program, transition, .. })) = (&change.service, change.exchange()) else { return host };
        let owned = services.owned_paths(id);
        host.files.retain(|path, _| !owned.contains_key(path));
        host.files.extend(units.clone());
        let sent = if let Program::Upload { source, destination } = program { host.sources.get(source).map(|digest| (destination.clone(), *digest)) } else { None };
        host.programs.extend(sent);
        let reloaded = host.services.remove(id).map(|status| ServiceStatus { enabled: None, needs_reload: false, ..status });
        let status = match (&transition.process, transition.ending) {
            (Process::Keep, Some(_)) => None,
            (Process::Keep | Process::Reload { .. }, _) => reloaded,
            (Process::Start, _) => reloaded.filter(|status| services.manager == Manager::Launchd && status.process != ProcessState::NotLoaded).or_else(|| Some(started.clone())),
            (Process::Restart, _) => Some(started.clone()),
        };
        host.services.extend(status.map(|status| (id.clone(), status)));
        host
    })
}

fn read_at_start(files: &BTreeMap<PathBuf, Entry>) -> BTreeMap<&PathBuf, Vec<&[u8]>> {
    let lines = |bytes| <[u8]>::split(bytes, |byte| *byte == b'\n').filter(|line| !line.starts_with(b"TimeoutStartSec=")).collect();
    let texts = files.iter().filter(|(path, _)| FileKind::of(path) != Some(FileKind::Logs)).filter_map(|(path, entry)| if let Entry::File(bytes) = entry { Some((path, lines(bytes))) } else { None });
    texts.collect()
}

#[derive(Debug, Clone)]
struct Installed {
    flipped: usize,
    status: Option<ServiceStatus>,
    is_written: bool,
    is_copied: bool,
}

#[derive(Debug, Clone)]
struct Drawn {
    name: &'static str,
    declared: Option<Scope>,
    start: Activation,
    traits: [bool; 7],
    after: [bool; NAMES.len()],
    installed: [Option<Installed>; 2],
    journals: [bool; 2],
}

impl Drawn {
    fn service(&self, manager: Manager, scope: Scope, flipped: usize, after: &BTreeSet<String>) -> Service {
        let mut traits = self.traits;
        traits.iter_mut().skip(flipped).take(1).for_each(|is_chosen| *is_chosen = !*is_chosen);
        let [is_scheduled, has_variable, has_limits, is_uploaded, is_renamed, is_checked, has_runner] = traits;
        let runner = has_runner.then(|| "/opt/ready".to_owned()).into_iter().collect();
        let readiness = is_checked.then_some(Readiness::Check { check: Check::Tcp(NonZero::<u16>::MAX), within: PERIOD, runner });
        Service {
            id: ServiceId::new(self.name.to_owned(), scope),
            program: if is_renamed { "/opt/relay" } else { "/opt/run" }.to_owned(),
            upload: is_uploaded.then(|| SOURCE.into()),
            environment: has_variable.then(|| ("REGION".to_owned(), "west".to_owned())).into_iter().collect(),
            logs: (has_limits && manager == Manager::Launchd).then(Logs::default),
            after: after.clone(),
            start: match self.start {
                start if flipped != traits.len() => start,
                Activation::Automatic => Activation::OnRequest,
                Activation::OnRequest | Activation::Stopped => Activation::Automatic,
            },
            trigger: if is_scheduled { Trigger::Schedule { schedule: HOURLY, retries: true } } else { Trigger::Continuous { restart: Restart::OnFailure, readiness, .. } },
            ..sync()
        }
    }
}

fn drawn() -> impl Strategy<Value = [Drawn; NAMES.len()]> {
    let statuses = vec![
        None,
        Some(running()),
        Some(ServiceStatus { enabled: Some(false), ..running() }),
        Some(ServiceStatus { needs_reload: true, ..running() }),
        Some(ServiceStatus { process: ProcessState::Ended(ExitStatus::Exited(1)), active: Some(ActiveState::Failed), finished: false, ..ended() }),
        Some(ServiceStatus { finished: false, ..ended() }),
        Some(ended()),
    ];
    let names = NAMES.map(|name| {
        let copies = (0..11_usize, select(statuses.clone()), proptest::bool::weighted(0.8), proptest::bool::weighted(0.8));
        let copies = copies.prop_map(|(flipped, status, is_written, is_copied)| Installed { flipped, status, is_written, is_copied });
        let starts = select(vec![Activation::Automatic, Activation::Automatic, Activation::OnRequest, Activation::Stopped]);
        let parts =
            (option::weighted(0.7, select(Scope::ALL.to_vec())), starts, any::<[bool; 7]>(), any::<[bool; NAMES.len()]>(), uniform2(option::of(copies)), uniform2(proptest::bool::weighted(0.2)));
        parts.prop_map(move |(declared, start, traits, after, installed, journals)| Drawn { name, declared, start, traits, after, installed, journals })
    });
    names.prop_shuffle()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_plan_converges_and_ends_no_process_that_reads_what_it_read_before(
    #[strategy = select(vec![Manager::Launchd, Manager::Systemd])] manager: Manager,
    #[strategy = select(OWNED.to_vec())] owner: (&'static str, &'static [&'static str]),
    #[strategy = option::weighted(0.2, select(Scope::ALL.to_vec()))] offline: Option<Scope>,
    #[strategy = drawn()] drawn: [Drawn; NAMES.len()],
) {
    let (services, (prefix, owned), is_systemd) = (supervisor(manager), owner, manager == Manager::Systemd);
    let is_declared = |unit: &Drawn| unit.declared.is_some() && owned.contains(&unit.name);
    let journals =
        drawn.iter().flat_map(|unit| iter::zip(Scope::ALL, unit.journals).filter(|(_, is_open)| *is_open).map(|(scope, _)| ServiceId::new(unit.name.to_owned(), scope))).collect::<BTreeSet<_>>();
    let journal = |id: &ServiceId| services.folders(id.scope).state.join(format!("{}.journal", id.name));
    let mut observed = Observation {
        files: UNRELATED.map(PathBuf::from).into_iter().chain(journals.iter().map(journal)).map(|path| (path, Entry::File(Vec::new()))).collect(),
        sources: BTreeMap::from([(SOURCE.into(), [0; 32])]),
        offline: offline.into_iter().collect(),
        ..Observation::default()
    };
    let (mut declared, mut read) = (Vec::new(), BTreeMap::new());
    for (position, unit) in drawn.iter().enumerate() {
        let earlier = iter::zip(drawn.iter().take(position), unit.after).filter(|&(other, is_awaited)| is_awaited && is_systemd && is_declared(other));
        let after = earlier.map(|(other, _)| other.name.to_owned()).collect();
        declared.extend(unit.declared.filter(|_| is_declared(unit)).map(|scope| unit.service(manager, scope, usize::MAX, &after)));
        for (scope, Installed { flipped, status, is_written, is_copied }) in iter::zip(Scope::ALL, unit.installed.clone()).filter_map(|(scope, copy)| Some((scope, copy?))) {
            let former = unit.service(manager, scope, flipped, &after);
            let files = is_written.then(|| services.files(&former)).transpose()?.unwrap_or_default();
            observed.files.extend(files.clone());
            observed.programs.extend(copied(&services, &former).map(|path| (path, [u8::from(!is_copied); 32])));
            let reported = status.filter(|_| offline != Some(scope)).map(|status| ServiceStatus { active: status.active.filter(|_| is_systemd), ..status });
            observed.services.extend(reported.map(|status| (former.id.clone(), status)));
            read.insert(former.id, files);
        }
    }
    let own_paths = iproduct!(owned, Scope::ALL).flat_map(|(name, scope)| services.owned_paths(&ServiceId::new((*name).to_owned(), scope)).into_keys()).collect::<BTreeSet<_>>();
    let of_others = |host: &Observation| {
        let files = host.files.iter().filter(|(path, _)| !own_paths.contains(*path)).map(|(path, entry)| (path.clone(), entry.clone())).collect::<BTreeMap<_, _>>();
        (files, host.services.iter().filter(|(id, _)| !owned.contains(&id.name.as_str())).map(|(id, status)| (id.clone(), status.clone())).collect::<BTreeMap<_, _>>())
    };

    let plan = Plan::new(&services, prefix, &declared, &observed).map_err(first)?;
    let interrupted = journals.iter().filter(|id| owned.contains(&id.name.as_str())).collect::<Vec<_>>();
    prop_assert_eq!(plan.interrupted().collect::<Vec<_>>(), interrupted, "interrupted changes of `{}`", prefix);
    let stages = plan.stages().collect_vec();
    let stage = |name: &str| stages.iter().position(|changes| changes.iter().any(|change| change.service.name == name));
    for changes in &stages {
        prop_assert!(changes.iter().map(|change| &change.service.name).dedup().all_unique(), "a removal is beside the start that takes its name: {:?}", changes);
    }
    for service in &declared {
        prop_assert!(service.after.iter().all(|name| stage(name) < stage(&service.id.name)), "{} follows its dependencies in {:?}", service.id, stages);
    }
    for change in stages.iter().copied().flatten() {
        let is_changed = matches!(change.action, Action::Update(_));
        let is_different = change.comparison.as_ref().is_some_and(|comparison| !comparison.is_installed || comparison.differences.iter().any(|difference| *difference != Difference::Interrupted));
        prop_assert_eq!(is_changed, is_different, "a comparison says why a service changes: {:?}", change);
    }
    let checked = declared.iter().filter(|service| matches!(service.trigger, Trigger::Continuous { readiness: Some(_), .. })).map(|service| &service.id).collect::<BTreeSet<_>>();
    let exchanges = stages.iter().copied().flatten().filter(|change| checked.contains(&change.service)).filter_map(Change::exchange);
    for Exchange { units, transition, .. } in exchanges.filter(|exchange| matches!(exchange.transition.process, Process::Start | Process::Restart)) {
        let is_checked_by_unit = units.values().any(|entry| matches!(entry, Entry::File(bytes) if String::from_utf8_lossy(bytes).contains("ExecStartPost=")));
        prop_assert_ne!(is_checked_by_unit, transition.readiness.is_some(), "each start is checked once: {:?} beside {:?}", transition, units);
    }

    let (before, others) = (observed.services.clone(), of_others(&observed));
    let is_current = |Service { id, .. }: &Service, sent: Option<&PathBuf>, files: &BTreeMap<PathBuf, Entry>| {
        let is_loaded = before.get(id).is_some_and(|status| !status.needs_reload);
        is_loaded && sent.is_none_or(|copy| observed.programs.get(copy) == Some(&[0; 32])) && read.get(id).map(read_at_start) == Some(read_at_start(files))
    };
    let current = declared.iter().map(|service| Ok(is_current(service, copied(&services, service).as_ref(), &services.files(service)?))).collect::<Result<Vec<_>, ServiceError>>()?;
    let host = applied(&services, observed, &plan);
    prop_assert_eq!(of_others(&host), others, "nothing of another owner changes");
    let files = declared.iter().map(|service| services.files(service)).collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
    let left = host.files.iter().filter(|(path, _)| own_paths.contains(*path)).map(|(path, entry)| (path.clone(), entry.clone())).collect::<BTreeMap<_, _>>();
    prop_assert_eq!(left, files, "what is declared stays, and nothing else");
    prop_assert!(host.services.keys().all(|id| !owned.contains(&id.name.as_str()) || declared.iter().any(|service| service.id == *id)), "{:?}", host.services);
    for (service, is_current) in iter::zip(&declared, current) {
        let [former, status] = [&before, &host.services].map(|statuses| statuses.get(&service.id).cloned().unwrap_or_default());
        let is_running = |status: &ServiceStatus| matches!(status.process, ProcessState::Running { .. });
        let is_as_declared = match service.start {
            Activation::Automatic => offline == Some(service.id.scope) || status.is_active() || status.finished,
            Activation::OnRequest => !is_running(&status) || former.process != ProcessState::NotLoaded,
            Activation::Stopped => !status.needs_stop(),
        };
        prop_assert!(is_as_declared, "{:?} after {:?} for {:?}", status, former, service);
        if is_running(&former) && service.start != Activation::Stopped {
            prop_assert_eq!(status.process == former.process, is_current, "{:?} was {:?} for {:?}", status, former, service);
        }
    }
    let settled = Observation { files: host.files.into_iter().filter(|(path, _)| FileKind::of(path) != Some(FileKind::Journal)).collect(), ..host };
    let again = Plan::new(&services, prefix, &declared, &settled).map_err(first)?;
    prop_assert_eq!(again.changes().collect::<Vec<_>>(), Vec::<&Change>::new(), "a second plan");
}

// --- [COMPARISONS]

#[rstest]
#[case::variables_under_systemd(Manager::Systemd, exporting("a=b\nc=d", "EXTRA"), Some::<Entry>, ["EMPTY", "EXTRA", "SOURCE"].map(variable).into(), Process::Restart)]
#[case::variables_under_launchd(Manager::Launchd, exporting("a=b\nc=d", "EXTRA"), Some::<Entry>, ["EMPTY", "EXTRA", "SOURCE"].map(variable).into(), Process::Restart)]
#[case::variables_somebody_wrote_into_the_unit(
    Manager::Systemd, declared(), replacing("\\\\\n", "\\\\\n\u{feff}Environment = \"SOURCE=a=b\" \\\n# More variables\nNEXT=value\n"), [variable("Environment=")].into(), Process::Restart
)]
#[case::limit_in_a_section_without_effect(
    Manager::Systemd, declared(), replacing("LimitNOFILE=4096\n", "[Unit]\nLimitNOFILE=4096\n[Service]\n"), [Difference::Setting("LimitNOFILE".to_owned())].into(), Process::Restart
)]
#[case::no_link_in_its_login_target(Manager::Systemd, declared(), |entry: Entry| Some(entry).filter(|entry| matches!(entry, Entry::File(_))), [Difference::Enablement].into(), Process::Keep)]
#[case::unreadable_job(
    Manager::Launchd, declared(), |_: Entry| Some(Entry::File(b"<plist><dict>".to_vec())),
    [Difference::Unreadable("/Users/dev/Library/LaunchAgents/example.sync.plist".into())].into(), Process::Restart
)]
fn a_plan_names_what_differs_from_the_installed_service(
    #[case] manager: Manager,
    #[case] installed: Service,
    #[case] edit: impl Fn(Entry) -> Option<Entry>,
    #[case] differences: BTreeSet<Difference>,
    #[case] process: Process,
) -> Result<(), ServiceError> {
    let (services, declared) = (supervisor(manager), declared());
    let files = services.files(&installed)?.into_iter().filter_map(|(path, entry)| Some((path, edit(entry)?))).collect();
    let enabled = ServiceStatus { enabled: Some(true), ..running() };
    let observed = Observation { files, services: [(declared.id.clone(), enabled)].into(), ..Observation::default() };
    let changes = planned(&services, &[declared], &observed)?;
    let told = changes.iter().filter_map(|change| change.comparison.as_ref()).map(|comparison| &comparison.differences);
    assert_eq!((told.collect_vec(), processes(&changes)), (vec![&differences], vec![Some(&process)]));
    Ok(())
}

#[test]
fn a_program_uploaded_from_the_path_of_its_installed_copy_is_sent_when_the_two_differ() -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let copy = services.folders(Scope::User).programs.join("example.sync/sync");
    let declared = Service { upload: Some(copy.clone()), ..sync() };
    let (sources, programs) = ([(copy.clone(), [0; 32])].into(), [(copy.clone(), [1; 32])].into());
    let observed = Observation { files: services.files(&declared)?, sources, programs, services: [(declared.id.clone(), running())].into(), ..Observation::default() };
    let changes = planned(&services, &[declared], &observed)?;
    let sent = changes.iter().filter_map(Change::exchange).map(|exchange| &exchange.program);
    assert_eq!(sent.collect_vec(), [&Program::Upload { source: copy.clone(), destination: copy }]);
    Ok(())
}

// --- [OVERRIDES]

#[rstest]
#[case::drop_in("/run/systemd/system/example.web.service.d/30-incident.conf", |file| ServiceStatus { drop_ins: vec![file], ..running() })]
#[case::unit_of_a_package("/usr/lib/systemd/system/example.web.service", |file| ServiceStatus { fragment: Some(file), ..running() })]
#[case::mask("/etc/systemd/system/example.web.service", |_| ServiceStatus { masked: true, ..running() })]
#[case::link_of_its_timer_to_a_unit_elsewhere("/etc/systemd/system/example.web.timer", |_| ServiceStatus::default())]
fn a_unit_another_file_overrides_is_left_alone_beside_the_others(#[case] path: PathBuf, #[case] reported: fn(PathBuf) -> ServiceStatus) -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let [web, former, api] = [("web", Scope::System), ("web", Scope::User), ("api", Scope::User)].map(|(name, scope)| service(name, scope, &["/opt/run"]));
    let (status, copy) = (reported(path.clone()), services.files(&former)?);
    let link = (status == ServiceStatus::default()).then(|| (path.clone(), Entry::Link("/srv/units/web.timer".into())));
    let observed = Observation {
        files: copy.into_iter().chain(services.files(&api)?).chain(link).collect(),
        services: BTreeMap::from([(web.id.clone(), status), (api.id.clone(), running())]),
        ..Observation::default()
    };
    let changed = |declared: &[Service]| {
        let plan = Plan::new(&services, PREFIX, declared, &observed).map_err(first)?;
        let overriding = plan.changes().map(|change| (change.service.clone(), if let Action::Overridden(paths) = &change.action { Some(paths.clone()) } else { None }));
        Ok::<_, ServiceError>(overriding.collect_vec())
    };
    let left = (web.id.clone(), Some(nev![path]));
    assert_eq!(changed(&[web, api.clone()])?, slice::from_ref(&left), "what the overridden unit would replace stays");
    assert_eq!(changed(&[api])?, [(former.id, None), left]);
    Ok(())
}

// --- [FILES]

#[rstest]
#[case::as_recorded(Some(tls("new", OnChange::Reload)), Some("new"), Some(tls("new", OnChange::Reload)), None)]
#[case::renewed(Some(tls("old", OnChange::Reload)), Some("old"), Some(tls("new", OnChange::Reload)), Some(HANGUP))]
#[case::renewed_for_another_service(Some(tls("old", OnChange::Reload)), Some("new"), Some(tls("new", OnChange::Reload)), Some(HANGUP))]
#[case::edited_on_the_host(Some(tls("new", OnChange::Reload)), Some("edited"), Some(tls("new", OnChange::Reload)), Some(HANGUP))]
#[case::lost(Some(tls("new", OnChange::Reload)), None, Some(tls("new", OnChange::Reload)), Some(HANGUP))]
#[case::watched(Some(tls("old", OnChange::None)), Some("new"), Some(tls("new", OnChange::None)), Some(WATCHED))]
#[case::watched_from_now_on(Some(tls("new", OnChange::Reload)), Some("new"), Some(tls("new", OnChange::None)), Some(WATCHED))]
#[case::read_at_the_start(Some(tls("old", OnChange::Restart)), Some("old"), Some(tls("new", OnChange::Restart)), Some(Process::Restart))]
#[case::read_by_the_next_run(Some(tls("old", OnChange::Restart)), Some("old"), Some(tls("new", OnChange::Restart)), Some(Process::Keep), scheduled())]
#[case::of_a_service_that_ended_well(Some(tls("old", OnChange::Reload)), Some("old"), Some(tls("new", OnChange::Reload)), Some(Process::Keep), _, ended())]
#[case::added(None, None, Some(tls("new", OnChange::None)), Some(Process::Restart))]
#[case::left_out(Some(tls("new", OnChange::None)), Some("new"), None, Some(Process::Restart))]
#[case::of_another_mode(Some(tls("new", OnChange::None)), Some("new"), Some(File { mode: 0o640, ..tls("new", OnChange::None) }), Some(Process::Restart))]
#[case::of_another_owner(Some(tls("new", OnChange::None)), Some("new"), Some(File { owner: "mosquitto".parse().ok(), ..tls("new", OnChange::None) }), Some(Process::Restart))]
fn a_changed_file_asks_of_its_service_what_it_needs(
    #[case] recorded: Option<File>,
    #[case] standing: Option<&str>,
    #[case] declared: Option<File>,
    #[case] process: Option<Process>,
    #[case(default(Trigger::Continuous { .. }))] trigger: Trigger,
    #[case(default(running()))] status: ServiceStatus,
) -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let [former, declared] = [recorded, declared].map(|file| Service { trigger: trigger.clone(), ..reading(file) });
    let program_files = standing.map(|text| (TLS.into(), placed(text))).into_iter().collect();
    let observed = Observation { files: services.files(&former)?, program_files, services: [(former.id, status)].into(), ..Observation::default() };
    let changes = planned(&services, &[declared], &observed)?;
    let told = changes.iter().filter_map(|change| change.comparison.as_ref()).flat_map(|comparison| &comparison.differences);
    assert_eq!((processes(&changes), told.cloned().collect_vec()), (vec![process.as_ref()], process.iter().map(|_| Difference::File(TLS.into())).collect_vec()));
    Ok(())
}

#[rstest]
#[case::nobody_recorded(None, None, "new", &[TLS])]
#[case::first_to_renew(Some("old"), Some("old"), "old", &[])]
#[case::second_to_renew(Some("old"), Some("new"), "new", &[])]
#[case::left_behind(Some("old"), Some("newer"), "newer", &["cut.web"])]
#[case::new_reader_with_another_content(None, Some("old"), "old", &["cut.web"])]
#[case::drift_nobody_recorded(Some("new"), Some("new"), "edited", &[])]
#[case::reader_of_the_other_scope(None, Some("new"), "new", &["cut.web"], Scope::User)]
fn a_file_on_the_host_is_replaced_only_by_whoever_agreed_with_it(
    #[case] own: Option<&str>,
    #[case] other: Option<&str>,
    #[case] standing: &str,
    #[case] refused: &[&str],
    #[case(default(Scope::System))] scope: Scope,
) -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let web = |text: &str| reading([tls(text, OnChange::Reload)]);
    let neighbour = |text: &str| Service { id: ServiceId::new("cut.web".to_owned(), scope), ..web(text) };
    let records = other.map(|text| services.files(&neighbour(text))).transpose()?.unwrap_or_default();
    let files = own.map(|text| services.files(&web(text))).transpose()?.unwrap_or_default();
    let observed = Observation { files, records, program_files: [(TLS.into(), placed(standing))].into(), ..Observation::default() };
    let plan = Plan::new(&services, PREFIX, &[web("new")], &observed);
    let named = plan.as_ref().err().into_iter().flatten().map(|refusal| match refusal {
        ServiceError::ForeignFile { path, .. } => path.display().to_string(),
        ServiceError::ContestedFile { services: [_, holder], .. } => holder.name.clone(),
        unexpected => unexpected.to_string(),
    });
    assert_eq!(named.collect_vec(), refused, "{plan:?}");
    Ok(())
}

#[test]
fn services_of_one_plan_that_declare_different_contents_for_a_path_are_refused() {
    let web = reading([tls("old", OnChange::Reload)]);
    let api = Service { id: ServiceId::new("example.api".to_owned(), Scope::System), ..reading([tls("new", OnChange::Reload)]) };
    let refused = Plan::new(&supervisor(Manager::Systemd), PREFIX, &[web.clone(), api.clone()], &Observation::default()).map_err(Vec::from);
    assert_matches!(refused.as_ref().map_err(Vec::as_slice), Err([ServiceError::ContestedFile { path, services }]) if path == Path::new(TLS) && *services == [web.id, api.id]);
}

#[test]
fn a_record_nobody_can_read_restarts_its_own_service_alone() -> Result<(), ServiceError> {
    let (services, web) = (supervisor(Manager::Systemd), reading([tls("tls", OnChange::Reload)]));
    let neighbour = Service { id: ServiceId::new("cut.web".to_owned(), Scope::System), ..web.clone() };
    let broken = |files: &BTreeMap<PathBuf, Entry>| {
        let records = files.keys().filter(|path| FileKind::of(path) == Some(FileKind::Record));
        records.map(|path| (path.clone(), Entry::File(b"{".to_vec()))).collect::<BTreeMap<_, _>>()
    };
    let (files, others) = (services.files(&web)?, services.files(&neighbour)?);
    let own = files.clone().into_iter().chain(broken(&files)).collect();
    for (files, process) in [(files, None), (own, Some(&Process::Restart))] {
        let observed = Observation { files, records: broken(&others), program_files: [(TLS.into(), placed("tls"))].into(), services: [(web.id.clone(), running())].into(), ..Observation::default() };
        assert_eq!(processes(&planned(&services, slice::from_ref(&web), &observed)?), [process]);
    }
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::dependency_nobody_declares(Manager::Systemd, Service { after: BTreeSet::from(["example.absent".to_owned()]), ..sync() }, &[Field::After])]
#[case::folder_macos_guards(Manager::Launchd, Service { working_directory: Some("/Users/dev/Documents/sync".into()), ..sync() }, &[Field::WorkingDirectory])]
#[case::file_beside_the_working_directory(Manager::Systemd, Service { files: [("tls.pem".into(), tls("tls", OnChange::Restart))].into(), ..sync() }, &[Field::Files])]
#[case::file_in_place_of_a_unit(Manager::Systemd, holding("/etc/systemd/system/example.db.service"), &[Field::Files])]
#[case::file_above_every_program(Manager::Systemd, holding("/var/lib/example"), &[Field::Files])]
#[case::file_macos_guards(Manager::Launchd, Service { files: [("~/Documents/tls.pem".into(), tls("tls", OnChange::Restart))].into(), ..sync() }, &[Field::Files])]
#[case::reload_beside_a_schedule(Manager::Systemd, Service { trigger: scheduled(), ..reading([tls("tls", OnChange::Reload)]) }, &[Field::Files])]
#[case::reload_protocol_before_systemd_253(Manager::Systemd, notifying(), &[Field::NotifyReload])]
#[case::open_files_at_the_limit(Manager::Systemd, opening(Scope::User, 524_288), &[])]
#[case::open_files_past_the_limit(Manager::Systemd, opening(Scope::User, 524_289), &[Field::OpenFiles])]
#[case::open_files_of_the_system(Manager::Systemd, opening(Scope::System, 524_289), &[])]
#[case::program_with_a_nul(Manager::Launchd, Service { program: "/opt/sync\0/sync".to_owned(), ..sync() }, &[Field::Text])]
#[case::program_below_no_root(Manager::Systemd, Service { program: "bin/sync".to_owned(), ..sync() }, &[Field::Text])]
#[case::program_of_a_quoted_name(Manager::Systemd, Service { program: "/opt/o'brien/sync".to_owned(), ..sync() }, &[Field::Text])]
#[case::argument_with_a_nul(Manager::Systemd, service("sync", Scope::User, &["/opt/sync/sync", "a\0b"]), &[Field::Text])]
#[case::folder_of_two_lines(Manager::Systemd, Service { working_directory: Some("/srv/a\nExecStartPre=/bin/false".into()), ..sync() }, &[Field::Text])]
#[case::folder_that_ends_in_a_blank(Manager::Systemd, Service { working_directory: Some("/srv/my folder ".into()), ..sync() }, &[Field::Text])]
#[case::variable_systemd_ignores(Manager::Systemd, Service { environment: [("app.port".to_owned(), "80".to_owned())].into(), ..sync() }, &[Field::Environment])]
#[case::value_with_a_nul(Manager::Systemd, Service { environment: [("LOG".to_owned(), "a\0b".to_owned())].into(), ..sync() }, &[Field::Environment, Field::Text])]
fn every_setting_its_manager_cannot_keep_is_refused_at_once(#[case] manager: Manager, #[case] service: Service, #[case] want: &[Field]) {
    let observed = Observation { open_file_limit: Some(524_288), release: Some(252), ..Observation::default() };
    let plan = Plan::new(&supervisor(manager), PREFIX, slice::from_ref(&service), &observed);
    let unit = Unit { definition: ServiceUnit { name: "sync".to_owned(), exec_start: Vec::new(), environment: service.environment.clone(), .. }.into(), .. }.contents();
    let tells_a_secret = |told: &str| service.environment.values().any(|value| told.contains(value.as_str()));
    let refused = plan.as_ref().err().into_iter().flatten().chain(unit.as_ref().err()).map(|refusal| match refusal {
        ServiceError::Unsupported { manager: by, field, value, .. } if *by == manager && !tells_a_secret(value) => Some(*field),
        _ => None,
    });
    assert_eq!(refused.collect::<Option<Vec<_>>>().as_deref(), Some(want), "{plan:?}, and a unit with its variables: {unit:?}");
}

#[test]
fn names_of_another_owner_given_twice_or_in_a_circle_are_refused() {
    let named = |name: &str| Service { id: ServiceId::new(name.to_owned(), Scope::User), ..sync() };
    let refused = |prefix, declared: &[Service]| Plan::new(&supervisor(Manager::Systemd), prefix, declared, &Observation::default()).err().map_or_default(Vec::from);
    for (prefix, owned) in OWNED {
        let refusals = refused(prefix, &NAMES.map(named));
        let foreign = refusals.iter().filter_map(|refusal| if let ServiceError::Unowned { service, .. } = refusal { Some(service.as_str()) } else { None });
        assert_eq!(foreign.collect::<BTreeSet<_>>(), NAMES.into_iter().filter(|name| !owned.contains(name)).collect(), "`{prefix}`");
    }
    let circle = [("example.api", "example.db"), ("example.db", "example.api"), ("example.web", "example.api"), ("example.own", "example.own")];
    let circle = circle.map(|(name, before)| Service { after: BTreeSet::from([before.to_owned()]), ..named(name) });
    assert_matches!(refused(PREFIX, &circle).as_slice(), [ServiceError::DependencyCycle { services }] if *services == ["example.api", "example.db", "example.own"]);
    let twice = Scope::ALL.map(|scope| service("web", scope, &["/opt/run"]));
    assert_matches!(refused(PREFIX, &twice).as_slice(), [ServiceError::Duplicate { service }] if service == "example.web");
}
