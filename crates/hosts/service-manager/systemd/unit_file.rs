use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};
use zirbana_machine::files::Entry;

use super::{Systemd, TIMERS_TARGET, calendar, login_target};
use crate::errors::{Field, ServiceError};
use crate::manager::{InitSystem, ServiceManager};
use crate::schedule::{Schedule, ScheduledService};
use crate::service::{Readiness, Service, ServiceId};
use crate::supervision::{Attempts, Limits, Restart, Start, Stop};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Position {
    Program,
    Argument,
    Variable,
}

#[derive(Clone, Copy)]
enum Quote {
    Out,
    In,
    End,
    Escaped,
    Specifier,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WRITING]

pub(super) fn service(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    let Service { id: id @ ServiceId { name, scope }, program, arguments, upload: _, environment, working_directory, user, limits, logs: _, after, start, restart, attempts, readiness, stop } =
        service;
    let Limits { memory, cpus, files } = limits;
    let Stop { signal, within } = stop;
    let held = manager.state_path(id, "env");
    let path = |path: &Path| directive(manager, name, &manager.text(name, path)?);
    let user = user.as_ref().map(|user| directive(manager, name, user)).transpose()?;
    let program = manager.upload(service).map_or_else(|| Ok(program.clone()), |(copy, _)| manager.text(name, &copy))?;
    let ordered = after.iter().flat_map(|before| ["After", "Wants"].map(|key| format!("{key}={before}.service")));
    let attempted = match attempts {
        Attempts::Unlimited => "StartLimitIntervalSec=0".to_owned(),
        Attempts::Count(count) => format!("StartLimitBurst={count}\nStartLimitIntervalSec=infinity"),
    };
    let (kind, gate) = match readiness {
        Some(Readiness::Notify { within: ready_within }) => (format!("Type=notify\nTimeoutStartSec={}", seconds(*ready_within)), None),
        Some(Readiness::Check { within: ready_within, runner, .. }) if let [checker, options @ ..] = runner.as_slice() => {
            let deadline = microseconds(ready_within.saturating_add(*within));
            ("Type=exec".to_owned(), Some(format!("ExecStartPost=:{}\nTimeoutStartSec={deadline}us", line(manager, name, checker, options)?)))
        }
        Some(Readiness::Check { .. }) | None => ("Type=exec".to_owned(), None),
    };
    let restarted = match restart {
        Restart::Never => "no",
        Restart::OnFailure => "on-failure",
        Restart::Always => "always",
    };
    let settings = [
        Some(kind),
        Some(format!("ExecStart=:{}", line(manager, name, &program, arguments)?)),
        gate,
        Some(format!("EnvironmentFile={}", path(&held)?)),
        Some(format!("WorkingDirectory={}", path(working_directory.as_deref().unwrap_or(&manager.folders(*scope).working))?)),
        user.map(|user| format!("User={user}")),
        memory.map(|bytes| format!("MemoryMax={bytes}")),
        cpus.map(|cpus| format!("CPUQuota={}%", u32::from(cpus.get()) * 100)),
        files.map(|files| format!("LimitNOFILE={files}")),
        Some("StandardOutput=journal\nStandardError=journal".to_owned()),
        Some(format!("Restart={restarted}")),
        (*restart != Restart::Never).then(|| "RestartSec=1s\nRestartSteps=5\nRestartMaxDelaySec=32s".to_owned()),
        signal.map(|signal| format!("KillSignal=SIG{signal}")),
        Some(format!("TimeoutStopSec={}", seconds(*within))),
    ];
    let installed = match start {
        Start::Manual => None,
        Start::Boot | Start::Login => Some(format!("[Install]\nWantedBy={}\n", login_target(*scope))),
    };
    let sections = [Some(format!("[Unit]\n{}\n", ordered.chain([attempted]).join("\n"))), Some(format!("[Service]\n{}\n", settings.into_iter().flatten().format("\n"))), installed];
    let unit = manager.unit_path(id, *start);
    let link = Systemd.enablement(manager, id, false).filter(|_| *start != Start::Manual).map(|link| (link, Entry::Link(unit.clone())));
    Ok([(unit, Entry::File(sections.into_iter().flatten().join("\n").into_bytes())), (held, variables(environment))].into_iter().chain(link).collect())
}

