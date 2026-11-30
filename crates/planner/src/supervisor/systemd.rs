use core::num::{NonZero, ParseIntError};
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools as _;
use zirbana_document::{Attempts, CommandLine, Daemon, Limits, Logs, Os, Program, Ready, Restart, Scope, Size, Start, Stop};
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_plan::{HOUSEKEEPING_MINUTES, Keep};

use super::{File, Filed, Kind, filed, folder, text};
use crate::PlannerError;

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
    Escaped,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const SECTION: &str = "X-Zirbana";
const KEY: &str = "LogsMaxSize";
const KEPT: &str = "LogsMaxFiles";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn files(prefix: &str, name: &str, program: &Program, daemon: &Daemon<Keep, Scope>, home: EngineHome<'_>, log: &str, cwd: &str) -> Result<BTreeMap<PathBuf, File>, PlannerError> {
    let Daemon {
        id: _,
        command: CommandLine { program: _, arguments },
        binary: _,
        scope,
        env,
        cwd: _,
        user,
        limits: Limits { memory, cpus, files },
        after,
        logs: Logs { max_size: Size(rotated), max_files },
        keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within } },
        on: (),
    } = daemon;
    let held = kept(home, Own::Environment { name });
    let copy = text(kept(home, Own::Engine { version: env!("CARGO_PKG_VERSION") }))?;
    let directive = |value: &str| (!continued(value) && !value.contains(['\n', '\r', '\0'])).then(|| value.replace('%', "%%")).ok_or_else(|| PlannerError::Broken { value: value.to_owned() });
    let (environment, log, cwd, user) = (directive(&text(held.clone())?)?, directive(log)?, directive(cwd)?, user.as_ref().map(|user| directive(user.as_ref())).transpose()?);
    let line = iter::chain([word(program.as_ref(), Position::Program)], arguments.iter().map(|argument| word(argument, Position::Argument))).format(" ");
    let ordered = after.iter().flat_map(|before| ["After", "Wants"].map(|key| format!("{key}={prefix}{}.service", before.name())));
    let attempted = match attempts {
        Attempts::Unlimited => "StartLimitIntervalSec=0".to_owned(),
        Attempts::Count(count) => format!("StartLimitBurst={count}\nStartLimitIntervalSec=infinity"),
    };
    let (kind, gate) = match ready {
        Some(Ready::Notify) => (format!("Type=notify\nTimeoutStartSec={}", Ready::within().seconds()), None),
        Some(probe @ Ready::Probe { probe: _, within: _ }) => {
            #[expect(clippy::expect_used, reason = "A probe writes text keys over numbers, text, and lists of text, which JSON always holds")]
            let written = serde_json::to_string(probe).expect("a probe as JSON");
            let system = match scope {
                Scope::User => None,
                Scope::System => Some("--system"),
            };
            let words = iter::chain(["probe"], system).chain([name, written.as_str()]).map(|argument| word(argument, Position::Argument));
            let probed = iter::chain([word(&copy, Position::Program)], words).format(" ");
            ("Type=exec".to_owned(), Some(format!("ExecStartPost=+:{probed}\nTimeoutStartSec=infinity")))
        }
        None => ("Type=exec".to_owned(), None),
    };
    let restarted = match restart {
        Restart::Never => "no",
        Restart::OnFailure => "on-failure",
        Restart::Always => "always",
    };
    let service = [
        Some(kind),
        Some(format!("ExecStart=:{line}")),
        gate,
        Some(format!("EnvironmentFile={environment}")),
        Some(format!("WorkingDirectory={cwd}")),
        user.map(|user| format!("User={user}")),
        memory.map(|Size(bytes)| format!("MemoryMax={bytes}")),
        cpus.map(|cpus| format!("CPUQuota={}%", u32::from(cpus.get()) * 100)),
        files.map(|files| format!("LimitNOFILE={files}")),
        Some(format!("StandardOutput=append:{log}\nStandardError=append:{log}")),
        Some(format!("Restart={restarted}")),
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
        Some(format!("[{SECTION}]\n{KEY}={rotated}\n{KEPT}={max_files}\n")),
    ];
    let stated = env.iter().map(|(key, value)| (key.as_ref(), value.as_str()));
    let variables = iter::chain([("PATH", Os::Linux.default_path())], stated).collect::<BTreeMap<_, _>>();
    let variables = variables.into_iter().format_with("", |(key, value), emit| emit(&format_args!("{key}={}\n", word(value, Position::Variable))));
    let unit = filed(Os::Linux, home, name, *start);
    let unit = (unit, File { kind: Kind::Service, bytes: sections.into_iter().flatten().join("\n").into_bytes() });
    Ok(BTreeMap::from([unit, (held, File { kind: Kind::Environment, bytes: variables.to_string().into_bytes() })]))
}

