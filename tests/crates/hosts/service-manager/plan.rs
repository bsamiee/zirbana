use core::cmp::Reverse;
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
use proptest::{option, prop_assert, prop_assert_eq, property_test};
use rstest::rstest;
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Content, Node, Ownership, Source};
use zirbana_service_manager::plan::{Action, Change, Comparison, Difference, Exchange, Plan, Process};
use zirbana_service_manager::supervision::{Attempts, Check, Field, Limits, Logs, Manager, OnChange, Reload, Restart, Scope, ServiceReload, Signal, Start, Stop};
use zirbana_service_manager::units::{ServiceUnit, Unit};
use zirbana_service_manager::{ActiveState, File, FileKind, Observation, ProcessState, Readiness, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus, Trigger};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{HOURLY, PREFIX, first, home, service, services, sync};

// --- [VALUES] --------------------------------------------------------------------------

const NAMES: [&str; 10] = ["example.api", "example.db", "example.web-2", "example.web", "example.web.api", "example.web.", "example.2web", "example.Web", "example.web_2", "examples.web"];
const OWNED: [(&str, &[&str]); 3] = [(PREFIX, &["example.api", "example.db", "example.web-2", "example.web"]), ("example.web.", &["example.web.api"]), ("example.web", &["example.web"])];
const SOURCE: &str = "/src/run";
const TLS: &str = "/etc/shop/tls.pem";
const WEB: (&str, Scope) = ("example.web", Scope::System);
const NEIGHBOR: (&str, Scope) = ("cut.web", Scope::System);

const PERIOD: Duration = Duration::from_secs(90);
const HANGUP: Process = Process::Reload { by: Some(ServiceReload::Program(Reload::Signal(Signal::Hup))), within: PERIOD };
const WATCHED: Process = Process::Reload { by: None, within: PERIOD };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edit {
    Lost,
    Unlinked,
    Garbled,
    Added,
    Moved,
}

impl Edit {
    fn apply(self, content: Content) -> Option<Content> {
        const ADDED: &str = "[Service]\n\u{feff}Environment = \"TOKEN=secret\" \\\n# More variables\nNEXT=secret\n";
        let (Content::File { mode, .. }, Some(bytes)) = (&content, content.bytes()) else { return (!matches!(self, Self::Lost | Self::Unlinked)).then_some(content) };
        let unit = String::from_utf8_lossy(bytes);
        let edited = match self {
            Self::Lost => return None,
            Self::Unlinked => unit.into_owned(),
            Self::Garbled => "<plist><dict>".to_owned(),
            Self::Added => unit.replace("[Service]\n", ADDED),
            Self::Moved => unit.replace("[Service]\n", "[Unit]\n"),
        };
        Some(Content::file(edited, *mode))
    }
}

#[derive(Debug, Clone)]
struct Installed {
    flipped: usize,
    status: Option<ServiceStatus>,
    edit: Option<Edit>,
    is_copied: bool,
}

#[derive(Debug, Clone)]
struct Drawn {
    name: &'static str,
    declared: Option<Scope>,
    start: Option<Start>,
    traits: [bool; 9],
    after: [bool; NAMES.len()],
    installed: [Option<Installed>; 2],
    journals: [bool; 2],
}

