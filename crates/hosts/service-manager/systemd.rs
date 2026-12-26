use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::Deserialize;
use zirbana_machine::files::Entry;

use crate::errors::{ServiceError, duration};
use crate::manager::ServiceManager;
use crate::schedule::{Recurrence, Schedule, Timing};
use crate::service::{FileKind, Readiness, Service, ServiceId};
use crate::supervision::{Attempts, Field, Limits, Restart, Scope, Start, Stop};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod bus;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [UNITS]

pub(crate) fn render_units(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    let Service { id, arguments, user, limits: Limits { memory, cpus, files }, after, start, schedule, background, restart, attempts, readiness, stop, .. } = service;
    let Stop { signal, within } = stop;
    let (program, folder) = manager.execution(service)?;
    let environment = manager.variables(service).map(|variables| (manager.state_path(id, "env"), environment_file(variables)));
    let timer = schedule.as_ref().map(|schedule| timer_settings(manager, id, &schedule.timing)).transpose()?;
    let startup = match (schedule, readiness) {
        (Some(Schedule { within: run, .. }), _) => format!("Type=oneshot\nTimeoutStartSec={}", duration_setting(*run)),
        (None, Some(Readiness::Notify { within: ready })) => format!("Type=notify\nTimeoutStartSec={}", duration_setting(*ready)),
        (None, Some(Readiness::Check { within: ready, runner, .. })) if let [checker, options @ ..] = runner.as_slice() =>
            format!("Type=exec\nExecStartPost={}\nTimeoutStartSec={}", encode_exec(manager, id, checker, options)?, duration_setting(ready.saturating_add(<Stop>::GRACE))),
        (None, Some(Readiness::Check { .. }) | None) => "Type=exec".to_owned(),
    };
    let network = (id.scope == Scope::System).then(|| "network-online.target".to_owned());
    let ordered = after.iter().map(|before| format!("{before}.service")).chain(network).map(|before| format!("After={before}\nWants={before}"));
    let attempted = match attempts {
        Attempts::Unlimited => "StartLimitIntervalSec=0".to_owned(),
        Attempts::Count(count) => format!("StartLimitBurst={count}\nStartLimitIntervalSec=infinity"),
    };
    let settings = [
        Some(startup),
        Some(format!("ExecStart={}", encode_exec(manager, id, &program, arguments)?)),
        environment.as_ref().map(|(path, _)| directive(manager, id, "EnvironmentFile", &escape_glob(&manager.text(&id.name, path)?))).transpose()?,
        folder.map(|folder| directive(manager, id, "WorkingDirectory", &folder)).transpose()?,
        user.as_ref().map(|user| directive(manager, id, "User", user)).transpose()?,
        memory.map(|bytes| format!("MemoryMax={bytes}")),
        cpus.map(|cpus| format!("CPUQuota={}%", u32::from(cpus.get()) * 100)),
        files.map(|files| format!("LimitNOFILE={files}")),
        background.then(|| "Nice=1\nIOSchedulingClass=idle".to_owned()),
        Some("StandardOutput=journal\nStandardError=journal".to_owned()),
        Some(match restart {
            Restart::Never => "Restart=no".to_owned(),
            Restart::OnFailure | Restart::Always => format!("Restart={restart}\nRestartSec=1s\nRestartSteps=5\nRestartMaxDelaySec=32s"),
        }),
        signal.map(|signal| format!("KillSignal=SIG{signal}")),
        Some(format!("TimeoutStopSec={}", duration_setting(*within))),
    ];
    let unit = manager.unit_path(id, *start);
    let activated = if schedule.is_some() { unit.with_extension("timer") } else { unit.clone() };
    let enabled = (*start != Start::Manual).then(|| wants_link(&activated, id.scope));
    let install = enabled.as_ref().map_or_else(String::new, |_| format!("\n[Install]\nWantedBy={}\n", install_target(&activated, id.scope)));
    let run = format!("[Unit]\n{}\n\n[Service]\n{}\n", ordered.chain([attempted]).format("\n"), settings.into_iter().flatten().format("\n"));
    let units = match timer {
        Some(timing) => vec![(unit, run), (activated.clone(), format!("[Timer]\n{timing}{install}"))],
        None => vec![(unit, format!("{run}{install}"))],
    };
    let written = units.into_iter().map(|(path, text)| (path, Entry::File(text.into_bytes())));
    Ok(written.chain(environment).chain(enabled.map(|link| (link, Entry::Link(activated)))).collect())
}

