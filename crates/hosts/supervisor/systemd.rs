use core::num::{NonZero, ParseIntError};
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::{StreamExt as _, future, stream};
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use serde::{Deserialize, Deserializer, de};
use serde_json::Value;
use tokio::process::Command;
use validated::Validated;
use zirbana_document::{Attempts, CommandLine, Daemon, Limits, Logs, Os, Program, Ready, Restart, Scope, Size, Start, Stop};
use zirbana_plan::{EngineHome, HOUSEKEEPING_MINUTES, Keep, Own, kept};

use crate::control::{command, failed, laid, ran, removed, succeeded};
use crate::daemon::{Act, Change, File, Filed, Kind, Shown, State, decode_status, filed, folder, text};
use crate::{Call, Endpoint, SupervisorError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Position {
    Program,
    Argument,
    Variable,
}

#[derive(Clone, Copy)]
pub(crate) enum Quote {
    Out,
    In,
    Escaped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Active {
    Failed,
    #[serde(other)]
    Other,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const SECTION: &str = "X-Zirbana";

pub(crate) const KEY: &str = "LogsMaxSize";

pub(crate) const KEPT: &str = "LogsMaxFiles";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn files(prefix: &str, name: &str, program: &Program, daemon: &Daemon<Keep, Scope>, home: EngineHome<'_>, log: &str, cwd: &str) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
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
    let directive = |value: &str| (!continued(value) && !value.contains(['\n', '\r', '\0'])).then(|| value.replace('%', "%%")).ok_or_else(|| SupervisorError::Broken { value: value.to_owned() });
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

pub(crate) fn parsed(unit: &str) -> Filed {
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

pub(crate) fn link(os: Os, home: EngineHome<'_>, name: &str) -> Option<PathBuf> {
    match os {
        Os::Linux => Some(folder(os, home).join(format!("{}.wants/{name}.service", target(home.scope())))),
        Os::Macos => None,
    }
}

pub(crate) fn timer<'line>(folder: &Path, name: &str, scope: Scope, tended: impl Iterator<Item = &'line str>) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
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

pub(crate) fn continued(line: &str) -> bool { !line.bytes().rev().take_while(|byte| *byte == b'\\').count().is_multiple_of(2) }

pub(crate) const fn target(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    }
}

pub(crate) fn word(text: &str, position: Position) -> String {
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

pub(crate) fn unquoted(line: &str) -> BTreeSet<String> {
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

pub(crate) async fn observed(
    on: Endpoint<'_>,
    home: &Path,
    prefix: &str,
    held: &BTreeMap<PathBuf, Vec<u8>>,
    bound: NonZero<usize>,
) -> Result<(BTreeMap<(String, Scope), Shown>, Option<u64>), NEVec<SupervisorError>> {
    async fn ceiling(on: Endpoint<'_>) -> Result<Option<u64>, SupervisorError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum Unlimited {
            Infinity,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Limit {
            Unlimited(Unlimited),
            Hard(#[serde(deserialize_with = "counted")] u64),
        }
        #[derive(Deserialize)]
        struct Limited {
            #[serde(rename = "LimitNOFILE")]
            limit: Limit,
        }
        fn counted<'de, D>(deserializer: D) -> Result<u64, D::Error>
        where D: Deserializer<'de> {
            String::deserialize(deserializer)?.parse().map_err(de::Error::custom)
        }
        let (spoken, answer) = ran(on, command(on, Scope::User, "sh").args(["-c", r#"exec systemctl show --property=LimitNOFILE "user@$(id -u).service""#]), &[]).await?;
        let shown = succeeded(on, (spoken.clone(), answer))?;
        let pairs = String::from_utf8_lossy(&shown.stdout).lines().filter_map(|line| line.split_once('=')).map(|(key, value)| (key.to_owned(), Value::String(value.to_owned()))).collect();
        let Limited { limit } = serde_path_to_error::deserialize(Value::Object(pairs)).map_err(|source| SupervisorError::Undecoded { call: Call::Command { command: spoken }, source })?;
        Ok(match limit {
            Limit::Unlimited(Unlimited::Infinity) => None,
            Limit::Hard(hard) => Some(hard),
        })
    }
    let scoped = async |scope: Scope| -> Result<(Vec<(String, Scope)>, Option<u64>), SupervisorError> {
        if !managed(on, scope).await? {
            return Ok((Vec::new(), None));
        }
        let mine = folder(Os::Linux, EngineHome::new(scope, home));
        let units = units(on, scope, &format!("{prefix}*.service")).await?;
        let listed = units.keys().filter_map(|unit| Some(Path::new(unit).file_stem()?.to_str()?.to_owned()));
        let filed = held.keys().filter(|path| path.parent() == Some(mine.as_path()) && matches!(Kind::of(path), Some(Kind::Service)));
        let names = iter::chain(listed, filed.filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()))).collect::<BTreeSet<_>>();
        let nofile = match scope {
            Scope::User => ceiling(on).await?,
            Scope::System => None,
        };
        Ok((names.into_iter().map(|name| (name, scope)).collect(), nofile))
    };
    let (user, system) = future::join(scoped(Scope::User), scoped(Scope::System)).await;
    let (names, nofile) = Validated::from(user).map2(Validated::from(system), |(user, nofile), (system, _)| (iter::chain(user, system), nofile)).ok()?;
    let read = stream::iter(names).map(async |(name, scope)| read_status(on, scope, &name).await.map(|answer| ((name, scope), answer)));
    let loaded = read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()?;
    Ok((loaded, nofile))
}

pub(crate) async fn read_status(on: Endpoint<'_>, scope: Scope, name: &str) -> Result<Shown, SupervisorError> {
    let properties = "--property=MainPID,ExecMainCode,ExecMainStatus,NeedDaemonReload,DropInPaths";
    let (_, answer) = ran(on, systemctl(on, scope, Scope::User).args(["show", properties]).arg(format!("{name}.service")), &[]).await?;
    decode_status(Os::Linux, name, answer.status, &String::from_utf8_lossy(&answer.stdout))
}

pub(crate) async fn timed(on: Endpoint<'_>, scope: Scope, name: &str) -> Result<Option<State>, SupervisorError> {
    if !managed(on, scope).await? {
        return Ok(None);
    }
    let timer = format!("{name}.timer");
    for state in ["is-active", "is-enabled"] {
        let (command, answer) = ran(on, systemctl(on, scope, Scope::User).args([state, "--quiet", &timer]), &[]).await?;
        match answer.status {
            1 | 3 | 4 => return Ok(Some(State::Unloaded)),
            _ => succeeded(on, (command, answer)).map(drop)?,
        }
    }
    Ok(Some(State::Loaded))
}

pub(crate) async fn changed(on: Endpoint<'_>, home: &Path, change: &Change) -> Result<(), SupervisorError> {
    let Change { name, scope, act, upload: _, ready: _ } = change;
    let (written, removal) = match act {
        Act::Load(files) | Act::Reload { files, within: _ } | Act::Write(files) => (Some(files), None),
        Act::Remove { paths, within: _ } => (None, Some(paths)),
        Act::Unchanged => return Ok(()),
    };
    let mut kinds = iter::chain(written.into_iter().flat_map(BTreeMap::values).map(|file| Some(file.kind)), removal.into_iter().flatten().map(|path| Kind::of(path)));
    let ticking = kinds.any(|kind| matches!(kind, Some(Kind::Timer)));
    let unit = format!("{name}.{}", if ticking { "timer" } else { "service" });
    let running = match act {
        Act::Load(_) | Act::Reload { files: _, within: _ } => true,
        Act::Write(_) | Act::Remove { paths: _, within: _ } | Act::Unchanged => managed(on, *scope).await?,
    };
    let (done, stopped): (&[u32], &[u32]) = (&[0], &[0, 5]);
    let steps: &[(&[&str], &[u32])] = match (act, ticking) {
        (Act::Write(_) | Act::Remove { paths: _, within: _ }, _) if !running => &[],
        (Act::Load(_) | Act::Reload { files: _, within: _ }, false) => &[(&["revert", &unit], done), (&["daemon-reload"], done), (&["reenable", &unit], done), (&["restart", &unit], done)],
        (Act::Write(_), false) => &[(&["revert", &unit], done), (&["daemon-reload"], done), (&["reenable", &unit], done)],
        (Act::Remove { paths: _, within: _ }, false) => &[(&["stop", &unit], stopped)],
        (Act::Load(_), true) => &[(&["daemon-reload"], done), (&["enable", "--now", &unit], done)],
        (Act::Reload { files: _, within: _ }, true) => &[(&["daemon-reload"], done), (&["restart", &unit], done)],
        (Act::Write(_), true) | (Act::Unchanged, _) => &[],
        (Act::Remove { paths: _, within: _ }, true) => &[(&["disable", "--now", &unit], done)],
    };
    if let Some(files) = written {
        laid(on, home, change, files).await?;
    }
    if let (Act::Reload { files: _, within: _ }, false) = (act, ticking) {
        reset(on, *scope, &unit).await?;
    }
    for (arguments, accepted) in steps {
        let (command, answer) = ran(on, systemctl(on, *scope, *scope).args(*arguments), &[]).await?;
        if !accepted.contains(&answer.status) {
            return Err(failed(on, (command, answer)));
        }
    }
    let Some(paths) = removal else { return Ok(()) };
    removed(on, *scope, iter::chain(paths.iter().cloned(), [kept(EngineHome::new(*scope, home), Own::Uploads { name })])).await?;
    if !running {
        return Ok(());
    }
    succeeded(on, ran(on, systemctl(on, *scope, *scope).arg("daemon-reload"), &[]).await?)?;
    reset(on, *scope, &unit).await
}

pub(crate) async fn managed(on: Endpoint<'_>, scope: Scope) -> Result<bool, SupervisorError> {
    let manager = match scope {
        Scope::User => r#"test -e "/run/user/$(id -u)/systemd/private""#,
        Scope::System => "test -e /run/systemd/system",
    };
    let (command, answer) = ran(on, command(on, Scope::User, "sh").args(["-c", manager]), &[]).await?;
    match answer.status {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(failed(on, (command, answer))),
    }
}

pub(crate) async fn units(on: Endpoint<'_>, scope: Scope, pattern: &str) -> Result<BTreeMap<String, Active>, SupervisorError> {
    #[derive(Deserialize)]
    struct Unit {
        #[serde(rename = "unit")]
        name: String,
        active: Active,
    }
    let (command, answer) = ran(on, systemctl(on, scope, Scope::User).args(["list-units", "--all", "--output=json", pattern]), &[]).await?;
    let listed = succeeded(on, (command.clone(), answer))?;
    let units = serde_path_to_error::deserialize::<_, Vec<Unit>>(&mut serde_json::Deserializer::from_slice(&listed.stdout))
        .map_err(|source| SupervisorError::Undecoded { call: Call::Command { command }, source })?;
    Ok(units.into_iter().map(|Unit { name, active }| (name, active)).collect())
}

pub(crate) async fn reset(on: Endpoint<'_>, scope: Scope, unit: &str) -> Result<(), SupervisorError> {
    if !units(on, scope, unit).await?.into_values().any(|active| matches!(active, Active::Failed)) {
        return Ok(());
    }
    succeeded(on, ran(on, systemctl(on, scope, scope).args(["reset-failed", unit]), &[]).await?).map(drop)
}

pub(crate) fn systemctl(on: Endpoint<'_>, scope: Scope, by: Scope) -> Command {
    const USER: &str = r#"exec env "XDG_RUNTIME_DIR=/run/user/$(id -u)" systemctl --user "$@""#;
    match scope {
        Scope::User => {
            let mut user = command(on, Scope::User, "sh");
            user.args(["-c", USER, "sh"]);
            user
        }
        Scope::System => command(on, by, "systemctl"),
    }
}