impl Drawn {
    fn service(&self, services: &ServiceManager, scope: Scope, flipped: usize, after: &BTreeSet<String>) -> Service {
        let mut traits = self.traits;
        traits.iter_mut().skip(flipped).take(1).for_each(|is_chosen| *is_chosen = !*is_chosen);
        let [is_scheduled, has_variable, has_limits, is_uploaded, is_in_place, is_renamed, is_checked, has_runner, has_file] = traits;
        let runner = has_runner.then(|| "/opt/ready".to_owned()).into_iter().collect();
        let readiness = is_checked.then_some(Readiness::Check { check: Check::Tcp(NonZero::<u16>::MAX), within: PERIOD, runner });
        let service = Service {
            id: ServiceId::new(self.name.to_owned(), scope),
            program: if is_renamed { "/opt/relay" } else { "/opt/run" }.to_owned(),
            upload: is_uploaded.then(|| SOURCE.into()),
            environment: has_variable.then(|| ("REGION".to_owned(), "a=b\\\nc=\"secret\"".to_owned())).into_iter().collect(),
            files: has_file.then(|| (certificate(self.name), tls("tls", OnChange::None))).into_iter().collect(),
            logs: (has_limits && services.manager == Manager::Launchd).then(Logs::default),
            after: after.clone(),
            start: match self.start {
                start if flipped != traits.len() => start,
                Some(Start::Automatic) => Some(Start::Manual),
                Some(Start::Manual) | None => Some(Start::Automatic),
            },
            trigger: if is_scheduled { HOURLY } else { Trigger::Continuous { restart: Restart::OnFailure, readiness, .. } },
            ..sync()
        };
        Service { upload: copied(services, &service).filter(|_| is_in_place).or_else(|| service.upload.clone()), ..service }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn copied(services: &ServiceManager, Service { id, program, upload, .. }: &Service) -> Option<PathBuf> {
    upload.as_ref().and_then(|_| Path::new(program).file_name()).map(|name| services.folders(id.scope).programs.join(&id.name).join(name))
}

fn applied(services: &ServiceManager, observed: Observation, plan: &Plan) -> Observation {
    let started = ServiceStatus { process: ProcessState::Running { pid: NonZero::<u32>::MIN }, ..ServiceStatus::default() };
    let host = plan.stages().flat_map(|stage| stage.iter().sorted_by_key(|change| Reverse(change.service.scope))).fold(observed, |mut host, change| {
        let (id, Some(Exchange { units, files, transition, .. })) = (&change.service, change.exchange()) else { return host };
        let exchanged = iter::chain(units.clone(), files.iter().map(|(path, file)| (path.clone(), file.content.clone()))).collect::<BTreeMap<_, _>>();
        host.files.retain(|path, _| !exchanged.contains_key(path));
        for (path, content) in exchanged {
            match content {
                Content::Absent => (),
                Content::File { source: Source::File(source), mode: 0o755, .. } => host.program_files.extend(host.sources.get(&source).map(|digest| (path, digested(*digest)))),
                placed => drop(host.files.insert(path, placed)),
            }
        }
        let reloaded = host.services.remove(id).map(|status| ServiceStatus { enabled: None, needs_reload: false, ..status });
        let status = match (&transition.process, transition.ending) {
            (Process::Keep, Some(_)) => None,
            (Process::Keep | Process::Reload { .. }, _) => reloaded,
            (Process::Start, _) => reloaded.filter(|status| services.manager == Manager::Launchd && status.process != ProcessState::NotLoaded).or_else(|| Some(started.clone())),
            (Process::Restart, _) => Some(started.clone()),
        };
        host.services.extend(status.map(|status| (id.clone(), status)));
        host
    });
    let programs = host.program_files.into_iter().filter(|(path, _)| !path.starts_with("/etc/shop"));
    Observation { program_files: programs.chain(certificates(&host.files)).collect(), ..host }
}

fn read_at_start<'files>(services: &ServiceManager, files: &'files BTreeMap<PathBuf, Content>, trigger: &Trigger) -> BTreeMap<&'files PathBuf, Vec<&'files [u8]>> {
    let lines = |bytes| <[u8]>::split(bytes, |byte| *byte == b'\n').filter(|line| !line.starts_with(b"TimeoutStartSec=")).collect();
    let is_read = |kind: FileKind| kind != FileKind::Logs && (kind != FileKind::Record || !trigger.is_scheduled());
    files.iter().filter(|(path, _)| services.identify(path).is_none_or(|(_, kind)| is_read(kind))).filter_map(|(path, content)| Some((path, lines(content.bytes()?)))).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn supervisor(manager: Manager) -> ServiceManager { services(manager, Path::new(home(manager))) }
fn running() -> ServiceStatus { ServiceStatus { process: ProcessState::Running { pid: NonZero::<u32>::MAX }, ..ServiceStatus::default() } }
fn ended() -> ServiceStatus { ServiceStatus { process: ProcessState::Ended(ExitStatus::Exited(0)), active: Some(ActiveState::Inactive), finished: true, ..ServiceStatus::default() } }
fn opening(scope: Scope, files: u32) -> Service { Service { limits: Limits { files: NonZero::new(files), ..Limits::default() }, ..service("sync", scope, &["/opt/sync"]) } }
fn holding(path: &str) -> Service { Service { files: [(path.into(), tls("", OnChange::Restart))].into(), ..service("sync", Scope::System, &["/opt/sync"]) } }

fn enforced_by_systemd() -> Service {
    Service {
        environment_file: Some("/etc/shop/env".into()),
        user: Some("shop".to_owned()),
        limits: Limits { memory: Some(NonZero::<u64>::MIN), cpus: Some(NonZero::<u16>::MIN), .. },
        after: BTreeSet::from(["example.db".to_owned()]),
        trigger: Trigger::Continuous {
            attempts: Attempts::Count(NonZero::<u32>::MIN),
            readiness: Some(Readiness::Notify { within: PERIOD }),
            watchdog: Some(PERIOD),
            reload: ServiceReload::Notify,
            ..
        },
        stop: Stop { signal: Some(Signal::Int), ..Stop::default() },
        ..sync()
    }
}

fn tls(text: &str, on_change: OnChange) -> File { File { bytes: text.into(), on_change, .. } }
fn reading(file: File) -> Service { Service { files: [(TLS.into(), file)].into(), ..service("web", Scope::System, &["/opt/run"]) } }

fn placed(content: impl AsRef<[u8]>) -> Node<[u8; 32]> { digested(Sha256::digest(content).0) }

fn digested(content: [u8; 32]) -> Node<[u8; 32]> {
    let owner = Ownership { user: 1000, user_name: "example".to_owned(), group: 1000, group_name: "example".to_owned(), login_group: 1000, is_own: true };
    Node::File(zirbana_machine::files::File { owner, mode: 0o600, content })
}

fn certificate(name: &str) -> PathBuf { format!("/etc/shop/{name}.pem").into() }

fn certificates(files: &BTreeMap<PathBuf, Content>) -> BTreeMap<PathBuf, Node<[u8; 32]>> {
    files.iter().filter(|(path, _)| path.starts_with("/etc/shop")).filter_map(|(path, content)| Some((path.clone(), placed(content.bytes()?)))).collect()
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
        let edits = option::weighted(0.4, select(vec![Edit::Lost, Edit::Unlinked, Edit::Garbled, Edit::Added, Edit::Moved]));
        let copies = (0..13_usize, select(statuses.clone()), edits, proptest::bool::weighted(0.8));
        let copies = copies.prop_map(|(flipped, status, edit, is_copied)| Installed { flipped, status, edit, is_copied });
        let starts = select(vec![Some(Start::Automatic), Some(Start::Automatic), Some(Start::Manual), None]);
        let parts =
            (option::weighted(0.7, select(Scope::ALL.to_vec())), starts, any::<[bool; 9]>(), any::<[bool; NAMES.len()]>(), uniform2(option::of(copies)), uniform2(proptest::bool::weighted(0.2)));
        parts.prop_map(move |(declared, start, traits, after, installed, journals)| Drawn { name, declared, start, traits, after, installed, journals })
    });
    names.prop_shuffle()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONVERGENCE]