fn timer_settings(manager: &ServiceManager, id: &ServiceId, timing: &Timing) -> Result<String, ServiceError> {
    let zone = match timing {
        Timing::Calendar { zone, .. } => zone.as_ref().map(|zone| zone.iana_name().ok_or_else(|| manager.unsupported(&id.name, Field::TimeZone, format!("{zone:?}")))).transpose()?,
        Timing::Interval(_) => Some("UTC"),
    };
    let recurrences = timing.calendar_entries(manager, &id.name, |recurrence| Some([recurrence]))?;
    let accuracy = if recurrences.iter().all(|recurrence| recurrence.seconds == [0]) { "" } else { "AccuracySec=1us\n" };
    Ok(format!("{}{accuracy}Persistent=true\n", recurrences.iter().format_with("", |recurrence, write| write(&format_args!("OnCalendar={}\n", calendar_event(recurrence, zone))))))
}

pub(crate) fn wants_link(unit: &Path, scope: Scope) -> PathBuf { unit.with_file_name(format!("{}.wants", install_target(unit, scope))).join(unit.file_name().unwrap_or_default()) }

fn install_target(unit: &Path, scope: Scope) -> &'static str {
    match (FileKind::of(unit), scope) {
        (Some(FileKind::Timer), _) => "timers.target",
        (_, Scope::User) => "default.target",
        (_, Scope::System) => "multi-user.target",
    }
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

fn duration_setting(within: Duration) -> String { duration(Duration::from_micros(u64::try_from(within.as_micros()).unwrap_or(u64::MAX).clamp(1, u64::MAX >> 1))) }

// --- [SERIALIZATION]

fn environment_file(variables: BTreeMap<&str, &str>) -> Entry {
    let lines = variables.into_iter().map(|(key, value)| format!("{key}=\"{}\"\n", value.replace('\\', r"\\").replace('"', r#"\""#)));
    Entry::File(lines.collect::<String>().into_bytes())
}

fn escape_glob(path: &str) -> String { path.chars().flat_map(|character| matches!(character, '*' | '?' | '[' | '\\').then_some('\\').into_iter().chain([character])).collect() }

fn directive(manager: &ServiceManager, id: &ServiceId, key: &str, value: &str) -> Result<String, ServiceError> {
    let is_continued = !value.bytes().rev().take_while(|&byte| byte == b'\\').count().is_multiple_of(2);
    let is_kept = !value.is_empty() && value.trim_ascii() == value && !value.contains(['\n', '\r', '\0']) && !is_continued;
    is_kept.then(|| format!("{key}={}", value.replace('%', "%%"))).ok_or_else(|| manager.unsupported(&id.name, Field::Text, value.to_owned()))
}

fn encode_exec(manager: &ServiceManager, id: &ServiceId, program: &str, arguments: &[String]) -> Result<String, ServiceError> {
    let refused = (!is_executable(program)).then_some(program).or_else(|| arguments.iter().map(String::as_str).find(|argument| argument.contains('\0')));
    refused.map_or_else(|| Ok(command_line(iter::once(program).chain(arguments.iter().map(String::as_str)))), |found| Err(manager.unsupported(&id.name, Field::Text, found.to_owned())))
}

fn command_line(words: impl IntoIterator<Item: AsRef<str>>) -> String {
    format!(":{}", words.into_iter().map(|word| serde_json::Value::from(word.as_ref()).to_string().replace('%', "%%")).format(" "))
}

pub(crate) fn command_words(unit: &[u8]) -> Option<BTreeSet<String>> {
    let lines = str::from_utf8(unit).ok()?.lines().map(str::trim_ascii).filter(|line| line.starts_with("Exec"));
    let stated = lines.map(|line| {
        let (_, value) = line.split_once('=')?;
        let mut reader = serde_json::Deserializer::from_str(value.strip_prefix(':')?);
        let words = iter::from_fn(|| reader.end().is_err().then(|| String::deserialize(&mut reader)));
        let words = words.map(|word| Some(word.ok()?.replace("%%", "%"))).collect::<Option<Vec<_>>>()?;
        (command_line(&words) == value).then_some(words)
    });
    let words = stated.collect::<Option<Vec<_>>>()?.into_iter().flatten().collect::<BTreeSet<_>>();
    (!words.is_empty()).then_some(words)
}

fn is_executable(program: &str) -> bool {
    let (folder, name) = program.rsplit_once('/').unwrap_or(("/", program));
    (folder.is_empty() || folder.starts_with('/'))
        && !matches!(name, "" | "." | "..")
        && !program.starts_with(['-', '@', '+', '!', '|'])
        && !program.contains(|character: char| character.is_ascii_control() || matches!(character, '"' | '\'' | '\\'))
}