pub(super) fn parsed(unit: &str) -> Filed {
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
    let entries = logical.flatten().scan(String::new(), |section, joined| {
        let line = joined.trim_matches(WHITESPACE);
        let entry = match (line.strip_prefix('[').and_then(|header| header.strip_suffix(']')), line.split_once('=')) {
            (Some(header), _) => {
                header.clone_into(section);
                None
            }
            (None, Some((key, value))) => Some((section.clone(), key.trim_end_matches(WHITESPACE).to_owned(), value.trim_start_matches(WHITESPACE).to_owned())),
            (None, None) => None,
        };
        Some(entry)
    });
    entries.flatten().fold(Filed::default(), |filed, (section, key, value)| match (section.as_str(), key.as_str(), value.parse::<NonZero<u64>>(), value.parse::<NonZero<u32>>()) {
        (SECTION, KEY, Ok(count), _) => Filed { limit: Some(Size(count)), ..filed },
        (SECTION, KEY, Err(ParseIntError { .. }), _) => Filed { limit: None, ..filed },
        (SECTION, KEPT, _, Ok(count)) => Filed { files: Some(count), ..filed },
        (SECTION, KEPT, _, Err(ParseIntError { .. })) => Filed { files: None, ..filed },
        ("Service", "ExecStart" | "ExecStartPost", _, _) => Filed { words: &filed.words | &unquoted(&value), ..filed },
        ("Service", "TimeoutStopSec", Ok(seconds), _) => Filed { stop: Some(Duration::from_secs(seconds.get())), ..filed },
        ("Service", "TimeoutStopSec", Err(ParseIntError { .. }), _) => Filed { stop: None, ..filed },
        (_, _, _, _) => filed,
    })
}

pub(super) fn link(os: Os, home: EngineHome<'_>, name: &str) -> Option<PathBuf> {
    match os {
        Os::Linux => Some(folder(os, home).join(format!("{}.wants/{name}.service", target(home.scope())))),
        Os::Macos => None,
    }
}

pub(super) fn timer<'line>(folder: &Path, name: &str, scope: Scope, tended: impl Iterator<Item = &'line str>) -> Result<BTreeMap<PathBuf, File>, PlannerError> {
    const WRAPPER: &str = r#"test -e "$5" || { rm -f "$2" "$3" "$4"; systemctl "$1" stop "$0"; exec systemctl "$1" daemon-reload; }; shift 4; exec "$@""#;
    const TIMERS: &str = "timers.target";
    let unit = format!("{name}.timer");
    let [timer, service] = [Kind::Timer, Kind::Service].map(|kind| folder.join(format!("{name}.{}", <&str>::from(kind))));
    let manager = match scope {
        Scope::User => "--user",
        Scope::System => "--system",
    };
    let removed = [text(timer.clone())?, text(service.clone())?, text(folder.join(format!("{TIMERS}.wants")).join(&unit))?];
    let wrapped = iter::chain(["-c", WRAPPER, &unit, manager], removed.iter().map(String::as_str)).map(|argument| word(argument, Position::Argument));
    let line = iter::chain([word("/bin/sh", Position::Program)], wrapped).chain(tended.map(|argument| word(argument, Position::Argument))).format(" ");
    Ok(BTreeMap::from([
        (timer, File { kind: Kind::Timer, bytes: format!("[Timer]\nOnCalendar=*:0/{HOUSEKEEPING_MINUTES}\nPersistent=true\n\n[Install]\nWantedBy={TIMERS}\n").into_bytes() }),
        (service, File { kind: Kind::Service, bytes: format!("[Service]\nType=oneshot\nExecStart=:{line}\nNice=1\nIOSchedulingClass=idle\n").into_bytes() }),
    ]))
}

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

fn unquoted(line: &str) -> BTreeSet<String> {
    let line = line.trim_start_matches(['@', '-', ':', '+', '!']);
    let pushed = |word: Option<String>, character: char| {
        let mut word = word.unwrap_or_default();
        word.push(character);
        Some(word)
    };
    let (mut words, last, _) = line.chars().fold((Vec::new(), None, Quote::Out), |(mut words, word, quote), character| match (quote, character) {
        (Quote::Out, ' ' | '\t') => {
            words.extend(word);
            (words, None, Quote::Out)
        }
        (Quote::Out, '"') => (words, Some(word.unwrap_or_default()), Quote::In),
        (Quote::In, '"') => (words, word, Quote::Out),
        (Quote::In, '\\') => (words, word, Quote::Escaped),
        (Quote::Escaped, 'n') => (words, pushed(word, '\n'), Quote::In),
        (Quote::Escaped, 'r') => (words, pushed(word, '\r'), Quote::In),
        (Quote::Escaped, other) => (words, pushed(word, other), Quote::In),
        (Quote::In | Quote::Out, other) => (words, pushed(word, other), quote),
    });
    words.extend(last);
    words.into_iter().map(|word| word.replace("%%", "%")).collect()
}