#[property_test]
fn a_plan_converges_and_ends_no_process_that_reads_what_it_read_before(
    #[strategy = select(vec![Manager::Launchd, Manager::Systemd])] manager: Manager,
    #[strategy = select(OWNED.to_vec())] owner: (&'static str, &'static [&'static str]),
    #[strategy = option::weighted(0.2, select(Scope::ALL.to_vec()))] offline: Option<Scope>,
    #[strategy = drawn()] drawn: [Drawn; NAMES.len()],
) {
    const UNRELATED: [&str; 3] = ["/Users/dev/.example/services/example.web.env", "/home/dev/.config/systemd/user/example.web.txt", "/etc/systemd/system/example.web.env"];
    let (services, (prefix, owned), is_systemd) = (supervisor(manager), owner, manager == Manager::Systemd);
    let is_declared = |unit: &Drawn| unit.declared.is_some() && owned.contains(&unit.name);
    let journals =
        drawn.iter().flat_map(|unit| iter::zip(Scope::ALL, unit.journals).filter(|(_, is_open)| *is_open).map(|(scope, _)| ServiceId::new(unit.name.to_owned(), scope))).collect::<BTreeSet<_>>();
    let journal = |id: &ServiceId| services.folders(id.scope).state.join(format!("{}.journal", id.name));
    let mut observed = Observation {
        files: UNRELATED.map(PathBuf::from).into_iter().chain(journals.iter().map(journal)).map(|path| (path, Content::file(b"", 0o600))).collect(),
        offline: offline.into_iter().collect(),
        ..Observation::default()
    };
    let (mut declared, mut read) = (Vec::new(), BTreeMap::new());
    for (position, unit) in drawn.iter().enumerate() {
        let earlier = iter::zip(drawn.iter().take(position), unit.after).filter(|&(other, is_awaited)| is_awaited && is_systemd && is_declared(other));
        let after = earlier.map(|(other, _)| other.name.to_owned()).collect();
        let current = unit.declared.filter(|_| is_declared(unit)).map(|scope| unit.service(&services, scope, usize::MAX, &after));
        let has_file = current.as_ref().is_some_and(|service| !service.files.is_empty());
        declared.extend(current);
        for (scope, Installed { flipped, status, edit, is_copied }) in iter::zip(Scope::ALL, unit.installed.clone()).filter_map(|(scope, copy)| Some((scope, copy?))) {
            let former = unit.service(&services, scope, flipped, &after);
            let edited = |content| if let Some(edit) = edit { edit.apply(content) } else { Some(content) };
            let files = services.files(&former)?.into_iter().filter_map(|(path, content)| Some((path, edited(content)?))).collect::<BTreeMap<_, _>>();
            let is_standing = match edit {
                None | Some(Edit::Unlinked | Edit::Added | Edit::Moved) => true,
                Some(Edit::Garbled) => has_file,
                Some(Edit::Lost) => false,
            };
            observed.files.extend(files.clone());
            observed.files.extend(former.files.iter().filter(|_| is_standing).map(|(path, file)| (path.clone(), file.clone().into())));
            observed.program_files.extend(copied(&services, &former).map(|path| (path, digested([u8::from(!is_copied); 32]))));
            let reported = status.filter(|_| offline != Some(scope)).map(|status| ServiceStatus { active: status.active.filter(|_| is_systemd), ..status });
            observed.services.extend(reported.map(|status| (former.id.clone(), status)));
            read.insert(former.id.clone(), (former, edit, files));
        }
    }
    observed.program_files.extend(certificates(&observed.files));
    observed.sources = declared.iter().filter_map(|service| Some((service.upload.clone()?, [0; 32]))).collect();
    let own_paths =
        iproduct!(owned, Scope::ALL).flat_map(|(name, scope)| services.owned_paths(&ServiceId::new((*name).to_owned(), scope)).into_keys().chain([certificate(name)])).collect::<BTreeSet<_>>();
    let of_others = |host: &Observation| {
        let files = host.files.iter().filter(|(path, _)| !own_paths.contains(*path)).map(|(path, entry)| (path.clone(), entry.clone())).collect::<BTreeMap<_, _>>();
        (files, host.services.iter().filter(|(id, _)| !owned.contains(&id.name.as_str())).map(|(id, status)| (id.clone(), status.clone())).collect::<BTreeMap<_, _>>())
    };

    let plan = Plan::new(&services.group(prefix), &declared, &observed).map_err(first)?;
    let interrupted = journals.iter().filter(|id| owned.contains(&id.name.as_str())).collect::<Vec<_>>();
    prop_assert_eq!(plan.interrupted().collect::<Vec<_>>(), interrupted, "interrupted changes of `{}`", prefix);
    let stages = plan.stages().collect_vec();
    let stage = |name: &str| stages.iter().position(|changes| changes.iter().any(|change| change.service.name == name));
    prop_assert!(stages.iter().flat_map(|changes| changes.iter().map(|change| &change.service.name).dedup()).all_unique(), "a removal is beside the start that takes its name: {:?}", stages);
    for service in &declared {
        prop_assert!(service.after.iter().all(|name| stage(name) < stage(&service.id.name)), "{} follows its dependencies in {:?}", service.id, stages);
        let Some(change) = stages.iter().copied().flatten().find(|change| change.service == service.id) else { continue };
        let Some(Comparison { is_installed, enabled, differences, .. }) = &change.comparison else { continue };
        let is_different = !is_installed || differences.iter().any(|difference| *difference != Difference::Interrupted);
        prop_assert_eq!(matches!(change.action, Action::Update(_)), is_different, "a comparison says why a service changes: {:?}", change);
        prop_assert_eq!(differences.contains(&Difference::Interrupted), journals.contains(&service.id), "{:?}", change);
        prop_assert!(!format!("{change:?}").contains("secret"), "a variable is told by its name: {:?}", change);

        let former = read.get(&service.id).filter(|(_, _, files)| !files.is_empty());
        let (variables, edit) = former.map_or_default(|(former, edit, _)| (former.environment.clone(), *edit));
        let named = differences.iter().filter_map(|difference| if let Difference::Variable(name) = difference { Some(name.as_str()) } else { None });
        let region = (variables != service.environment).then_some("REGION");
        let added = (is_systemd && edit == Some(Edit::Added)).then_some("Environment=");
        prop_assert!(edit == Some(Edit::Garbled) || named.filter(|name| *name != "PATH").eq(iter::chain(added, region)), "{:?} of {:?} beside {:?}", differences, service, former);
        let is_linked = former.is_some_and(|(former, edit, _)| former.start == Some(Start::Automatic) && *edit != Some(Edit::Unlinked));
        let reported = observed.services.get(&service.id).and_then(|status| status.enabled);
        prop_assert!(!is_systemd || reported.is_some() || *enabled == Some(is_linked), "{:?} beside {:?}", change, former);

        let (Some(Exchange { units, transition, .. }), Trigger::Continuous { readiness: Some(_), .. }) = (change.exchange(), &service.trigger) else { continue };
        let is_checked_by_unit = units.values().filter_map(Content::bytes).any(|bytes| String::from_utf8_lossy(bytes).contains("ExecStartPost="));
        let is_started = matches!(transition.process, Process::Start | Process::Restart);
        prop_assert!(!is_started || is_checked_by_unit != transition.readiness.is_some(), "each start is checked once: {:?} beside {:?}", transition, units);
    }

    let (before, others) = (observed.services.clone(), of_others(&observed));
    let is_current = |Service { id, trigger, .. }: &Service, sent: Option<&PathBuf>, files: &BTreeMap<PathBuf, Content>| {
        let is_loaded = before.get(id).is_some_and(|status| !status.needs_reload);
        let former = read.get(id).map(|(_, _, files)| read_at_start(&services, files, trigger));
        is_loaded && sent.is_none_or(|copy| observed.program_files.get(copy) == Some(&digested([0; 32]))) && former == Some(read_at_start(&services, files, trigger))
    };
    let current = declared.iter().map(|service| Ok(is_current(service, copied(&services, service).as_ref(), &services.files(service)?))).collect::<Result<Vec<_>, ServiceError>>()?;
    let host = applied(&services, observed, &plan);
    prop_assert_eq!(of_others(&host), others, "nothing of another owner changes");
    let units = declared.iter().map(|service| services.files(service)).flatten_ok().collect::<Result<Vec<_>, _>>()?;
    let files = units.into_iter().chain(declared.iter().flat_map(|service| service.files.clone()).map(|(path, file)| (path, file.into()))).collect::<BTreeMap<_, _>>();
    let left = host.files.iter().filter(|(path, _)| own_paths.contains(*path)).map(|(path, entry)| (path.clone(), entry.clone())).collect::<BTreeMap<_, _>>();
    prop_assert_eq!(left, files, "what is declared stays, and nothing else");
    prop_assert!(host.services.keys().all(|id| !owned.contains(&id.name.as_str()) || declared.iter().any(|service| service.id == *id)), "{:?}", host.services);
    for (service, is_current) in iter::zip(&declared, current) {
        let [former, status] = [&before, &host.services].map(|statuses| statuses.get(&service.id).cloned().unwrap_or_default());
        let is_running = |status: &ServiceStatus| matches!(status.process, ProcessState::Running { .. });
        let is_as_declared = match service.start {
            Some(Start::Automatic) => offline == Some(service.id.scope) || status.is_active() || status.finished,
            Some(Start::Manual) => !is_running(&status) || former.process != ProcessState::NotLoaded,
            None => !status.needs_stop(),
        };
        prop_assert!(is_as_declared, "{:?} after {:?} for {:?}", status, former, service);
        if is_running(&former) && service.start.is_some() {
            prop_assert_eq!(status.process == former.process, is_current, "{:?} was {:?} for {:?}", status, former, service);
        }
    }
    let settled = Observation { files: host.files.into_iter().filter(|(path, _)| !matches!(services.identify(path), Some((_, FileKind::Journal)))).collect(), ..host };
    let again = Plan::new(&services.group(prefix), &declared, &settled).map_err(first)?;
    prop_assert!(again.is_empty(), "a second plan: {:?}", again);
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
    let link = (status == ServiceStatus::default()).then(|| (path.clone(), Content::Link("/srv/units/web.timer".into())));
    let observed = Observation {
        files: copy.into_iter().chain(services.files(&api)?).chain(link).collect(),
        services: BTreeMap::from([(web.id.clone(), status), (api.id.clone(), running())]),
        ..Observation::default()
    };
    let changed = |declared: &[Service]| {
        let plan = Plan::new(&services.group(PREFIX), declared, &observed).map_err(first)?;
        let overriding = plan.changes().map(|change| (change.service.clone(), if let Action::Overridden(paths) = &change.action { Some(paths.clone()) } else { None }));
        Ok::<_, ServiceError>(overriding.collect_vec())
    };
    let left = (web.id.clone(), Some(nev![path]));
    assert_eq!(changed(&[web, api.clone()])?, slice::from_ref(&left), "what the overridden unit would replace stays");
    assert_eq!(changed(&[api])?, [(former.id, None), left]);
    Ok(())
}

