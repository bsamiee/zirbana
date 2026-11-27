use core::num::{NonZero, ParseIntError};
use core::{iter, mem};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use itertools::Itertools as _;
use zirbana_document::{CommandLine, Daemon, Limits, Logs, Program};
use zirbana_resolver::Keep;
use zirbana_types::{Attempts, Os, Ready, Restart, Scope, Size, Start, Stop};

use super::{folder, path, text};
use crate::PlanError;
use crate::tend::MINUTES;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Position {
    Program,
    Argument,
    Variable,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const SECTION: &str = "X-Zirbana";
const KEY: &str = "LogsMaxSize";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn unit(program: &Program, daemon: &Daemon<Keep, Scope>, after: impl Iterator<Item = String>, variables: &str, log: &str, cwd: &str) -> Result<String, PlanError> {
    let Daemon {
        id: _,
        command: CommandLine { program: _, arguments },
        binary: _,
        scope,
        env: _,
        cwd: _,
        user,
        limits: Limits { memory, cpus, files },
        after: _,
        logs: Logs { max_size: Size(rotated) },
        keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within } },
        on: (),
    } = daemon;
    let directive = |value: &str| (!continued(value) && !value.contains(['\n', '\r', '\0'])).then(|| value.replace('%', "%%")).ok_or_else(|| PlanError::Broken { value: value.to_owned() });
    let (variables, log, cwd, user) = (directive(variables)?, directive(log)?, directive(cwd)?, user.as_ref().map(|user| directive(user.as_ref())).transpose()?);
    let line = iter::chain([word(program.as_ref(), Position::Program)], arguments.iter().map(|argument| word(argument, Position::Argument))).format(" ");
    let ordered = after.flat_map(|before| [format!("After={before}.service"), format!("Wants={before}.service")]);
    let attempted = match attempts {
        Attempts::Unlimited => "StartLimitIntervalSec=0".to_owned(),
        Attempts::Count(count) => format!("StartLimitBurst={count}\nStartLimitIntervalSec=infinity"),
    };
    let kind = match ready {
        Some(Ready::Notify) => format!("Type=notify\nTimeoutStartSec={}", Ready::within().seconds()),
        Some(Ready::Http(_) | Ready::Tcp(_) | Ready::Exec(_)) | None => "Type=exec".to_owned(),
    };
    let restarted = match restart {
        Restart::Never => "Restart=no".to_owned(),
        Restart::OnFailure | Restart::Always => format!("Restart={restart}"),
    };
    let service = [
        Some(kind),
        Some(format!("ExecStart=:{line}")),
        Some(format!("EnvironmentFile={variables}")),
        Some(format!("WorkingDirectory={cwd}")),
        user.map(|user| format!("User={user}")),
        memory.map(|Size(bytes)| format!("MemoryMax={bytes}")),
        cpus.map(|cpus| format!("CPUQuota={}%", u32::from(cpus.get()) * 100)),
        files.map(|files| format!("LimitNOFILE={files}")),
        Some(format!("StandardOutput=append:{log}\nStandardError=append:{log}")),
        Some(restarted),
        Some("RestartSec=100ms\nRestartSteps=10\nRestartMaxDelaySec=1min".to_owned()),
        signal.map(|signal| format!("KillSignal=SIG{signal}")),
        Some(format!("TimeoutStopSec={}", within.seconds())),
    ];
    let installed = match start {
        Start::Manual => None,
        Start::Boot | Start::Login => Some(format!("[Install]\nWantedBy={}\n", target(*scope))),
    };
    let sections = [
        Some(format!("[Unit]\n{}\n", iter::chain(ordered, [attempted]).format("\n"))),
        Some(format!("[Service]\n{}\n", service.into_iter().flatten().format("\n"))),
        installed,
        Some(format!("[{SECTION}]\n{KEY}={rotated}\n")),
    ];
    Ok(sections.into_iter().flatten().join("\n"))
}

