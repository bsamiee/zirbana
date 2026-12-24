use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};

use super::{Systemd, TIMERS_TARGET, calendar, login_target};
use crate::errors::{Field, ServiceError};
use crate::manager::{InitSystem, ServiceManager};
use crate::readiness::Readiness;
use crate::schedule::{Schedule, ScheduledService};
use crate::service::{Attempts, File, FileKind, Limits, Restart, Service, ServiceId, Start, Stop};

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
    Escaped(bool),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WRITING]

pub(super) fn service(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, File>, ServiceError> {
    let Service { id: id @ ServiceId { name, scope }, program, arguments, upload: _, environment, working_directory, user, limits, after, start, restart, attempts, readiness, stop } = service;
    let Limits { memory, cpus, open_files } = limits;
    let Stop { signal, within } = stop;
    let held = manager.environment_path(id);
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
            ("Type=exec".to_owned(), Some(format!("ExecStartPost=:{}\nTimeoutStartSec={deadline}us", line(checker, options))))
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
        Some(format!("ExecStart=:{}", line(&program, arguments))),
        gate,
        Some(format!("EnvironmentFile={}", path(&held)?)),
        Some(format!("WorkingDirectory={}", path(working_directory.as_deref().unwrap_or(&manager.folders(*scope).working))?)),
        user.map(|user| format!("User={user}")),
        memory.map(|bytes| format!("MemoryMax={bytes}")),
        cpus.map(|cpus| format!("CPUQuota={}%", u32::from(cpus.get()) * 100)),
        open_files.map(|files| format!("LimitNOFILE={files}")),
        Some("StandardOutput=journal\nStandardError=journal".to_owned()),
        Some(format!("Restart={restarted}")),
        signal.map(|signal| format!("KillSignal=SIG{signal}")),
        Some(format!("TimeoutStopSec={}", seconds(*within))),
    ];
    let installed = match start {
        Start::Manual => None,
        Start::Boot | Start::Login => Some(format!("[Install]\nWantedBy={}\n", login_target(*scope))),
    };
    let sections = [Some(format!("[Unit]\n{}\n", ordered.chain([attempted]).join("\n"))), Some(format!("[Service]\n{}\n", settings.into_iter().flatten().format("\n"))), installed];
    let unit = File { kind: FileKind::Service, bytes: sections.into_iter().flatten().join("\n").into_bytes() };
    Ok(BTreeMap::from([(manager.unit_path(id, *start), unit), (held, variables(environment))]))
}

pub(super) fn schedule(manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, File>, ServiceError> {
    let ScheduledService { id: id @ ServiceId { name, scope: _ }, schedule, program, arguments, environment, working_directory, background } = scheduled;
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
    let held = (!environment.is_empty()).then(|| (manager.environment_path(id), variables(environment)));
    let stated = |key: &str, path: &Path| directive(manager, name, &manager.text(name, path)?).map(|path| format!("{key}={path}\n"));
    let options = [
        held.as_ref().map(|(path, _)| stated("EnvironmentFile", path)).transpose()?,
        working_directory.as_deref().map(|path| stated("WorkingDirectory", path)).transpose()?,
        background.then(|| "Nice=1\nIOSchedulingClass=idle\n".to_owned()),
    ];
    let [timer, service, _] = super::timer_paths(manager, id);
    let units = [
        (timer, File { kind: FileKind::Timer, bytes: format!("[Timer]\n{timing}\n[Install]\nWantedBy={TIMERS_TARGET}\n").into_bytes() }),
        (service, File { kind: FileKind::Service, bytes: format!("[Service]\nType=oneshot\nExecStart=:{}\n{}", line(program, arguments), options.into_iter().flatten().format("")).into_bytes() }),
    ];
    Ok(units.into_iter().chain(held).collect())
}

fn variables(environment: &BTreeMap<String, String>) -> File {
    let stated = environment.iter().map(|(key, value)| (key.as_str(), value.as_str()));
    let variables = iter::chain([("PATH", Systemd.default_path())], stated).collect::<BTreeMap<_, _>>();
    let lines = variables.into_iter().format_with("", |(key, value), emit| emit(&format_args!("{key}={}\n", word(value, Position::Variable))));
    File { kind: FileKind::Environment, bytes: lines.to_string().into_bytes() }
}

fn line(program: &str, arguments: &[String]) -> String { iter::chain([word(program, Position::Program)], arguments.iter().map(|argument| word(argument, Position::Argument))).join(" ") }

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
    let safe = text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_./:@+,=-".contains(&byte));
    match (position, text.is_empty(), safe) {
        (Position::Argument, true, _) => r#""""#.to_owned(),
        (Position::Program | Position::Variable, true, _) | (Position::Program | Position::Argument | Position::Variable, false, true) => text.to_owned(),
        (Position::Program | Position::Argument | Position::Variable, false, false) => format!(r#""{escaped}""#),
    }
}

// --- [READING]

pub(super) fn command(unit: &str) -> Option<BTreeSet<String>> {
    const WHITESPACE: [char; 4] = [' ', '\t', '\n', '\r'];
    fn unquoted(line: &str) -> Option<Vec<String>> {
        let line = line.trim_start_matches(['@', '-', ':', '+', '!']);
        let (quote, word, mut words) = line.chars().fold((Quote::Out, None::<String>, Vec::new()), |(quote, mut word, mut words), character| {
            let (next, letter) = match (quote, character) {
                (Quote::Out, ' ' | '\t') => {
                    words.extend(word.take());
                    return (Quote::Out, None, words);
                }
                (Quote::Out, '"') => (Quote::In, None),
                (Quote::In, '"') => (Quote::Out, None),
                (Quote::In, '\\') => (Quote::Escaped(true), None),
                (Quote::Out, '\\') => (Quote::Escaped(false), None),
                (Quote::Escaped(true), 'n') => (Quote::In, Some('\n')),
                (Quote::Escaped(true), 'r') => (Quote::In, Some('\r')),
                (Quote::Escaped(quoted), other) => (if quoted { Quote::In } else { Quote::Out }, Some(other)),
                (Quote::In | Quote::Out, other) => (quote, Some(other)),
            };
            word.get_or_insert_default().extend(letter);
            (next, word, words)
        });
        matches!(quote, Quote::Out).then(|| {
            words.extend(word);
            words.into_iter().map(|argument| argument.replace("%%", "%")).collect()
        })
    }
    let mut pending = String::new();
    let mut physical = unit.lines().filter(|line| !line.trim_start_matches(WHITESPACE).starts_with(['#', ';']));
    let (_, words) = physical.try_fold((false, BTreeSet::new()), |(service, mut words), segment| {
        pending.push_str(segment);
        if continued(&pending) {
            pending.replace_range(pending.len() - 1.., " ");
            return Some((service, words));
        }
        let joined = mem::take(&mut pending);
        let line = joined.trim_matches(WHITESPACE);
        let next = match line.strip_prefix('[').and_then(|header| header.strip_suffix(']')) {
            Some(header) => header == "Service",
            None => {
                let directive = line.split_once('=').filter(|(key, _)| service && matches!(key.trim_end_matches(WHITESPACE), "ExecStart" | "ExecStartPost"));
                if let Some((_, value)) = directive {
                    words.extend(unquoted(value.trim_start_matches(WHITESPACE))?);
                }
                service
            }
        };
        Some((next, words))
    })?;
    pending.is_empty().then_some(words)
}

fn continued(line: &str) -> bool { !line.bytes().rev().take_while(|&byte| byte == b'\\').count().is_multiple_of(2) }