// --- [INTERRUPTIONS]

#[rstest]
#[case::service_that_runs(Manager::Systemd, Trigger::Continuous { .. }, running(), true)]
#[case::service_that_waits_for_its_next_attempt(Manager::Systemd, Trigger::Continuous { .. }, ServiceStatus { active: Some(ActiveState::Activating), ..ServiceStatus::default() }, false)]
#[case::timer_whose_command_runs_to_its_end(Manager::Systemd, HOURLY, running(), false)]
#[case::job_that_launchd_unloads_while_it_runs(Manager::Launchd, HOURLY, running(), true)]
fn another_command_interrupts_only_a_process_that_ends_for_it(#[case] manager: Manager, #[case] trigger: Trigger, #[case] status: ServiceStatus, #[case] want: bool) -> Result<(), ServiceError> {
    let services = supervisor(manager);
    let [former, declared] = [["/opt/run", "former"], ["/opt/run", "next"]].map(|command| Service { trigger: trigger.clone(), ..service("web", Scope::System, &command) });
    let observed = Observation { files: services.files(&former)?, services: [(former.id, status)].into(), ..Observation::default() };
    let plan = Plan::new(&services.group(PREFIX), &[declared], &observed).map_err(first)?;
    assert_eq!(plan.changes().filter_map(Change::exchange).map(|exchange| exchange.interrupts).collect_vec(), [want], "{plan:?}");
    Ok(())
}

