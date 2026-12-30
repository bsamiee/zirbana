use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{EitherOrBoth, Itertools, iproduct};
use nonempty_collections::nev;
use proptest::array::uniform2;
use proptest::prelude::{Strategy, any};
use proptest::sample::select;
use proptest::{option, prop_assert, prop_assert_eq, property_test};
use rstest::rstest;
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Entry, Node};
use zirbana_service_manager::plan::{Action, Change, Comparison, Difference, Plan, Process, Removal, Upload};
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Logs, OnChange, Reload, Restart, Scope, ServiceReload, Signal, Stop};
use zirbana_service_manager::{
    Activation, ActiveState, Field, File, FileKind, Manager, Observation, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus, Timing, Trigger,
};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{HOURLY, PREFIX, first, home, service, services, sync, unit};

// --- [FIXTURES] ------------------------------------------------------------------------

const NAMES: [&str; 10] = ["example.api", "example.db", "example.web-2", "example.web", "example.web.api", "example.web.", "example.2web", "example.Web", "example.web_2", "examples.web"];

const OWNED: [(&str, &[&str]); 3] = [(PREFIX, &["example.api", "example.db", "example.web-2", "example.web"]), ("example.web.", &["example.web.api"]), ("example.web", &["example.web"])];

const UNRELATED: [&str; 3] = ["/Users/dev/.example/services/example.web.env", "/home/dev/.config/systemd/user/example.web.txt", "/etc/systemd/system/example.web.env"];

const SOURCE: &str = "/src/run";

const TLS: &str = "/etc/shop/tls.pem";

const KEY: &str = "/etc/shop/tls.key";

const HANGUP: ServiceReload = ServiceReload::Program(Reload::Signal(Signal::Hup));

const PERIOD: Duration = Duration::from_secs(90);

const SCHEDULE: Schedule = Schedule { timing: Timing::Interval(HOURLY), within: PERIOD };

fn supervisor(manager: Manager) -> ServiceManager { services(manager, Path::new(home(manager))) }

fn running() -> ServiceStatus { ServiceStatus { process: ProcessState::Running { pid: NonZero::<u32>::MAX }, ..ServiceStatus::default() } }

fn planned(services: &ServiceManager, declared: &[Service], observed: &Observation) -> Result<Vec<Change>, ServiceError> {
    Ok(Plan::new(services, PREFIX, declared, observed).map_err(first)?.stages().flatten().cloned().collect())
}

fn compared(services: &ServiceManager, service: &Service, observed: &Observation) -> Result<Comparison, Box<dyn Error>> {
    let changes = planned(services, slice::from_ref(service), observed)?;
    Ok(changes.iter().find_map(Change::comparison).ok_or("a declared service is compared")?.clone())
}

fn processes(changes: &[Change]) -> Vec<Option<&Process>> { changes.iter().map(|change| if let Action::Update(update) = &change.action { Some(&update.process) } else { None }).collect() }

fn confined() -> Service {
    Service {
        limits: Limits { memory: NonZero::new(1 << 20), cpus: NonZero::new(2), files: NonZero::new(4_096) },
        after: BTreeSet::from(["postgresql".to_owned()]),
        trigger: Trigger::Continuous { attempts: Attempts::Count(NonZero::<u32>::MIN), readiness: Some(Readiness::Notify { within: PERIOD }), .. },
        stop: Stop { signal: Some(Signal::Hup), within: PERIOD },
        ..sync()
    }
}

fn scheduled(service: Service) -> Service { Service { trigger: Trigger::Schedule { schedule: SCHEDULE, .. }, ..service } }

fn opening(scope: Scope, files: u32) -> Service { Service { limits: Limits { files: NonZero::new(files), ..Limits::default() }, ..service("sync", scope, &["/opt/sync"]) } }

fn holding(path: &str) -> Service { Service { files: [(path.into(), File { bytes: Vec::new(), .. })].into(), ..service("sync", Scope::System, &["/opt/sync"]) } }

fn watched() -> File { File { bytes: b"tls".to_vec(), on_change: OnChange::None, .. } }

fn reading(files: [(&str, &str, OnChange); 2]) -> Service {
    let declared = files.map(|(path, text, on_change)| (PathBuf::from(path), File { bytes: text.as_bytes().to_vec(), on_change, .. }));
    Service { files: declared.into_iter().filter(|(_, file)| !file.bytes.is_empty()).collect(), ..service("web", Scope::System, &["/opt/run"]) }
}

