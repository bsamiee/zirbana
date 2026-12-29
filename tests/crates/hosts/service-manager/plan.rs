use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::nev;
use proptest::array::uniform2;
use proptest::prelude::{Strategy, any};
use proptest::sample::select;
use proptest::test_runner::TestCaseError;
use proptest::{option, prop_assert, prop_assert_eq, property_test};
use rstest::rstest;
use zirbana_machine::{MachineError, files::Entry};
use zirbana_service_manager::plan::{Action, Difference};
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Logs, Restart, Scope, Signal, Start, Stop};
use zirbana_service_manager::{ActiveState, Field, FileKind, Manager, Observation, ProcessState, Readiness, Schedule, Service, ServiceError, ServiceId, ServiceManager, ServiceStatus, Timing};
use zirbana_terminal::process::ExitStatus;

use super::fixtures::{HOURLY, PREFIX, first, home, service, services, sync, unit};

// --- [FIXTURES] ------------------------------------------------------------------------

const NAMES: [&str; 10] = ["example.api", "example.db", "example.web-2", "example.web", "example.web.api", "example.web.", "example.2web", "example.Web", "example.web_2", "examples.web"];

const OWNED: [(&str, &[&str]); 3] = [(PREFIX, &["example.api", "example.db", "example.web-2", "example.web"]), ("example.web.", &["example.web.api"]), ("example.web", &["example.web"])];

const UNRELATED: [&str; 3] = ["/Users/dev/.example/services/example.web.env", "/home/dev/.config/systemd/user/example.web.txt", "/etc/systemd/system/example.web.env"];

const SOURCE: &str = "/src/run";

const PERIOD: Duration = Duration::from_secs(90);

const SCHEDULE: Schedule = Schedule { timing: Timing::Interval(HOURLY), within: PERIOD };

fn supervisor(manager: Manager) -> ServiceManager { services(manager, Path::new(home(manager))) }

fn running() -> ServiceStatus { ServiceStatus { process: ProcessState::Running { pid: NonZero::<u32>::MAX }, ..ServiceStatus::default() } }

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

fn copied(services: &ServiceManager, Service { id, program, upload, .. }: &Service) -> Option<PathBuf> {
    upload.as_ref().and_then(|_| Path::new(program).file_name()).map(|name| services.folders(id.scope).programs.join(&id.name).join(name))
}

fn read(files: &BTreeMap<PathBuf, Entry>) -> BTreeMap<&PathBuf, &Entry> { files.iter().filter(|(path, entry)| matches!(entry, Entry::File(_)) && FileKind::of(path) != Some(FileKind::Logs)).collect() }

#[derive(Debug, Clone)]
struct Drawn {
    name: &'static str,
    wanted: Option<Scope>,
    traits: [bool; 8],
    after: [bool; NAMES.len()],
    held: [Option<(usize, Option<ServiceStatus>, [bool; 2])>; 2],
}