pub(super) fn schedule(manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    let ScheduledService { id: id @ ServiceId { name, .. }, schedule, program, arguments, environment, working_directory, background } = scheduled;
    let zone = match schedule {
        Schedule::Calendar { zone, .. } => zone.as_ref().map(|zone| zone.iana_name().ok_or_else(|| manager.unsupported(name, Field::TimeZone, format!("{zone:?}")))).transpose()?,
        Schedule::Interval(_) => Some("UTC"),
    };
    let timing = match scheduled.timing(manager, |recurrence| Some([recurrence]))? {
        Either::Left(recurrences) => {
            let accuracy = recurrences.iter().any(|recurrence| recurrence.seconds != [0]).then_some("AccuracySec=1us\n");
            let events = recurrences.iter().map(|recurrence| format!("OnCalendar={}\n", calendar::event(recurrence, zone)));
            events.chain(accuracy.map(str::to_owned)).chain(["Persistent=true\n".to_owned()]).collect()
        }
        Either::Right(every) => format!("OnActiveSec={0}us\nOnUnitActiveSec={0}us\nAccuracySec=1us\n", microseconds(every)),
    };
    let held = (!environment.is_empty()).then(|| (manager.state_path(id, "env"), variables(environment)));
    let stated = |key: &str, path: &Path| directive(manager, name, &manager.text(name, path)?).map(|path| format!("{key}={path}\n"));
    let options = [
        held.as_ref().map(|(path, _)| stated("EnvironmentFile", path)).transpose()?,
        working_directory.as_deref().map(|path| stated("WorkingDirectory", path)).transpose()?,
        background.then(|| "Nice=1\nIOSchedulingClass=idle\n".to_owned()),
    ];
    let service = manager.unit_path(id, Start::Boot);
    let timer = service.with_extension("timer");
    let link = Systemd.enablement(manager, id, true).map(|link| (link, Entry::Link(timer.clone())));
    let run = format!("[Service]\nType=oneshot\nExecStart=:{}\n{}", line(manager, name, program, arguments)?, options.into_iter().flatten().format(""));
    let units = [(timer, format!("[Timer]\n{timing}\n[Install]\nWantedBy={TIMERS_TARGET}\n")), (service, run)];
    Ok(units.into_iter().map(|(path, unit)| (path, Entry::File(unit.into_bytes()))).chain(link).chain(held).collect())
}

fn variables(environment: &BTreeMap<String, String>) -> Entry {
    let stated = environment.iter().map(|(key, value)| (key.as_str(), value.as_str()));
    let variables = iter::chain([("PATH", Systemd.default_path())], stated).collect::<BTreeMap<_, _>>();
    let lines = variables.into_iter().format_with("", |(key, value), emit| emit(&format_args!("{key}={}\n", word(value, Position::Variable))));
    Entry::File(lines.to_string().into_bytes())
}

fn line(manager: &ServiceManager, name: &str, program: &str, arguments: &[String]) -> Result<String, ServiceError> {
    let invalid = (!executable(program)).then_some(program).or_else(|| arguments.iter().any(|argument| argument.contains('\0')).then_some("argument containing NUL"));
    invalid.map_or_else(
        || Ok(iter::chain([word(program, Position::Program)], arguments.iter().map(|argument| word(argument, Position::Argument))).join(" ")),
        |found| Err(manager.unsupported(name, Field::Text, found.to_owned())),
    )
}

fn seconds(within: core::time::Duration) -> u64 { within.as_secs() + u64::from(within.subsec_nanos() > 0) }

const fn microseconds(within: core::time::Duration) -> u128 { within.as_nanos().div_ceil(core::time::Duration::from_micros(1).as_nanos()) }