fn placed(text: &str) -> Node<[u8; 32]> { Node::File(zirbana_machine::files::File { owners: [None].into(), mode: 0o600, content: Sha256::digest(text).0 }) }

fn copied(services: &ServiceManager, Service { id, program, upload, .. }: &Service) -> Option<PathBuf> {
    upload.as_ref().and_then(|_| Path::new(program).file_name()).map(|name| services.folders(id.scope).programs.join(&id.name).join(name))
}

fn applied(services: &ServiceManager, observed: Observation, plan: &Plan) -> Observation {
    let started = ServiceStatus { process: ProcessState::Running { pid: NonZero::<u32>::MIN }, ..ServiceStatus::default() };
    plan.stages().flatten().fold(observed, |mut host, Change { service: id, action, .. }| {
        let (units, program, process) = match action {
            Action::Unchanged(_) | Action::Overridden(_) => return host,
            Action::Remove(_) => (BTreeMap::new(), None, &Process::Stop),
            Action::Update(update) => (update.units.clone(), update.program.as_ref(), &update.process),
        };
        let owned = services.owned_paths(id);
        host.files.retain(|path, _| !owned.contains_key(path));
        host.files.extend(units);
        let sent = program.and_then(|Upload { source, destination }| Some((destination.clone(), *host.digests.get(source)?)));
        host.digests.extend(sent);
        let reloaded = host.services.remove(id).map(|status| ServiceStatus { enabled: None, needs_reload: false, ..status });
        let status = match process {
            Process::Stop => None,
            Process::Keep | Process::Reload { .. } => reloaded,
            Process::Start { .. } => reloaded.filter(|status| services.manager == Manager::Launchd && status.process != ProcessState::NotLoaded).or_else(|| Some(started.clone())),
            Process::Restart { .. } => Some(started.clone()),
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
            trigger: if is_scheduled { Trigger::Schedule { schedule: SCHEDULE, retries: true } } else { Trigger::Continuous { restart: Restart::OnFailure, readiness, .. } },
            ..sync()
        }
    }
}

fn drawn() -> impl Strategy<Value = [Drawn; NAMES.len()]> {
    let ended = |code, active, finished| ServiceStatus { process: ProcessState::Ended(ExitStatus::Exited(code)), active: Some(active), finished, ..ServiceStatus::default() };
    let statuses = vec![
        None,
        Some(running()),
        Some(ServiceStatus { enabled: Some(false), ..running() }),
        Some(ServiceStatus { needs_reload: true, ..running() }),
        Some(ended(1, ActiveState::Failed, false)),
        Some(ended(0, ActiveState::Inactive, false)),
        Some(ended(0, ActiveState::Inactive, true)),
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
        digests: BTreeMap::from([(SOURCE.into(), [0; 32])]),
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
            observed.digests.extend(copied(&services, &former).map(|path| (path, [u8::from(!is_copied); 32])));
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
        let is_different = change.comparison().is_some_and(|comparison| !comparison.is_installed || comparison.differences.iter().any(|difference| *difference != Difference::Interrupted));
        prop_assert_eq!(is_changed, is_different, "a comparison says why a service changes: {:?}", change);
    }

    let (before, others) = (observed.services.clone(), of_others(&observed));
    let is_current = |Service { id, .. }: &Service, sent: Option<&PathBuf>, files: &BTreeMap<PathBuf, Entry>| {
        let is_loaded = before.get(id).is_some_and(|status| !status.needs_reload);
        is_loaded && sent.is_none_or(|copy| observed.digests.get(copy) == Some(&[0; 32])) && read.get(id).map(read_at_start) == Some(read_at_start(files))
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

#[rstest]
#[case::by_the_run(Manager::Systemd, None, true)]
#[case::by_the_unit_itself(Manager::Systemd, Some("/opt/ready"), false)]
#[case::by_the_run_as_launchd_has_no_command_after_a_start(Manager::Launchd, Some("/opt/ready"), true)]
fn a_start_is_checked_once(#[case] manager: Manager, #[case] runner: Option<&str>, #[case] is_awaited: bool) -> Result<(), Box<dyn Error>> {
    let services = supervisor(manager);
    let readiness = Readiness::Check { check: Check::Tcp(NonZero::<u16>::MAX), within: PERIOD, runner: runner.map(str::to_owned).into_iter().collect() };
    let web = Service { trigger: Trigger::Continuous { readiness: Some(readiness.clone()), .. }, ..sync() };
    let changes = planned(&services, slice::from_ref(&web), &Observation::default())?;
    assert_eq!(processes(&changes), [Some(&Process::Start { readiness: is_awaited.then_some(readiness) })]);
    let is_run_by_unit = services.files(&web)?.values().any(|entry| matches!(entry, Entry::File(bytes) if String::from_utf8_lossy(bytes).contains("ExecStartPost=")));
    assert_eq!(is_run_by_unit, !is_awaited);
    Ok(())
}

// --- [COMPARISONS]

#[test]
fn an_environment_edit_is_the_same_change_under_both_managers() -> Result<(), Box<dyn Error>> {
    let environment = |entries: [(&str, &str); 3]| Service { environment: entries.map(|(name, value)| (name.to_owned(), value.to_owned())).into(), ..sync() };
    let declared = environment([("SOURCE", "a=b\nc=\"d\""), ("EMPTY", ""), ("STABLE", "a\\b")]);
    let installed = environment([("SOURCE", "a=b\nc=d"), ("EXTRA", ""), ("STABLE", "a\\b")]);
    let variables = |manager| {
        let services = supervisor(manager);
        let observed = Observation { files: services.files(&installed)?, services: [(declared.id.clone(), running())].into(), ..Observation::default() };
        let Comparison { variables, differences, .. } = compared(&services, &declared, &observed)?;
        Ok::<_, Box<dyn Error>>((variables.into_iter().filter(|(name, _)| name != "PATH").collect::<BTreeMap<_, _>>(), differences))
    };
    let (systemd, launchd) = (variables(Manager::Systemd)?, variables(Manager::Launchd)?);
    assert_eq!(systemd, launchd);
    let (variables, differences) = systemd;
    assert_eq!(differences, BTreeSet::from(["SOURCE", "EMPTY", "EXTRA"].map(|name| Difference::Variable(name.to_owned()))));
    assert_matches!(
        variables.values().collect_vec().as_slice(),
        [EitherOrBoth::Left(_), EitherOrBoth::Right(_), EitherOrBoth::Both(source, former), EitherOrBoth::Both(stable, same)] if source != former && stable == same,
        "EMPTY, EXTRA, SOURCE and STABLE in {variables:?}"
    );
    Ok(())
}

#[test]
fn an_unreadable_job_is_named_and_replaced_without_reporting_its_settings_as_removed() -> Result<(), Box<dyn Error>> {
    let services = supervisor(Manager::Launchd);
    let job = sync();
    let path = services.unit_path(&job.id, job.start);
    let observed = Observation { files: [(path.clone(), Entry::File(b"<plist><dict>".to_vec()))].into(), services: [(job.id.clone(), running())].into(), ..Observation::default() };
    let changes = planned(&services, slice::from_ref(&job), &observed)?;
    let [Change { action: Action::Update(update), .. }] = changes.as_slice() else { return Err(format!("one update, not {changes:?}").into()) };
    assert_eq!((&update.comparison.differences, &update.comparison.settings), (&[Difference::Unreadable(path)].into(), &BTreeMap::new()));
    assert_eq!((&update.process, &update.units), (&Process::Restart { readiness: None }, &services.files(&job)?));
    Ok(())
}

#[test]
fn a_memory_limit_moved_out_of_the_service_section_changes_the_installed_setting() -> Result<(), Box<dyn Error>> {
    let services = supervisor(Manager::Systemd);
    let service = confined();
    let path = services.unit_path(&service.id, service.start);
    let mut files = services.files(&service)?;
    let limit = format!("MemoryMax={}\n", service.limits.memory.ok_or("no memory limit")?);
    let misplaced = unit(&files, &path)?.replace(&limit, "").replace("[Unit]\n", &format!("[Unit]\n{limit}"));
    files.insert(path, Entry::File(misplaced.into_bytes()));
    let observed = Observation { files, services: [(service.id.clone(), running())].into(), ..Observation::default() };
    let comparison = compared(&services, &service, &observed)?;
    assert_eq!(comparison.differences, BTreeSet::from([Difference::Setting("MemoryMax".to_owned())]));
    assert_matches!(comparison.settings.get("MemoryMax"), Some(EitherOrBoth::Both(declared, installed)) if declared != installed);
    Ok(())
}

#[test]
fn a_host_environment_directive_stays_private_even_beside_a_variable_with_the_same_name() -> Result<(), Box<dyn Error>> {
    let services = supervisor(Manager::Systemd);
    let service = Service { environment: [("Environment".to_owned(), "release".to_owned())].into(), working_directory: Some("/var/lib/example\\\\".into()), ..sync() };
    let mut files = services.files(&service)?;
    let path = services.unit_path(&service.id, service.start);
    let contents = unit(&files, &path)?.replace("\\\\\n", "\\\\\n\u{feff}Environment = \"SOURCE=a=b\" \\\n# More variables\nNEXT=value\n");
    files.insert(path, Entry::File(contents.into_bytes()));
    let comparison = compared(&services, &service, &Observation { files, ..Observation::default() })?;
    assert_matches!(
        comparison.settings.values().find(|pair| !matches!(pair, EitherOrBoth::Both(declared, installed) if declared == installed)),
        None,
        "the inline directive stays out of the public settings"
    );
    assert_matches!(comparison.variables.get("Environment"), Some(EitherOrBoth::Both(declared, installed)) if declared == installed);
    assert_eq!(comparison.variables.values().filter(|pair| matches!(pair, EitherOrBoth::Right(_))).count(), 1, "{comparison:?}");
    Ok(())
}

#[test]
fn a_service_enabled_elsewhere_is_missing_from_its_login_target() -> Result<(), Box<dyn Error>> {
    let services = supervisor(Manager::Systemd);
    let job = sync();
    let files = services.files(&job)?.into_iter().filter(|(_, entry)| !matches!(entry, Entry::Link(_))).collect();
    let enabled = ServiceStatus { enabled: Some(true), ..running() };
    let observed = Observation { files, services: [(job.id.clone(), enabled)].into(), ..Observation::default() };
    let comparison = compared(&services, &job, &observed)?;
    assert_eq!((comparison.enabled, comparison.differences), (Some(false), BTreeSet::from([Difference::Enablement])));
    Ok(())
}

// --- [OVERRIDES]

#[test]
fn a_stopped_timer_can_still_have_a_running_command_overridden_on_the_host() {
    let services = supervisor(Manager::Systemd);
    let Service { id, start, .. } = sync();
    let command = services.unit_path(&id, start);
    let timer = ServiceStatus { active: Some(ActiveState::Inactive), fragment: Some(command.with_extension("timer")), ..running() };
    assert_eq!((timer.needs_stop(), services.loaded(&id, &timer)), (true, Some(FileKind::Timer)), "{id} with its command still running");
    let changed = ServiceStatus { drop_ins: vec![command.with_added_extension("d").join("override.conf")], ..timer };
    assert_eq!(services.loaded(&id, &changed), None, "{id} with an override on its command");
}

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
        files: copy.clone().into_iter().chain(services.files(&api)?).chain(link).collect(),
        services: BTreeMap::from([(web.id.clone(), status), (api.id.clone(), running())]),
        ..Observation::default()
    };
    let changed = |declared: &[Service]| {
        let changes = Plan::new(&services, PREFIX, declared, &observed).map_err(first)?.changes().map(|change| (change.service.clone(), change.action.clone())).collect_vec();
        Ok::<_, ServiceError>(changes)
    };
    let left = (web.id.clone(), Action::Overridden(nev![path]));
    let removal = Removal { paths: copy.into_keys().collect(), files: BTreeMap::new() };
    assert_eq!(changed(&[web, api.clone()])?, slice::from_ref(&left), "what the overridden unit would replace stays");
    assert_eq!(changed(&[api])?, [(former.id, Action::Remove(removal)), left]);
    Ok(())
}

// --- [FILES]

#[rstest]
#[case::as_recorded(("new", "key"), ("new", "key"), &[], None)]
#[case::renewed(("old", "key"), ("new", "key"), &[TLS], Some(Process::Reload { by: Some(HANGUP), readiness: None }))]
#[case::watched(("new", "old"), ("new", "key"), &[KEY], Some(Process::Reload { by: None, readiness: None }))]
#[case::edited_on_the_host(("new", "key"), ("edited", "key"), &[TLS], Some(Process::Reload { by: Some(HANGUP), readiness: None }))]
#[case::lost(("new", "key"), ("new", ""), &[KEY], Some(Process::Reload { by: None, readiness: None }))]
#[case::added(("new", ""), ("new", ""), &[KEY], Some(Process::Restart { readiness: None }))]
#[case::watched_from_now_on(("new", "key"), ("new", "key"), &[TLS], Some(Process::Reload { by: None, readiness: None }), OnChange::None)]
fn a_running_service_reloads_what_its_changed_files_need_and_names_them_by_path(
    #[case] recorded: (&str, &str),
    #[case] standing: (&str, &str),
    #[case] differing: &[&str],
    #[case] process: Option<Process>,
    #[case(default(OnChange::Reload))] on_change: OnChange,
) -> Result<(), Box<dyn Error>> {
    let services = supervisor(Manager::Systemd);
    let [former, declared] = [(recorded, OnChange::Reload), (("new", "key"), on_change)].map(|((tls, key), on_change)| reading([(TLS, tls, on_change), (KEY, key, OnChange::None)]));
    let nodes = [(TLS, standing.0), (KEY, standing.1)].into_iter().filter(|(_, text)| !text.is_empty()).map(|(path, text)| (path.into(), placed(text)));
    let observed = Observation { files: services.files(&former)?, program_files: nodes.collect(), services: [(declared.id.clone(), running())].into(), ..Observation::default() };
    assert_eq!(processes(&planned(&services, slice::from_ref(&declared), &observed)?), [process.as_ref()]);
    assert_eq!(compared(&services, &declared, &observed)?.differences, differing.iter().map(|path| Difference::File(path.into())).collect());
    Ok(())
}

#[test]
fn a_file_that_needs_a_restart_interrupts_a_service_and_waits_for_the_next_run_of_a_schedule() -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let [former, declared] = ["old", "new"].map(|text| reading([(TLS, "tls", OnChange::None), (KEY, text, OnChange::Restart)]));
    let changes = |former: &Service, declared: &Service| {
        let nodes = [(TLS, "tls"), (KEY, "old")].map(|(path, text)| (path.into(), placed(text)));
        let status = ServiceStatus { active: Some(ActiveState::Active), ..running() };
        let observed = Observation { files: services.files(former)?, program_files: nodes.into(), services: [(declared.id.clone(), status)].into(), ..Observation::default() };
        planned(&services, slice::from_ref(declared), &observed)
    };
    assert_eq!(processes(&changes(&former, &declared)?), [Some(&Process::Restart { readiness: None })]);
    let [former, declared] = [former, declared].map(scheduled);
    assert_eq!(processes(&changes(&former, &declared)?), [Some(&Process::Keep)]);
    Ok(())
}

