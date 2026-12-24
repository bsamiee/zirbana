use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};
use zirbana_machine::files::Entry;

use crate::errors::{Field, ServiceError};
use crate::manager::ServiceManager;
use crate::schedule::{Recurrence, Schedule};
use crate::service::{FileKind, Readiness, Service, ServiceId};
use crate::supervision::{Attempts, Limits, Restart, Scope, Start, Stop};

pub(crate) mod bus;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WRITING]

pub(crate) fn service(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    let Service { id, arguments, user, limits: Limits { memory, cpus, files }, after, start, schedule, background, restart, attempts, readiness, stop, .. } = service;
    let Stop { signal, within } = stop;
    let (program, folder) = manager.execution(service)?;
    let stated = |key: &str, value: &str| directive(manager, id, value).map(|value| format!("{key}={value}"));
    let held = manager.variables(service).map(|variables| (manager.state_path(id, "env"), quoted(variables)));
    let activation = schedule.as_ref().map(|schedule| timer(manager, id, schedule)).transpose()?;
    let gate = match readiness {
        _ if schedule.is_some() => "Type=oneshot".to_owned(),
        Some(Readiness::Notify { within: ready }) => format!("Type=notify\nTimeoutStartSec={}", seconds(*ready)),
        Some(Readiness::Check { within: ready, runner, .. }) if let [checker, options @ ..] = runner.as_slice() =>
            format!("Type=exec\nExecStartPost=:{}\nTimeoutStartSec={}us", line(manager, id, checker, options)?, microseconds(ready.saturating_add(*within))),
        Some(Readiness::Check { .. }) | None => "Type=exec".to_owned(),
    };
    let ordered = after.iter().map(|before| format!("After={before}.service\nWants={before}.service"));
    let attempted = match attempts {
        Attempts::Unlimited => "StartLimitIntervalSec=0".to_owned(),
        Attempts::Count(count) => format!("StartLimitBurst={count}\nStartLimitIntervalSec=infinity"),
    };
    let settings = [
        Some(gate),
        Some(format!("ExecStart=:{}", line(manager, id, &program, arguments)?)),
        held.as_ref().map(|(path, _)| stated("EnvironmentFile", &manager.text(&id.name, path)?)).transpose()?,
        folder.map(|folder| stated("WorkingDirectory", &folder)).transpose()?,
        user.as_ref().map(|user| stated("User", user)).transpose()?,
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
        Some(format!("TimeoutStopSec={}", seconds(*within))),
    ];
    let unit = manager.unit_path(id, *start);
    let activated = if schedule.is_some() { unit.with_extension("timer") } else { unit.clone() };
    let enabled = (*start != Start::Manual).then(|| link(&activated, id.scope));
    let install = if enabled.is_some() { format!("\n[Install]\nWantedBy={}\n", target(&activated, id.scope)) } else { String::new() };
    let run = format!("[Unit]\n{}\n\n[Service]\n{}\n", ordered.chain([attempted]).format("\n"), settings.into_iter().flatten().format("\n"));
    let units = match activation {
        Some(timing) => vec![(unit, run), (activated.clone(), format!("[Timer]\n{timing}{install}"))],
        None => vec![(unit, format!("{run}{install}"))],
    };
    let written = units.into_iter().map(|(path, text)| (path, Entry::File(text.into_bytes())));
    Ok(written.chain(held).chain(enabled.map(|link| (link, Entry::Link(activated)))).collect())
}

fn timer(manager: &ServiceManager, id: &ServiceId, schedule: &Schedule) -> Result<String, ServiceError> {
    let zone = match schedule {
        Schedule::Calendar { zone, .. } => zone.as_ref().map(|zone| zone.iana_name().ok_or_else(|| manager.unsupported(&id.name, Field::TimeZone, format!("{zone:?}")))).transpose()?,
        Schedule::Interval(_) => Some("UTC"),
    };
    Ok(match schedule.timing(manager, &id.name, |recurrence| Some([recurrence]))? {
        Either::Left(recurrences) => {
            let accuracy = if recurrences.iter().all(|recurrence| recurrence.seconds == [0]) { "" } else { "AccuracySec=1us\n" };
            format!("{}{accuracy}Persistent=true\n", recurrences.iter().format_with("", |recurrence, write| write(&format_args!("OnCalendar={}\n", event(recurrence, zone)))))
        }
        Either::Right(every) => format!("OnActiveSec={0}us\nOnUnitActiveSec={0}us\nAccuracySec=1us\n", microseconds(every)),
    })
}

pub(crate) fn link(unit: &Path, scope: Scope) -> PathBuf { unit.with_file_name(format!("{}.wants", target(unit, scope))).join(unit.file_name().unwrap_or_default()) }

