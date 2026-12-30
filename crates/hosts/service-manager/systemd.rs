use core::num::NonZero;
use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::Deserialize;
use zirbana_machine::files::Entry;

use crate::bus::{install_target, wants_link};
use crate::errors::ServiceError;
use crate::manager::ServiceManager;
use crate::schedule::{Recurrence, Timing};
use crate::service::{Activation, Readiness, Service, ServiceId, Trigger};
use crate::supervision::{Attempts, Field, Limits, Reload, Restart, Scope, ServiceReload};
use crate::units::{EnvironmentFile, Exec, IoSchedulingClass, Limit, Percent, ServiceType, ServiceUnit, StandardOutput, TimerUnit, Unit, UnitFile, UnitName, UnitOptions, UnitType, command_line};

// --- [OPERATIONS] ----------------------------------------------------------------------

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