#[test]
fn a_service_that_ended_well_does_not_run_again_for_a_file_it_would_reload() -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let [former, declared] = ["old", "new"].map(|text| reading([(TLS, text, OnChange::Reload), (KEY, "", OnChange::None)]));
    let ended = ServiceStatus { process: ProcessState::Ended(ExitStatus::Exited(0)), active: Some(ActiveState::Inactive), finished: true, ..ServiceStatus::default() };
    let observed = Observation { files: services.files(&former)?, program_files: [(TLS.into(), placed("old"))].into(), services: [(former.id, ended)].into(), ..Observation::default() };
    assert_eq!(processes(&planned(&services, &[declared], &observed)?), [Some(&Process::Keep)]);
    Ok(())
}

#[rstest]
#[case::of_another_mode(Some(File { mode: 0o640, ..watched() }))]
#[case::of_another_owner(Some(File { owner: "mosquitto".parse().ok(), ..watched() }))]
#[case::left_out(None)]
fn a_file_that_changes_in_more_than_its_content_restarts_even_a_program_that_watches_it(#[case] file: Option<File>) -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let web = |file: Option<File>| Service { files: file.into_iter().map(|file| (PathBuf::from(TLS), file)).collect(), ..service("web", Scope::System, &["/opt/run"]) };
    let (former, declared) = (web(Some(watched())), web(file));
    let observed = Observation { files: services.files(&former)?, program_files: [(TLS.into(), placed("tls"))].into(), services: [(former.id, running())].into(), ..Observation::default() };
    assert_eq!(processes(&planned(&services, &[declared], &observed)?), [Some(&Process::Restart { readiness: None })]);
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
    let web = |text: &str| reading([(TLS, text, OnChange::Reload), (KEY, "", OnChange::None)]);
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
    let readers = plan.iter().flat_map(Plan::stages).flatten().filter_map(Change::files).flatten().flat_map(|(_, change)| &change.readers).map(|reader| reader.name.as_str());
    assert_eq!(readers.collect_vec(), if plan.is_ok() { other.map(|_| "cut.web").into_iter().collect_vec() } else { Vec::new() }, "a change names who else reads its files");
    Ok(())
}