fn directive(manager: &ServiceManager, name: &str, value: &str) -> Result<String, ServiceError> {
    (!continued(value) && !value.contains(['\n', '\r', '\0'])).then(|| value.replace('%', "%%")).ok_or_else(|| manager.unsupported(name, Field::Text, value.to_owned()))
}

fn word(text: &str, position: Position) -> String {
    let escaped = text.chars().format_with("", |character, write| match (position, character) {
        (Position::Program | Position::Argument | Position::Variable, '\\') => write(&r"\\"),
        (Position::Program | Position::Argument | Position::Variable, '"') => write(&r#"\""#),
        (Position::Argument, '\n') => write(&r"\n"),
        (Position::Argument, '\r') => write(&r"\r"),
        (Position::Program | Position::Argument, '%') => write(&"%%"),
        (Position::Program | Position::Argument | Position::Variable, other) => write(&other),
    });
    let safe = text.chars().all(plain);
    match (position, text.is_empty(), safe) {
        (Position::Argument, true, _) => r#""""#.to_owned(),
        (Position::Program | Position::Variable, true, _) | (Position::Program | Position::Argument | Position::Variable, false, true) => text.to_owned(),
        (Position::Program | Position::Argument | Position::Variable, false, false) => format!(r#""{escaped}""#),
    }
}

// --- [READING]

pub(super) fn command(unit: &str) -> Option<BTreeSet<String>> {
    let mut service = false;
    let mut words = BTreeSet::new();
    for line in unit.lines().map(str::trim_ascii).filter(|line| !line.is_empty() && !line.starts_with(['#', ';'])) {
        match line {
            line if continued(line) || line.contains('\0') => return None,
            line if let Some(section) = line.strip_prefix('[') => service = section.strip_suffix(']')? == "Service",
            line if service && let Some((key, value)) = line.split_once('=') => match key.trim_ascii_end() {
                "ExecStart" | "ExecStartPost" => words.extend(command_words(value.trim_ascii_start())?),
                key if key.starts_with("Exec") => return None,
                _ => (),
            },
            _ => (),
        }
    }
    (!words.is_empty()).then_some(words)
}

fn command_words(value: &str) -> Option<Vec<String>> {
    let literal = value.strip_prefix("+:").or_else(|| value.strip_prefix(':'));
    let text = literal.or_else(|| (!value.contains('$')).then_some(value))?;
    let mut quote = Quote::Out;
    let mut current = None::<String>;
    let mut words = Vec::new();
    for letter in text.chars() {
        let (next, decoded) = match (quote, letter) {
            (Quote::Out | Quote::End, ' ' | '\t') => {
                words.extend(current.take());
                quote = Quote::Out;
                continue;
            }
            (Quote::Out, '"') if current.is_none() => (Quote::In, None),
            (Quote::Out, candidate) if plain(candidate) => (Quote::Out, Some(candidate)),
            (Quote::In, '"') => (Quote::End, None),
            (Quote::In, '\\') => (Quote::Escaped, None),
            (Quote::In, '%') => (Quote::Specifier, None),
            (Quote::Escaped, 'n') => (Quote::In, Some('\n')),
            (Quote::Escaped, 'r') => (Quote::In, Some('\r')),
            (Quote::In, character) | (Quote::Escaped, character @ ('"' | '\\')) | (Quote::Specifier, character @ '%') => (Quote::In, Some(character)),
            _ => return None,
        };
        current.get_or_insert_default().extend(decoded);
        quote = next;
    }
    words.extend(current);
    (matches!(quote, Quote::Out | Quote::End) && executable(words.first()?)).then_some(words)
}

fn executable(program: &str) -> bool {
    (program.starts_with('/') || !program.contains('/'))
        && !program.ends_with('/')
        && !program.starts_with(['-', '@', '+', '!', '|'])
        && !program.contains(char::is_control)
        && Path::new(program).file_name().is_some()
}

const fn plain(character: char) -> bool { character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '/' | ':' | '@' | '+' | ',' | '=' | '-') }

fn continued(line: &str) -> bool { !line.bytes().rev().take_while(|&byte| byte == b'\\').count().is_multiple_of(2) }