// --- [FILES]

#[rstest]
#[case::renewed(tls("old", OnChange::Reload), Some("old"), tls("new", OnChange::Reload), HANGUP)]
#[case::renewed_for_another_service(tls("old", OnChange::Reload), Some("new"), tls("new", OnChange::Reload), HANGUP)]
#[case::edited_on_the_host(tls("new", OnChange::Reload), Some("edited"), tls("new", OnChange::Reload), HANGUP)]
#[case::lost(tls("new", OnChange::Reload), None, tls("new", OnChange::Reload), HANGUP)]
#[case::watched(tls("old", OnChange::None), Some("new"), tls("new", OnChange::None), WATCHED)]
#[case::watched_from_now_on(tls("new", OnChange::Reload), Some("new"), tls("new", OnChange::None), WATCHED)]
#[case::read_at_the_start(tls("old", OnChange::Restart), Some("old"), tls("new", OnChange::Restart), Process::Restart)]
#[case::of_a_service_that_ended_well(tls("old", OnChange::Reload), Some("old"), tls("new", OnChange::Reload), Process::Keep, ended())]
#[case::of_another_mode(tls("new", OnChange::None), Some("new"), File { mode: 0o640, ..tls("new", OnChange::None) }, Process::Restart)]
#[case::of_another_owner(tls("new", OnChange::None), Some("new"), File { owner: "mosquitto".parse().ok(), ..tls("new", OnChange::None) }, Process::Restart)]
fn a_changed_file_asks_of_its_service_what_it_needs(
    #[case] recorded: File,
    #[case] standing: Option<&str>,
    #[case] declared: File,
    #[case] process: Process,
    #[case(default(running()))] status: ServiceStatus,
) -> Result<(), ServiceError> {
    let (services, former) = (supervisor(Manager::Systemd), reading(recorded));
    let program_files = standing.map(|text| (TLS.into(), placed(text))).into_iter().collect();
    let observed = Observation { files: services.files(&former)?, program_files, services: [(former.id, status)].into(), ..Observation::default() };
    let plan = Plan::new(&services.group(PREFIX), &[reading(declared)], &observed).map_err(first)?;
    let told = plan.changes().map(|change| (change.exchange().map(|exchange| &exchange.transition.process), change.comparison.as_ref().map(|comparison| &comparison.differences)));
    assert_eq!(told.collect_vec(), [(Some(&process), Some(&BTreeSet::from([Difference::File(TLS.into())])))]);
    Ok(())
}