#[test]
fn services_of_one_plan_that_declare_different_contents_for_a_path_are_refused() {
    let web = reading([(TLS, "old", OnChange::Reload), (KEY, "", OnChange::None)]);
    let api = Service { id: ServiceId::new("example.api".to_owned(), Scope::System), ..reading([(TLS, "new", OnChange::Reload), (KEY, "", OnChange::None)]) };
    let refused = Plan::new(&supervisor(Manager::Systemd), PREFIX, &[web.clone(), api.clone()], &Observation::default()).map_err(Vec::from);
    assert_matches!(refused.as_ref().map_err(Vec::as_slice), Err([ServiceError::ContestedFile { path, services }]) if path == Path::new(TLS) && *services == [web.id, api.id]);
}

#[test]
fn a_record_nobody_can_read_holds_back_no_other_service_and_is_written_again_for_its_own() -> Result<(), Box<dyn Error>> {
    let services = supervisor(Manager::Systemd);
    let web = reading([(TLS, "tls", OnChange::Reload), (KEY, "", OnChange::None)]);
    let is_record = |path: &Path| FileKind::of(path) == Some(FileKind::Record);
    let broken = |service: &Service| {
        let files = services.files(service)?.into_iter().map(|(path, entry)| if is_record(&path) { (path, Entry::File(b"{".to_vec())) } else { (path, entry) });
        Ok::<_, ServiceError>(files.collect::<BTreeMap<_, _>>())
    };
    let neighbour = Service { id: ServiceId::new("cut.web".to_owned(), Scope::System), ..web.clone() };
    let observed = |files: BTreeMap<PathBuf, Entry>| {
        let records = broken(&neighbour)?;
        Ok::<_, ServiceError>(Observation { files, records, program_files: [(TLS.into(), placed("tls"))].into(), services: [(web.id.clone(), running())].into(), ..Observation::default() })
    };
    assert_eq!(compared(&services, &web, &observed(services.files(&web)?)?)?.differences, BTreeSet::new());
    let own = broken(&web)?;
    let record = own.keys().find(|path| is_record(path)).cloned().into_iter().map(Difference::Unreadable);
    let observed = observed(own)?;
    assert_eq!(compared(&services, &web, &observed)?.differences, record.chain([Difference::File(TLS.into())]).collect());
    assert_eq!(processes(&planned(&services, slice::from_ref(&web), &observed)?), [Some(&Process::Restart { readiness: None })]);
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::dependency_nobody_declares(Manager::Systemd, Service { after: BTreeSet::from(["example.absent".to_owned()]), ..sync() }, &[Field::After])]
#[case::folder_macos_guards(Manager::Launchd, Service { working_directory: Some("/Users/dev/Documents/sync".into()), ..sync() }, &[Field::WorkingDirectory])]
#[case::file_beside_the_working_directory(Manager::Systemd, Service { files: [("tls.pem".into(), File { bytes: Vec::new(), .. })].into(), ..sync() }, &[Field::Files])]
#[case::file_in_place_of_a_unit(Manager::Systemd, holding("/etc/systemd/system/example.db.service"), &[Field::Files])]
#[case::file_above_every_program(Manager::Systemd, holding("/var/lib/example"), &[Field::Files])]
#[case::file_macos_guards(Manager::Launchd, Service { files: [("~/Documents/tls.pem".into(), File { bytes: Vec::new(), .. })].into(), ..sync() }, &[Field::Files])]
#[case::reload_beside_a_schedule(Manager::Systemd, scheduled(reading([(TLS, "tls", OnChange::Reload), (KEY, "key", OnChange::None)])), &[Field::Files])]
#[case::open_files_at_the_limit(Manager::Systemd, opening(Scope::User, 524_288), &[])]
#[case::open_files_past_the_limit(Manager::Systemd, opening(Scope::User, 524_289), &[Field::OpenFiles])]
#[case::open_files_of_the_system(Manager::Systemd, opening(Scope::System, 524_289), &[])]
fn every_setting_its_manager_cannot_keep_is_refused_at_once(#[case] manager: Manager, #[case] service: Service, #[case] want: &[Field]) {
    let observed = Observation { open_file_limit: Some(524_288), ..Observation::default() };
    let plan = Plan::new(&supervisor(manager), PREFIX, slice::from_ref(&service), &observed);
    let refused = plan.as_ref().err().into_iter().flatten().map(|refusal| match refusal {
        ServiceError::Unsupported { manager: by, field, .. } if *by == manager => Some(*field),
        _ => None,
    });
    assert_eq!(refused.collect::<Option<Vec<_>>>().as_deref(), Some(want), "{plan:?}");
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
