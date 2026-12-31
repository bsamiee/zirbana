use core::num::NonZero;
use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures::future::{join, join_all};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Deserialize;
use tokio::time::sleep;
use zirbana_machine::files::Entry;

use crate::errors::ServiceError;
use crate::manager::ServiceManager;
use crate::schedule::{Recurrence, Timing};
use crate::service::{Activation, Readiness, Service, ServiceId, Trigger};
use crate::status::{LoadState, ServiceStatus};
use crate::supervision::{Attempts, Field, Limits, Reload, Restart, Scope, ServiceReload};
use crate::supervisor::{Control, Ending, Supervisor};
use crate::units::{
    EnvironmentFile, Exec, IoSchedulingClass, Job, JobMode, Limit, Percent, ServiceType, ServiceUnit, StandardOutput, TimerUnit, Unit, UnitFile, UnitName, UnitOptions, UnitProperties, UnitType,
    Units, bus_error, command_line, ignore_absence, install_target, wants_link,
};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVICES]

impl Units {
    async fn read_status(&self, name: &str) -> Result<Option<ServiceStatus>, ServiceError> {
        let [service, timer] = units(name);
        let (service, timer) = join(self.unit_status(&service), self.unit_status(&timer)).await;
        Ok(match (service?, timer?) {
            (Some(service), timer) => Some(self.scheduled(name, service, timer)),
            (None, timer) => timer,
        })
    }

    fn scheduled(&self, name: &str, service: ServiceStatus, timer: Option<ServiceStatus>) -> ServiceStatus {
        let Some(timer) = timer else { return service };
        ServiceStatus {
            process: service.process,
            exited_at: service.exited_at,
            restarts: service.restarts,
            memory_bytes: service.memory_bytes,
            result: service.result,
            needs_reload: service.needs_reload || timer.needs_reload,
            masked: service.masked || timer.masked,
            fragment: service.fragment.filter(|path| *path != self.path(&UnitName::new(name, UnitType::Service))).or(timer.fragment),
            drop_ins: iter::chain(service.drop_ins, timer.drop_ins).collect(),
            ..timer
        }
    }

    async fn activation_unit(&self, name: &str) -> Result<UnitName, ServiceError> {
        let [service, timer] = units(name);
        let (known, scheduled) = join(self.unit_status(&service), self.unit_status(&timer)).await;
        match (known?, scheduled?) {
            (_, Some(_)) => Ok(timer),
            (Some(_), None) => Ok(service),
            (None, None) => Err(ServiceError::NotLoaded { unit: service.to_string(), state: LoadState::NotFound, overrides: Vec::new() }),
        }
    }
}