fn target(unit: &Path, scope: Scope) -> &'static str {
    match (FileKind::of(unit), scope) {
        (Some(FileKind::Timer), _) => "timers.target",
        (_, Scope::User) => "default.target",
        (_, Scope::System) => "multi-user.target",
    }
}

fn event(Recurrence { years, months, days, from_end, weekdays, hours, minutes, seconds }: &Recurrence, zone: Option<&str>) -> String {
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

const fn seconds(within: Duration) -> u128 { within.as_nanos().div_ceil(Duration::from_secs(1).as_nanos()) }

const fn microseconds(within: Duration) -> u128 { within.as_nanos().div_ceil(Duration::from_micros(1).as_nanos()) }

// --- [QUOTING]

fn quoted(variables: BTreeMap<&str, &str>) -> Entry {
    let lines = variables.into_iter().map(|(key, value)| match value {
        plain if plain.chars().all(is_plain) => format!("{key}={plain}\n"),
        spaced => format!("{key}=\"{}\"\n", spaced.replace('\\', r"\\").replace('"', r#"\""#)),
    });
    Entry::File(lines.collect::<String>().into_bytes())
}

fn directive(manager: &ServiceManager, id: &ServiceId, value: &str) -> Result<String, ServiceError> {
    (!is_continued(value) && !value.contains(['\n', '\r', '\0'])).then(|| value.replace('%', "%%")).ok_or_else(|| manager.unsupported(&id.name, Field::Text, value.to_owned()))
}

fn line(manager: &ServiceManager, id: &ServiceId, program: &str, arguments: &[String]) -> Result<String, ServiceError> {
    let invalid = (!is_executable(program)).then_some(program).or_else(|| arguments.iter().any(|argument| argument.contains('\0')).then_some("argument containing NUL"));
    invalid.map_or_else(|| Ok(iter::once(program).chain(arguments.iter().map(String::as_str)).map(word).join(" ")), |found| Err(manager.unsupported(&id.name, Field::Text, found.to_owned())))
}

fn word(text: &str) -> String {
    let plain = !text.is_empty() && text.chars().all(is_plain);
    if plain { text.to_owned() } else { serde_json::Value::from(text).to_string().replace('%', "%%") }
}

fn words(value: &str) -> Option<Vec<String>> {
    let literal = value.strip_prefix("+:").or_else(|| value.strip_prefix(':')).or_else(|| (!value.contains('$')).then_some(value))?;
    let mut rest = literal;
    let words = iter::from_fn(|| {
        let quoted = rest.match_indices('"').skip(1).find_map(|(end, _)| {
            let (word, after) = rest.split_at(end + 1);
            Some((word.parse::<serde_json::Value>().ok()?.as_str()?.replace("%%", "%"), after))
        });
        let (word, after) = quoted.or_else(|| rest.split_once(' ').or_else(|| (!rest.is_empty()).then_some((rest, ""))).map(|(word, after)| (word.to_owned(), after)))?;
        rest = after.trim_ascii_start();
        Some(word)
    });
    let words = words.collect::<Vec<_>>();
    (words.iter().map(|text| word(text)).join(" ") == literal && is_executable(words.first()?)).then_some(words)
}

pub(crate) fn command(unit: &[u8]) -> Option<BTreeSet<String>> {
    let mut service = false;
    let lines = str::from_utf8(unit).ok()?.lines().map(str::trim_ascii).filter(|line| !line.starts_with(['#', ';']));
    let stated = lines.map(|line| match line.split_once('=') {
        _ if is_continued(line) || line.contains('\0') => None,
        _ if line.starts_with('[') => {
            service = line == "[Service]";
            Some(Vec::new())
        }
        Some((key, value)) if service && key.starts_with("Exec") => matches!(key.trim_ascii_end(), "ExecStart" | "ExecStartPost").then(|| words(value.trim_ascii_start()))?,
        _ => Some(Vec::new()),
    });
    let words = stated.collect::<Option<Vec<_>>>()?.into_iter().flatten().collect::<BTreeSet<_>>();
    (!words.is_empty()).then_some(words)
}

fn is_executable(program: &str) -> bool {
    (program.starts_with('/') || !program.contains('/'))
        && !program.ends_with('/')
        && !program.starts_with(['-', '@', '+', '!', '|'])
        && !program.contains(char::is_control)
        && Path::new(program).file_name().is_some()
}

const fn is_plain(character: char) -> bool { character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '/' | ':' | '@' | '+' | ',' | '=' | '-') }

fn is_continued(line: &str) -> bool { !line.bytes().rev().take_while(|&byte| byte == b'\\').count().is_multiple_of(2) }