impl Drawn {
    fn stated(&self, manager: Manager, scope: Scope, flipped: usize, after: &BTreeSet<String>) -> Service {
        let mut traits = self.traits;
        traits.iter_mut().skip(flipped).take(1).for_each(|is_stated| *is_stated = !*is_stated);
        let [is_manual, is_scheduled, has_variable, has_limits, is_uploaded, is_renamed, is_checked, has_runner] = traits;
        let runner = has_runner.then(|| "/opt/ready".to_owned()).into_iter().collect();
        Service {
            id: ServiceId::new(self.name.to_owned(), scope),
            program: if is_renamed { "/opt/relay" } else { "/opt/run" }.to_owned(),
            upload: is_uploaded.then(|| SOURCE.into()),
            environment: has_variable.then(|| ("REGION".to_owned(), "west".to_owned())).into_iter().collect(),
            logs: (has_limits && manager == Manager::Launchd).then(Logs::default),
            after: after.clone(),
            start: if is_manual { Start::Manual } else { Start::Login },
            schedule: is_scheduled.then_some(SCHEDULE),
            readiness: (is_checked && !is_scheduled).then_some(Readiness::Check { check: Check::Tcp(NonZero::<u16>::MAX), within: PERIOD, runner }),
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
        let state = option::of((0..12_usize, select(statuses.clone()), uniform2(proptest::bool::weighted(0.8))));
        let parts = (option::weighted(0.7, select(Scope::ALL.to_vec())), any::<[bool; 8]>(), any::<[bool; NAMES.len()]>(), uniform2(state));
        parts.prop_map(move |(wanted, traits, after, held)| Drawn { name, wanted, traits, after, held })
    });
    names.prop_shuffle()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_plan_brings_each_service_of_its_owner_to_what_is_stated_and_touches_no_other(
    #[strategy = select(vec![Manager::Launchd, Manager::Systemd])] manager: Manager,
    #[strategy = select(OWNED.to_vec())] owner: (&'static str, &'static [&'static str]),
    #[strategy = option::weighted(0.2, select(Scope::ALL.to_vec()))] offline: Option<Scope>,
    #[strategy = drawn()] drawn: [Drawn; NAMES.len()],
) {
    let (services, (prefix, owned), is_systemd) = (supervisor(manager), owner, manager == Manager::Systemd);
    let is_wanted = |unit: &Drawn| unit.wanted.is_some() && owned.contains(&unit.name);
    let journals = NAMES.map(|name| services.user.state.join(format!("{name}.journal")));
    let mut observed = Observation {
        files: UNRELATED.map(PathBuf::from).into_iter().chain(journals).map(|path| (path, Entry::File(Vec::new()))).collect(),
        digests: BTreeMap::from([(SOURCE.into(), [0; 32])]),
        offline: offline.into_iter().collect(),
        ..Observation::default()
    };
    let (mut wanted, mut held) = (Vec::new(), BTreeMap::new());
    for (position, unit) in drawn.iter().enumerate() {
        let earlier = iter::zip(drawn.iter().take(position), unit.after).filter(|&(other, is_awaited)| is_awaited && is_systemd && is_wanted(other));
        let after = earlier.map(|(other, _)| other.name.to_owned()).collect();
        wanted.extend(unit.wanted.filter(|_| is_wanted(unit)).map(|scope| unit.stated(manager, scope, usize::MAX, &after)));
        for (scope, (flipped, status, [is_written, is_copied])) in iter::zip(Scope::ALL, unit.held.clone()).filter_map(|(scope, state)| Some((scope, state?))) {
            let former = unit.stated(manager, scope, flipped, &after);
            let copy = copied(&services, &former);
            let files = is_written.then(|| services.files(&former)).transpose()?.unwrap_or_default();
            observed.files.extend(files.clone());
            observed.digests.extend(copy.clone().map(|path| (path, [u8::from(!is_copied); 32])));
            let seen = status.filter(|_| offline != Some(scope)).map(|state| ServiceStatus { active: state.active.filter(|_| is_systemd), ..state });
            observed.services.extend(seen.map(|state| (former.id.clone(), state)));
            held.insert(former.id, (files, copy.filter(|_| is_written)));
        }
    }
    let plan = services.plan(prefix, &wanted, &observed).map_err(first)?;

    let is_stated = |id: &ServiceId| wanted.iter().any(|service| service.id == *id);
    let retired = held.iter().filter(|(id, (files, _))| owned.contains(&id.name.as_str()) && !is_stated(id) && (!files.is_empty() || observed.services.contains_key(*id)));
    let retired = retired.map(|(id, (files, _))| (id, Action::Remove(files.keys().cloned().collect()))).collect::<BTreeMap<_, _>>();
    let removed = plan.stages().flatten().filter(|change| !is_stated(&change.service)).map(|change| (&change.service, change.action.clone()));
    prop_assert_eq!(removed.collect::<BTreeMap<_, _>>(), retired, "what `{}` no longer states leaves, and nothing else", prefix);
    let interrupted = plan.interrupted().map(|service| service.name.as_str()).collect::<BTreeSet<_>>();
    prop_assert_eq!(interrupted, owned.iter().copied().collect::<BTreeSet<_>>(), "interrupted changes of `{}`", prefix);

    let stages = plan.stages().map(Itertools::collect_vec).collect_vec();
    let stage = |name: &str| stages.iter().position(|changes| changes.iter().any(|change| change.service.name == name));
    let earliest = usize::from(stages.iter().flatten().any(|change| wanted.iter().all(|service| service.id.name != change.service.name)));
    for changes in &stages {
        prop_assert!(changes.iter().map(|change| &change.service.name).dedup().all_unique(), "a removal is beside the start that takes its name: {:?}", changes);
    }
    let absent = (BTreeMap::new(), None);
    for service in &wanted {
        let last_awaited = service.after.iter().filter_map(|name| stage(name)).max();
        prop_assert_eq!(stage(&service.id.name), Some(last_awaited.map_or(earliest, |last| last + 1)), "{} follows its dependencies in {:?}", service.id, stages);

        let ((former, former_copy), files, copy) = (held.get(&service.id).unwrap_or(&absent), services.files(service)?, copied(&services, service));
        let status = observed.services.get(&service.id).cloned().unwrap_or_default();
        let (is_manual, is_offline) = (service.start == Start::Manual, offline == Some(service.id.scope));
        let is_done = !is_systemd || (status.finished && !is_manual && service.schedule.is_none());
        let is_loaded = matches!(status.process, ProcessState::Running { .. }) || (status.process != ProcessState::NotLoaded && is_done);
        let is_sent = copy.as_ref().is_some_and(|path| observed.digests.get(path) != Some(&[0; 32]));
        let is_current = !is_sent && !status.needs_reload && read(former) == read(&files);
        let is_settled = is_current && *former == files && (is_manual || is_offline || (is_loaded && status.enabled != Some(false)));

        let changes = stages.iter().flatten().filter(|change| change.service == service.id).collect_vec();
        let change = changes.iter().copied().exactly_one().map_err(|found| TestCaseError::fail(format!("{} has {} changes", service.id, found.len())))?;
        let (is_due, written) = match &change.action {
            Action::Unchanged => (is_settled, None),
            Action::Start(written) => (!is_settled && !is_manual && !is_offline, Some(written)),
            Action::Restart(written) => (is_loaded && !is_current, Some(written)),
            Action::Install(written) => (!is_settled && (is_manual || is_offline), Some(written)),
            Action::Remove(_) | Action::Overridden(_) => (false, None),
        };
        prop_assert!(is_due && written.is_none_or(|written| *written == files), "{:?} for {:?} of {:?}", changes, status, former);
        let mut compared = services.compare(service, &observed)?;
        prop_assert_eq!(compared.differences.remove(&Difference::Interrupted), service.id.scope == Scope::User, "{:?} beside the journal of each user service", compared);
        prop_assert_eq!(compared.is_installed && compared.differences.is_empty(), is_settled, "{:?} beside {:?}", compared, changes);

        let is_restarted = !change.removed.is_empty() || matches!(change.action, Action::Restart(_));
        prop_assert!(!is_loaded || is_restarted != is_current, "a process ends for what it reads alone: {:?} for {:?}", changes, former);
        let folder = services.folders(service.id.scope).programs.join(&service.id.name);
        prop_assert_eq!(change.removed.contains(&folder), former_copy.is_some() && *former_copy != copy, "a program leaves with its last reader: {:?}", changes);
        let is_inside = files.values().any(|entry| matches!(entry, Entry::File(text) if text.windows(14).any(|part| part == b"ExecStartPost=")));
        let is_left = !is_inside && matches!(change.action, Action::Start(_) | Action::Restart(_));
        let sent = copy.filter(|_| is_sent).zip(service.upload.clone());
        prop_assert_eq!((&change.upload, change.readiness.as_deref()), (&sent, service.readiness.as_ref().filter(|_| is_left)), "its program is sent once, and its unit or the manager awaits it");
    }
}

#[rstest]
fn an_environment_edit_distinguishes_changed_removed_and_added_variables(#[values(Manager::Systemd, Manager::Launchd)] manager: Manager) -> Result<(), ServiceError> {
    let services = supervisor(manager);
    let environment = |entries: [(&str, &str); 3]| Service { environment: entries.map(|(name, value)| (name.to_owned(), value.to_owned())).into(), ..sync() };
    let declared = environment([("SOURCE", "a=b\nc=\"d\""), ("EMPTY", ""), ("STABLE", "a\\b")]);
    let installed = environment([("SOURCE", "a=b\nc=d"), ("EXTRA", ""), ("STABLE", "a\\b")]);
    let observation = Observation { files: services.files(&installed)?, services: [(declared.id.clone(), running())].into(), ..Observation::default() };
    let applied = supervisor(Manager::Systemd).settings(&declared)?;
    let compared = services.compare(&declared, &observation)?;
    let variable = |name: &str| Difference::Variable(name.to_owned());
    assert_eq!(compared.differences, BTreeSet::from(["SOURCE", "EMPTY", "EXTRA"].map(variable)));
    assert_matches!(compared.variables.get("SOURCE"), Some([Some(wanted), Some(found)]) if Some(wanted) == applied.variables.get("SOURCE") && wanted != found);
    assert_matches!(compared.variables.get("EMPTY"), Some([Some(_), None]));
    assert_matches!(compared.variables.get("EXTRA"), Some([None, Some(_)]));
    assert_matches!(compared.variables.get("STABLE"), Some([Some(wanted), Some(found)]) if Some(wanted) == applied.variables.get("STABLE") && wanted == found);
    Ok(())
}

#[test]
fn an_unreadable_job_does_not_report_all_its_settings_as_removed() {
    let services = supervisor(Manager::Launchd);
    let job = sync();
    let path = services.unit_path(&job.id, job.start);
    let observed = Observation { files: [(path, Entry::File(b"<plist><dict>".to_vec()))].into(), ..Observation::default() };
    assert_matches!(services.compare(&job, &observed), Err(ServiceError::Machine(MachineError::Io(source))) if source.kind() == std::io::ErrorKind::InvalidData);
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
    let compared = services.compare(&service, &observed)?;
    assert_eq!(compared.differences, BTreeSet::from([Difference::Setting("MemoryMax".to_owned())]));
    assert_matches!(compared.settings.get("MemoryMax"), Some([Some(wanted), Some(found)]) if wanted != found);
    Ok(())
}

#[test]
fn a_host_environment_directive_stays_private_even_beside_a_variable_with_the_same_name() -> Result<(), Box<dyn Error>> {
    let services = supervisor(Manager::Systemd);
    let service = Service { environment: [("Environment".to_owned(), "release".to_owned())].into(), working_directory: Some("/var/lib/example\\\\".into()), ..sync() };
    let expected = services.settings(&service)?;
    let mut files = services.files(&service)?;
    let path = services.unit_path(&service.id, service.start);
    let contents = unit(&files, &path)?.replace("\\\\\n", "\\\\\n\u{feff}Environment = \"SOURCE=a=b\" \\\n# More variables\nNEXT=value\n");
    files.insert(path, Entry::File(contents.into_bytes()));
    let compared = services.compare(&service, &Observation { files, ..Observation::default() })?;
    assert!(compared.settings.values().all(|[declared, held]| declared == held), "the inline directive must stay out of the public unit fields");
    assert_matches!(compared.variables.get("Environment"), Some([Some(wanted), Some(found)]) if Some(wanted) == expected.variables.get("Environment") && wanted == found);
    assert_matches!(compared.variables.values().filter(|[declared, held]| declared != held).exactly_one(), Ok([None, Some(_)]));
    Ok(())
}

#[test]
fn a_service_enabled_elsewhere_is_missing_from_its_login_target() -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let job = sync();
    let files = services.files(&job)?.into_iter().filter(|(_, entry)| !matches!(entry, Entry::Link(_))).collect();
    let enabled = ServiceStatus { enabled: Some(true), ..running() };
    let observed = Observation { files, services: [(job.id.clone(), enabled)].into(), ..Observation::default() };
    let compared = services.compare(&job, &observed)?;
    assert_eq!((compared.enabled, compared.differences), (Some(false), BTreeSet::from([Difference::Enablement])));
    Ok(())
}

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
#[case::service_prefix("/run/systemd/system/example.web-.service.d/30-incident.conf", |file| ServiceStatus { drop_ins: vec![file], ..running() }, "web-api")]
#[case::drop_in_of_its_timer("/etc/systemd/system/example.web.timer.d/10-operator.conf", |file| ServiceStatus { drop_ins: vec![file], ..running() })]
#[case::unit_of_a_package("/usr/lib/systemd/system/example.web.service", |file| ServiceStatus { fragment: Some(file), ..running() })]
#[case::enablement_link("/etc/systemd/system/multi-user.target.wants/example.web.service", |file| ServiceStatus { fragment: Some(file), ..running() })]
#[case::mask("/etc/systemd/system/example.web.service", |_| ServiceStatus { masked: true, ..running() })]
#[case::mask_of_its_timer("/etc/systemd/system/example.web.timer", |_| ServiceStatus::default())]
fn a_unit_another_file_overrides_is_left_alone_beside_the_others(
    #[case] path: PathBuf,
    #[case] reported: fn(PathBuf) -> ServiceStatus,
    #[case(default("web"))] name: &str,
) -> Result<(), ServiceError> {
    let services = supervisor(Manager::Systemd);
    let [web, former, api] = [(name, Scope::System), (name, Scope::User), ("api", Scope::User)].map(|(name, scope)| service(name, scope, &["/opt/run"]));
    let (status, copy) = (reported(path.clone()), services.files(&former)?);
    let mask = (status == ServiceStatus::default()).then(|| (path.clone(), Entry::Link("/dev/null".into())));
    let global = ServiceStatus { drop_ins: vec!["/usr/lib/systemd/system/service.d/10-all.conf".into()], ..running() };
    let observed = Observation {
        files: copy.clone().into_iter().chain(services.files(&api)?).chain(mask).collect(),
        services: BTreeMap::from([(web.id.clone(), status), (api.id.clone(), global)]),
        ..Observation::default()
    };
    let planned = |wanted: &[Service]| {
        let plan = services.plan(PREFIX, wanted, &observed).map_err(first)?;
        Ok::<_, ServiceError>(plan.stages().flatten().map(|change| (change.service.clone(), change.action.clone())).collect_vec())
    };
    let (left, unchanged) = ((web.id.clone(), Action::Overridden(nev![path])), (api.id.clone(), Action::Unchanged));
    assert_eq!(planned(&[web, api.clone()])?, [unchanged.clone(), left.clone()], "what the overridden unit would replace stays");
    assert_eq!(planned(&[api])?, [(former.id, Action::Remove(copy.into_keys().collect())), left, unchanged]);
    Ok(())
}