pub(super) fn limit(unit: &str) -> Option<Size> {
    const WHITESPACE: [char; 4] = [' ', '\t', '\n', '\r'];
    let physical = unit.lines().filter(|line| !line.trim_start_matches(WHITESPACE).starts_with(['#', ';']));
    let logical = physical.scan(String::new(), |pending, line| {
        pending.push_str(line);
        let joining = continued(pending);
        if joining {
            pending.replace_range(pending.len() - 1.., " ");
        }
        Some((!joining).then(|| mem::take(pending)))
    });
    let (_, stated) = logical.flatten().fold((false, None), |(within, stated), joined| {
        let line = joined.trim_matches(WHITESPACE);
        match (line.strip_prefix('[').and_then(|header| header.strip_suffix(']')), line.split_once('=')) {
            (Some(section), _) => (section == SECTION, stated),
            (None, Some((key, value))) if within && key.trim_end_matches(WHITESPACE) == KEY => (within, Some(value.trim_start_matches(WHITESPACE).to_owned())),
            (None, Some(_) | None) => (within, stated),
        }
    });
    match stated.map(|text| text.parse::<NonZero<u64>>()) {
        Some(Ok(bytes)) => Some(Size(bytes)),
        Some(Err(ParseIntError { .. })) | None => None,
    }
}

pub(super) fn environment(daemon: &Daemon<Keep, Scope>) -> String {
    let variables = iter::chain([("PATH", path(Os::Linux))], daemon.env.iter().map(|(key, value)| (key.as_ref(), value.as_str()))).collect::<BTreeMap<_, _>>();
    variables.into_iter().format_with("", |(key, value), line| line(&format_args!("{key}={}\n", word(value, Position::Variable)))).to_string()
}

pub(super) fn link(os: Os, scope: Scope, home: &Path, name: &str) -> Option<PathBuf> {
    match os {
        Os::Linux => Some(folder(os, scope, home).join(format!("{}.wants/{name}.service", target(scope)))),
        Os::Macos => None,
    }
}

pub(super) fn timer<'line>(folder: &Path, name: &str, scope: Scope, tended: impl Iterator<Item = &'line str>) -> Result<BTreeMap<PathBuf, Vec<u8>>, PlanError> {
    const WRAPPER: &str = r#"test -e "$5" || { rm -f "$2" "$3" "$4"; systemctl "$1" stop "$0"; exec systemctl "$1" daemon-reload; }; shift 4; exec "$@""#;
    const TIMERS: &str = "timers.target";
    let unit = format!("{name}.timer");
    let [timer, service] = ["timer", "service"].map(|extension| folder.join(format!("{name}.{extension}")));
    let manager = match scope {
        Scope::User => "--user",
        Scope::System => "--system",
    };
    let removed = [text(timer.clone())?, text(service.clone())?, text(folder.join(format!("{TIMERS}.wants")).join(&unit))?];
    let wrapped = iter::chain(["-c", WRAPPER, &unit, manager], removed.iter().map(String::as_str)).map(|argument| word(argument, Position::Argument));
    let line = iter::chain([word("/bin/sh", Position::Program)], wrapped).chain(tended.map(|argument| word(argument, Position::Argument))).format(" ");
    Ok(BTreeMap::from([
        (timer, format!("[Timer]\nOnCalendar=*:0/{MINUTES}\nPersistent=true\n\n[Install]\nWantedBy={TIMERS}\n").into_bytes()),
        (service, format!("[Service]\nType=oneshot\nExecStart=:{line}\nNice=1\nIOSchedulingClass=idle\n").into_bytes()),
    ]))
}

pub(super) fn names(unit: &str, program: &str) -> bool { unit.contains(&word(program, Position::Program)) }

fn continued(line: &str) -> bool { !line.bytes().rev().take_while(|byte| *byte == b'\\').count().is_multiple_of(2) }

const fn target(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    }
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