#[async_trait]
impl Supervisor for Units {
    async fn services(&self, prefix: &str) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        let patterns = || units(&format!("{prefix}*")).map(|unit| unit.to_string()).into();
        let (loaded, files) = join(self.manager.list_units_by_patterns(Vec::new(), patterns()), self.manager.list_unit_files_by_patterns(Vec::new(), patterns())).await;
        let (loaded, files) = (loaded.map_err(bus_error("list its services"))?, files.map_err(bus_error("list its unit files"))?);
        let files = files.iter().filter_map(|(path, _)| Path::new(path).file_name()?.to_str());
        let names = loaded.iter().map(|(unit, ..)| unit.as_str()).chain(files).filter_map(|unit| Some(unit.rsplit_once('.')?.0)).collect::<BTreeSet<_>>();
        let reading = names.into_iter().map(async |name| self.read_status(name).await.map(|status| Some((name.to_owned(), status?))));
        join_all(reading).await.into_iter().filter_map(Result::transpose).collect()
    }

    async fn observe(&self, name: &str) -> Result<ServiceStatus, ServiceError> { Ok(self.read_status(name).await?.unwrap_or_default()) }

    async fn processes(&self, name: &str) -> Result<BTreeSet<u32>, ServiceError> {
        let [service, _] = units(name);
        let listed = self.manager.get_unit_processes(service.to_string()).await.map_err(bus_error(format!("list the processes of {service}")))?;
        Ok(listed.into_iter().map(|(_, pid, _)| pid).collect())
    }

    async fn ended(&self, name: &str) {
        let [service, _] = units(name);
        while self.wait(&service, UnitProperties::is_down).await.is_err() {
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn wait_until_ended(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        let [service, _] = units(name);
        self.wait(&service, |unit| unit.is_down() || unit.is_exited()).await?;
        self.observe(name).await
    }

    async fn open_file_limit(&self) -> Result<Option<u64>, ServiceError> {
        let files = self.manager.default_limit_nofile().await.map_err(bus_error("read its limits"))?;
        Ok(Some(files).filter(|&files| files < u64::MAX))
    }

    async fn release(&self) -> Result<Option<u32>, ServiceError> {
        let version = self.manager.version().await.map_err(bus_error("tell its version"))?;
        Ok(version.split(|character: char| !character.is_ascii_digit()).find_map(|digits| digits.parse().ok()))
    }

    async fn reload_units(&self) -> Result<(), ServiceError> { self.manager.reload().await.map_err(bus_error("reload its units")) }

    async fn reload(&self, name: &str, reload: &ServiceReload, _: Duration) -> Result<(), ServiceError> {
        match reload {
            ServiceReload::Program(Reload::Signal(signal)) => self.control(name, Control::Signal(*signal)).await,
            ServiceReload::Program(Reload::Command(_)) | ServiceReload::Notify => {
                let [service, _] = units(name);
                self.run_job(Job::ReloadOrTryRestart, &service, JobMode::Replace).await
            }
        }
    }

    async fn relaunch(&self, name: &str) -> Result<(), ServiceError> { self.activate(Job::Restart, &self.activation_unit(name).await?).await }

    async fn end(&self, name: &str, ending: Ending) -> Result<ServiceStatus, ServiceError> {
        let [service, timer] = units(name);
        let schedule = self.unit_status(&timer).await?;
        let ended = self.end_unit(&service, &timer).await?;
        if ending == Ending::Retire {
            let (scheduled, running) = join(self.reset_failed(&timer), self.reset_failed(&service)).await;
            scheduled.and(running)?;
            ignore_absence(self.manager.clean_unit(timer.to_string(), vec!["state".to_owned()]).await.map_err(bus_error(format!("clean {timer}"))))?;
        }
        let schedule = schedule.map(|timer| ServiceStatus { active: ended.active, next: None, ..timer });
        Ok(self.scheduled(name, ended, schedule))
    }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError> {
        let [service, _] = units(name);
        match action {
            Control::Start => self.activate(Job::Start, &service).await,
            Control::Restart => self.activate(Job::Restart, &service).await,
            Control::TryRestart => self.run_job(Job::TryRestart, &service, JobMode::Fail).await,
            Control::Resume => self.activate(Job::Start, &self.activation_unit(name).await?).await,
            Control::Stop => {
                self.activation_unit(name).await?;
                self.end(name, Ending::Stop).await.map(drop)
            }
            Control::Signal(signal) => self.manager.kill_unit(service.to_string(), "main".to_owned(), signal as i32).await.map_err(bus_error(format!("signal {service}"))),
            Control::Freeze => self.manager.freeze_unit(service.to_string()).await.map_err(bus_error(format!("freeze {service}"))),
            Control::Thaw => self.manager.thaw_unit(service.to_string()).await.map_err(bus_error(format!("thaw {service}"))),
            Control::Enable => {
                let unit = self.activation_unit(name).await?;
                let target = format!("{}.target", install_target(Path::new(&unit.to_string()), self.scope));
                self.manager.add_dependency_unit_files(vec![unit.to_string()], target, "Wants".to_owned(), false, true).await.map_err(bus_error(format!("enable {unit}")))?;
                self.reload_units().await
            }
            Control::Disable => self.disable([self.activation_unit(name).await?]).await,
        }
    }
}

fn units(name: &str) -> [UnitName; 2] { [UnitType::Service, UnitType::Timer].map(|unit_type| UnitName::new(name, unit_type)) }

// --- [UNITS]

pub(crate) fn render_units(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    const PERCENT_PER_CPU: NonZero<u32> = NonZero::new(100).unwrap();
    let Service { id, user, limits: Limits { memory, cpus, files }, after, start, trigger, background, stop, .. } = service;
    let unsupported = |field, value| manager.unsupported(&id.name, field, value);
    let shortest = Duration::from_micros(1);
    let bounded = |within: Duration| Limit::At(within.max(shortest));
    let environment = manager.variables(service).map(|variables| (manager.state_path(id, "env"), Entry::File(environment_file(variables).into_bytes())));
    let host_environment = service.environment_file.iter().map(|path| path.is_absolute().ok_or_else(|| unsupported(Field::EnvironmentFile, path.display().to_string())).map(|()| path));
    let environment_files = environment.iter().map(|(path, _)| Ok(path)).chain(host_environment).map_ok(|path| EnvironmentFile { path: path.clone(), .. });
    let (command, folder) = manager.execution(service)?;
    let program = ServiceUnit {
        name: id.name.clone(),
        exec_start: vec![command.into()],
        restart_delay: Some(Duration::from_secs(1)),
        restart_steps: NonZero::new(5),
        restart_max_delay: Some(Duration::from_secs(32)),
        timeout_stop: Some(bounded(stop.within)),
        kill_signal: stop.signal,
        environment_files: environment_files.collect::<Result<_, _>>()?,
        working_directory: folder.map(PathBuf::from),
        user: user.clone(),
        memory_max: memory.map(Limit::At),
        cpu_quota: cpus.map(|count| Percent(PERCENT_PER_CPU.saturating_mul(count.into()))),
        limit_nofile: files.map(|limit| Limit::At(limit.into())),
        nice: background.then_some(1),
        io_scheduling_class: background.then_some(IoSchedulingClass::Idle),
        standard_output: Some(StandardOutput::Journal),
        standard_error: Some(StandardOutput::Journal),
        ..
    };
    let (program, attempts) = match trigger {
        Trigger::Continuous { restart, attempts, readiness, watchdog, reload, retain_exit } => {
            let checker = if let Some(Readiness::Check { runner, .. }) = readiness { NEVec::try_from_vec(runner.clone()) } else { None };
            let reloader = if let ServiceReload::Program(Reload::Command(words)) = reload { Some(words.clone()) } else { None };
            let program = ServiceUnit {
                r#type: match (reload, readiness) {
                    (ServiceReload::Notify, _) => ServiceType::NotifyReload,
                    (ServiceReload::Program(_), Some(Readiness::Notify { .. })) => ServiceType::Notify,
                    (ServiceReload::Program(_), Some(Readiness::Check { .. }) | None) => ServiceType::Exec,
                },
                exec_start_post: checker.into_iter().map(Exec::from).collect(),
                exec_reload: reloader.into_iter().map(Exec::from).collect(),
                remain_after_exit: retain_exit.then_some(true),
                restart: Some(*restart),
                timeout_start: Some(bounded(Readiness::start_limit(readiness.as_ref()))),
                runtime_max: service.runtime_limit.map(bounded),
                watchdog: watchdog.map(|silence| silence.max(shortest)),
                ..program
            };
            (program, *attempts)
        }
        Trigger::Schedule { schedule, retries } => {
            let restart = if *retries { Restart::OnFailure } else { Restart::Never };
            let within = service.runtime_limit.map_or(schedule.within, |limit| limit.min(schedule.within));
            (ServiceUnit { r#type: ServiceType::Oneshot, restart: Some(restart), timeout_start: Some(bounded(within)), ..program }, Attempts::Unlimited)
        }
    };
    let network = (id.scope == Scope::System).then(|| UnitName::new("network-online", UnitType::Target));
    let earlier = after.iter().map(|name| UnitName::new(name, UnitType::Service)).chain(network).collect::<BTreeSet<_>>();
    let (start_limit_burst, start_limit_interval) = match attempts {
        Attempts::Unlimited => (None, Limit::At(Duration::ZERO)),
        Attempts::Count(count) => (Some(count), Limit::Infinity),
    };
    let options = UnitOptions { wants: earlier.clone(), after: earlier, start_limit_interval: Some(start_limit_interval), start_limit_burst, .. };
    let path = manager.unit_path(id, *start);
    let activated = trigger.schedule().map_or_else(|| path.clone(), |_| path.with_extension(UnitType::Timer.to_string()));
    let link = (*start == Activation::Automatic).then(|| wants_link(&activated, id.scope));
    let wanted_by = link.iter().map(|_| UnitName::new(install_target(&activated, id.scope), UnitType::Target)).collect();
    let units = match trigger.schedule() {
        Some(schedule) => {
            let timer = Unit { definition: timer_unit(manager, id, &schedule.timing)?.into(), wanted_by, .. };
            vec![(path, Unit { definition: program.into(), options, .. }), (activated.clone(), timer)]
        }
        None => vec![(path, Unit { definition: program.into(), options, wanted_by })],
    };
    let written = units.into_iter().map(|(path, unit)| Ok((path, Entry::File(unit.file().map_err(|value| unsupported(Field::Text, value))?.to_string().into_bytes()))));
    written.chain(environment.map(Ok)).chain(link.map(|link| Ok((link, Entry::Link(activated))))).collect()
}

fn timer_unit(manager: &ServiceManager, id: &ServiceId, timing: &Timing) -> Result<TimerUnit, ServiceError> {
    let zone = match timing {
        Timing::Calendar { zone, .. } => zone.as_ref().map(|zone| zone.iana_name().ok_or_else(|| manager.unsupported(&id.name, Field::TimeZone, format!("{zone:?}")))).transpose()?,
        Timing::Interval(_) => Some("UTC"),
    };
    let recurrences = timing.entries(&id.name, |recurrence| Some([recurrence])).map_err(|rules| manager.unsupported(&id.name, Field::Schedule, rules))?;
    Ok(TimerUnit {
        name: id.name.clone(),
        on_calendar: recurrences.iter().map(|recurrence| calendar_event(recurrence, zone)).collect(),
        accuracy: recurrences.iter().any(|recurrence| recurrence.seconds != [0]).then_some(Duration::from_micros(1)),
        persistent: Some(true),
        ..
    })
}

fn calendar_event(Recurrence { years, months, days, from_end, weekdays, hours, minutes, seconds }: &Recurrence, zone: Option<&str>) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let [years, months, days, hours, minutes, seconds] = [years, months, days, hours, minutes, seconds].map(|unit| match unit.as_slice() {
        [] => "*".to_owned(),
        values => {
            let runs = values.iter().map(|&value| value..=value).coalesce(|run, next| if run.end() + 1 == *next.start() { Ok(*run.start()..=*next.end()) } else { Err((run, next)) });
            runs.map(|run| [run.start(), run.end()].into_iter().dedup().map(|value| format!("{value:02}")).join("..")).join(",")
        }
    });
    let weekdays = (!weekdays.is_empty()).then(|| weekdays.iter().filter_map(|&day| WEEKDAYS.get(usize::from(day))).join(","));
    let clock = format!("{years}-{months}{}{days} {hours}:{minutes}:{seconds}", if *from_end { '~' } else { '-' });
    iter::chain(weekdays.as_deref(), [clock.as_str()]).chain(zone).join(" ")
}

// --- [ENVIRONMENT]

fn environment_file(variables: BTreeMap<impl AsRef<str>, impl AsRef<str>>) -> String {
    variables.into_iter().format_with("", |(key, value), write| write(&format_args!("{}=\"{}\"\n", key.as_ref(), value.as_ref().replace('\\', r"\\").replace('"', r#"\""#)))).to_string()
}

// --- [DECODING]

pub(crate) fn command_words(unit: &[u8]) -> Option<BTreeSet<String>> {
    let UnitFile(directives) = str::from_utf8(unit).ok()?.into();
    let commands = directives.iter().filter(|directive| directive.name.starts_with("Exec")).map(|directive| command_arguments(&directive.value));
    let words = commands.collect::<Option<Vec<_>>>()?.into_iter().flatten().collect::<BTreeSet<_>>();
    (!words.is_empty()).then_some(words)
}

fn command_arguments(value: &str) -> Option<Vec<String>> {
    let mut reader = serde_json::Deserializer::from_str(value.strip_prefix(':')?);
    let words = iter::from_fn(|| reader.end().is_err().then(|| String::deserialize(&mut reader)));
    let words = words.map(|word| Some(word.ok()?.replace("%%", "%"))).collect::<Option<Vec<_>>>()?;
    (command_line(&words) == value).then_some(words)
}