#[rstest]
#[case::confined_by_launchd(Manager::Launchd, confined(), &[Field::After, Field::Attempts, Field::Cpus, Field::Memory, Field::Readiness, Field::StopSignal])]
#[case::dependency_nobody_states(Manager::Systemd, Service { after: BTreeSet::from(["example.absent".to_owned()]), ..sync() }, &[Field::After])]
#[case::folder_macos_guards(Manager::Launchd, Service { working_directory: Some("/Users/dev/Documents/sync".into()), ..sync() }, &[Field::WorkingDirectory])]
#[case::login_of_a_user_service(Manager::Launchd, Service { user: Some("backup".to_owned()), ..sync() }, &[Field::User])]
#[case::open_files_at_the_limit(Manager::Systemd, opening(Scope::User, 524_288), &[])]
#[case::open_files_past_the_limit(Manager::Systemd, opening(Scope::User, 524_289), &[Field::OpenFiles])]
#[case::open_files_of_the_system(Manager::Systemd, opening(Scope::System, 524_289), &[])]
#[case::open_files_of_a_whole_mac(Manager::Launchd, opening(Scope::System, 4_096), &[Field::OpenFiles])]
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
fn names_of_another_owner_given_twice_or_in_a_circle_are_refused() {
    let named = |name: &str| Service { id: ServiceId::new(name.to_owned(), Scope::User), ..sync() };
    let refused = |prefix, wanted: &[Service]| supervisor(Manager::Systemd).plan(prefix, wanted, &Observation::default()).err().map_or_default(Vec::from);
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