#[rstest]
#[case::nobody_recorded(&[], Some("new"), &[TLS])]
#[case::former_self_that_had_another_file(&[(("example.web", Scope::User), SOURCE, "new")], Some("new"), &[TLS])]
#[case::first_to_renew(&[(WEB, TLS, "old"), (NEIGHBOR, TLS, "old")], Some("old"), &[])]
#[case::second_to_renew(&[(WEB, TLS, "old"), (NEIGHBOR, TLS, "new")], Some("new"), &[])]
#[case::left_behind(&[(WEB, TLS, "old"), (NEIGHBOR, TLS, "newer")], Some("newer"), &["cut.web"])]
#[case::new_reader_with_another_content(&[(NEIGHBOR, TLS, "old")], Some("old"), &["cut.web"])]
#[case::drift_nobody_recorded(&[(WEB, TLS, "new"), (NEIGHBOR, TLS, "new")], Some("edited"), &[])]
#[case::reader_of_the_other_scope(&[(("cut.web", Scope::User), TLS, "new")], Some("new"), &["cut.web"])]
#[case::reader_of_the_other_scope_that_leaves(&[(("example.api", Scope::User), TLS, "new")], Some("new"), &["example.api"])]
#[case::another_content_in_the_same_plan(&[(WEB, TLS, "new")], Some("new"), &["example.api"], &[(("example.api", Scope::System), "other")])]
#[case::another_scope_in_the_same_plan(&[], None, &["example.api"], &[(("example.api", Scope::User), "new")])]
fn a_file_on_the_host_is_replaced_only_by_whoever_agreed_with_it(
    #[case] recorded: &[((&str, Scope), &str, &str)],
    #[case] standing: Option<&str>,
    #[case] refused: &[&str],
    #[case(default(&[]))] beside: &[((&str, Scope), &str)],
) -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let named = |(name, scope): (&str, Scope), path: &str, text: &str| {
        let files = [(path.into(), tls(text, OnChange::Reload))].into();
        Service { id: ServiceId::new(name.to_owned(), scope), files, ..service("web", scope, &["/opt/run"]) }
    };
    let files = recorded.iter().map(|&(id, path, text)| services.files(&named(id, path, text))).flatten_ok().collect::<Result<_, _>>()?;
    let observed = Observation { files, program_files: standing.map(|text| (TLS.into(), placed(text))).into_iter().collect(), ..Observation::default() };
    let declared = iter::once((WEB, "new")).chain(beside.iter().copied()).map(|(id, text)| named(id, TLS, text)).collect_vec();
    let plan = Plan::new(&services.group(PREFIX), &declared, &observed);
    let holders = plan.as_ref().err().into_iter().flatten().map(|refusal| match refusal {
        ServiceError::ForeignFile { path, .. } => path.display().to_string(),
        ServiceError::ContestedFile { services: [_, holder], .. } => holder.name.clone(),
        unexpected => unexpected.to_string(),
    });
    assert_eq!(holders.collect_vec(), refused, "{plan:?}");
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
#[case::file_with_an_owner_beside_a_login(Manager::Systemd, Service { files: [(TLS.into(), File { owner: "shop".parse().ok(), ..tls("", OnChange::Restart) })].into(), ..sync() }, &[Field::Files])]
#[case::service_that_removes_itself(Manager::Systemd, Service { user: Some("shop".to_owned()), while_exists: Some("/srv/shop".into()), ..holding(TLS) }, &[Field::User, Field::Files])]
#[case::user_that_names_no_account(Manager::Systemd, Service { user: Some("etc/shop".to_owned()), ..holding(TLS) }, &[Field::User])]
#[case::user_with_a_group(Manager::Systemd, Service { user: Some("shop:web".to_owned()), ..holding(TLS) }, &[Field::User])]
#[case::user_and_log_files_of_a_login(Manager::Systemd, Service { user: Some("shop".to_owned()), logs: Some(Logs::default()), ..sync() }, &[Field::User, Field::Logs])]
#[case::variables_of_a_file_without_a_folder(Manager::Systemd, Service { environment_file: Some("shop.env".into()), ..sync() }, &[Field::EnvironmentFile])]
#[case::settings_launchd_does_not_enforce(
    Manager::Launchd, enforced_by_systemd(),
    &[Field::User, Field::EnvironmentFile, Field::Memory, Field::Cpus, Field::After, Field::StopSignal, Field::Attempts, Field::Notify, Field::Watchdog, Field::NotifyReload]
)]
#[case::reload_beside_a_schedule(Manager::Systemd, Service { trigger: HOURLY, ..reading(tls("tls", OnChange::Reload)) }, &[Field::Files])]
#[case::reload_protocol_before_systemd_253(Manager::Systemd, Service { user: None, after: BTreeSet::new(), ..enforced_by_systemd() }, &[Field::NotifyReload])]
#[case::open_files_at_the_limit(Manager::Systemd, opening(Scope::User, 524_288), &[])]
#[case::open_files_past_the_limit(Manager::Systemd, opening(Scope::User, 524_289), &[Field::OpenFiles])]
#[case::open_files_of_the_system(Manager::Systemd, opening(Scope::System, 524_289), &[])]
#[case::open_files_of_the_system_under_launchd(Manager::Launchd, opening(Scope::System, 1), &[Field::OpenFiles])]
#[case::program_with_a_nul(Manager::Launchd, Service { program: "/opt/sync\0/sync".to_owned(), ..sync() }, &[Field::Text])]
#[case::argument_with_a_nul(Manager::Systemd, service("sync", Scope::User, &["/opt/sync/sync", "a\0b"]), &[Field::Text])]
#[case::folder_of_two_lines(Manager::Systemd, Service { working_directory: Some("/srv/a\nExecStartPre=/bin/false".into()), ..sync() }, &[Field::Text])]
#[case::folder_that_ends_in_a_blank(Manager::Systemd, Service { working_directory: Some("/srv/my folder ".into()), ..sync() }, &[Field::Text])]
#[case::variable_systemd_ignores(Manager::Systemd, Service { environment: [("app.port".to_owned(), "80".to_owned())].into(), ..sync() }, &[Field::Environment])]
#[case::value_with_a_nul(Manager::Systemd, Service { environment: [("LOG".to_owned(), "a\0b".to_owned())].into(), ..sync() }, &[Field::Environment, Field::Text])]
fn every_setting_its_manager_cannot_keep_is_refused_at_once(#[case] manager: Manager, #[case] service: Service, #[case] want: &[Field]) {
    let observed = Observation { open_file_limit: Some(524_288), release: (manager == Manager::Systemd).then_some(252), ..Observation::default() };
    let plan = Plan::new(&supervisor(manager).group(PREFIX), slice::from_ref(&service), &observed);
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
    let refused = |prefix, declared: &[Service]| Plan::new(&supervisor(Manager::Systemd).group(prefix), declared, &Observation::default()).err().map_or_default(Vec::from);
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
