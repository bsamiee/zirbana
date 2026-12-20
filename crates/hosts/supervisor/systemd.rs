use core::num::NonZero;
use core::{fmt, iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Deserializer, de};
use serde_json::Value;
use tokio::process::Command;
use validated::Validated;
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::{CommandLine, Daemon, Limits, Program};
use zirbana_document::measure::Size;
use zirbana_document::process::{Attempts, Keep, Ready, Restart, Start, Stop};
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_plan::keep::HOUSEKEEPING_MINUTES;

use crate::endpoint::{command, failed, laid, ran, removed, succeeded};
use crate::jobs::{Act, Change, File, Filed, JobKey, Kind, Shown, State, Status, folder, job_path, text};
use crate::error::Call;
use crate::endpoint::Endpoint;
use crate::error::SupervisorError;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Active {
    Failed,
    #[serde(other)]
    Other,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn files(
    prefix: &str,
    name: &str,
    program: &Program,
    daemon: &Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>,
    home: EngineHome<'_>,
    cwd: &str,
) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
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
        logs: _,
        keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within } },
        on: (),
    } = daemon;
    let held = kept(home, Own::Environment { name });
    let copy = text(kept(home, Own::Engine { version: env!("CARGO_PKG_VERSION") }))?;
    let (environment, cwd, user) = (directive(&text(held.clone())?)?, directive(cwd)?, user.as_ref().map(|user| directive(user.as_ref())).transpose()?);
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
        Some("StandardOutput=journal\nStandardError=journal".to_owned()),
        Some(format!("Restart={restarted}")),
        signal.map(|signal| format!("KillSignal=SIG{signal}")),
        Some(format!("TimeoutStopSec={}", within.seconds())),
    ];
    let installed = match start {
        Start::Manual => None,
        Start::Boot | Start::Login => Some(format!("[Install]\nWantedBy={}\n", target(*scope))),
    };
    let sections = [Some(format!("[Unit]\n{}\n", iter::chain(ordered, [attempted]).format("\n"))), Some(format!("[Service]\n{}\n", service.into_iter().flatten().format("\n"))), installed];
    let stated = env.iter().map(|(key, value)| (key.as_ref(), value.as_str()));
    let variables = iter::chain([("PATH", Os::Linux.default_path())], stated).collect::<BTreeMap<_, _>>();
    let variables = variables.into_iter().format_with("", |(key, value), emit| emit(&format_args!("{key}={}\n", word(value, Position::Variable))));
    let unit = job_path(Os::Linux, home, name, *start);
    let unit = (unit, File { kind: Kind::Service, bytes: sections.into_iter().flatten().join("\n").into_bytes() });
    Ok(BTreeMap::from([unit, (held, File { kind: Kind::Environment, bytes: variables.to_string().into_bytes() })]))
}

pub(crate) fn parsed(unit: &str) -> Option<Filed> {
    const WHITESPACE: [char; 4] = [' ', '\t', '\n', '\r'];
    fn unquoted(line: &str) -> Vec<String> {
        let line = line.trim_start_matches(['@', '-', ':', '+', '!']);
        let input = line.chars().map(Some).chain([None]);
        let words = input.scan((Quote::Out, None::<String>), |(quote, word), character| {
            let (next, letter) = match (*quote, character) {
                (_, None) | (Quote::Out, Some(' ' | '\t')) => return Some(word.take()),
                (Quote::Out, Some('"')) => (Quote::In, None),
                (Quote::In, Some('"')) => (Quote::Out, None),
                (Quote::In, Some('\\')) => (Quote::Escaped, None),
                (Quote::Escaped, Some('n')) => (Quote::In, Some('\n')),
                (Quote::Escaped, Some('r')) => (Quote::In, Some('\r')),
                (Quote::Escaped, other) => (Quote::In, other),
                (Quote::In | Quote::Out, other) => (*quote, other),
            };
            *quote = next;
            word.get_or_insert_default().extend(letter);
            Some(None)
        });
        words.flatten().map(|word| word.replace("%%", "%")).collect()
    }
    let physical = unit.lines().filter(|line| !line.trim_start_matches(WHITESPACE).starts_with(['#', ';']));
    let logical = physical.scan(String::new(), |pending, line| {
        pending.push_str(line);
        Some(if continued(pending) {
            pending.replace_range(pending.len() - 1.., " ");
            None
        } else {
            Some(mem::take(pending))
        })
    });
    let commands = logical.flatten().scan(false, |service, joined| {
        let line = joined.trim_matches(WHITESPACE);
        Some(match line.strip_prefix('[').and_then(|header| header.strip_suffix(']')) {
            Some(header) => {
                *service = header == "Service";
                None
            }
            None => line
                .split_once('=')
                .filter(|(key, _)| *service && matches!(key.trim_end_matches(WHITESPACE), "ExecStart" | "ExecStartPost"))
                .map(|(_, value)| unquoted(value.trim_start_matches(WHITESPACE))),
        })
    });
    let words = commands.flatten().flatten().collect();
    (!unit.trim_ascii_end().ends_with('\\')).then_some(Filed { logs: None, words })
}

pub(crate) fn link(os: Os, home: EngineHome<'_>, name: &str) -> Option<PathBuf> {
    match os {
        Os::Linux => Some(folder(os, home).join(format!("{}.wants/{name}.service", target(home.scope())))),
        Os::Macos => None,
    }
}

pub(crate) fn timer<'line>(folder: &Path, name: &str, scope: Scope, tended: impl Iterator<Item = &'line str>) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
    const WRAPPER: &str = r#"test -e "$5" || { rm -f "$2" "$3" "$4"; systemctl "$1" stop "$0"; exec systemctl "$1" daemon-reload; }; shift 4; exec "$@""#;
    let (timer, service) = timer_files(folder, name);
    let unit = format!("{name}.timer");
    let manager = match scope {
        Scope::User => "--user",
        Scope::System => "--system",
    };
    let removed = [text(timer.clone())?, text(service.clone())?, text(folder.join(format!("{TIMERS_TARGET}.wants")).join(&unit))?];
    let wrapped = iter::chain(["-c", WRAPPER, &unit, manager], removed.iter().map(String::as_str)).map(|argument| word(argument, Position::Argument));
    let command = iter::chain([word("/bin/sh", Position::Program)], wrapped).chain(tended.map(|argument| word(argument, Position::Argument)));
    Ok(rendered_timer(timer, service, command, format_args!("OnCalendar=*:0/{HOUSEKEEPING_MINUTES}\n"), "Nice=1\nIOSchedulingClass=idle\n"))
}

const TIMERS_TARGET: &str = "timers.target";

pub(crate) fn scheduled(
    folder: &Path,
    name: &str,
    CommandLine { program, arguments }: &CommandLine,
    cwd: Option<&str>,
    calendar: impl fmt::Display,
) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
    let (timer, service) = timer_files(folder, name);
    let directory = cwd.map(directive).transpose()?.map_or_else(String::new, |value| format!("WorkingDirectory={value}\n"));
    Ok(rendered_timer(timer, service, iter::chain([word(program.as_ref(), Position::Program)], arguments.iter().map(|argument| word(argument, Position::Argument))), calendar, &directory))
}

pub(crate) fn timer_paths(folder: &Path, name: &str) -> impl Iterator<Item = PathBuf> {
    let (timer, service) = timer_files(folder, name);
    let enabled = folder.join(format!("{TIMERS_TARGET}.wants")).join(timer.file_name().unwrap_or_default());
    [timer, service, enabled].into_iter()
}

fn timer_files(folder: &Path, name: &str) -> (PathBuf, PathBuf) {
    let [timer, service] = [Kind::Timer, Kind::Service].map(|kind| folder.join(format!("{name}.{}", <&str>::from(kind))));
    (timer, service)
}

fn directive(value: &str) -> Result<String, SupervisorError> {
    (!continued(value) && !value.contains(['\n', '\r', '\0'])).then(|| value.replace('%', "%%")).ok_or_else(|| SupervisorError::Broken { value: value.to_owned() })
}

fn rendered_timer(timer: PathBuf, service: PathBuf, command: impl Iterator<Item = String>, calendar: impl fmt::Display, options: &str) -> BTreeMap<PathBuf, File> {
    let line = command.format(" ");
    BTreeMap::from([
        (timer, File { kind: Kind::Timer, bytes: format!("[Timer]\n{calendar}Persistent=true\n\n[Install]\nWantedBy={TIMERS_TARGET}\n").into_bytes() }),
        (service, File { kind: Kind::Service, bytes: format!("[Service]\nType=oneshot\nExecStart=:{line}\n{options}").into_bytes() }),
    ])
}

fn continued(line: &str) -> bool { !line.bytes().rev().take_while(|&byte| byte == b'\\').count().is_multiple_of(2) }

const fn target(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    }
}

pub(super) fn drop_ins(home: EngineHome<'_>, name: &str) -> PathBuf { folder(Os::Linux, home).join(format!("{name}.service.d")) }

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

pub(crate) async fn observed(
    on: Endpoint<'_>,
    home: &Path,
    prefix: &str,
    held: &BTreeMap<PathBuf, Vec<u8>>,
    bound: NonZero<usize>,
) -> Result<(BTreeMap<JobKey, Shown>, Option<u64>, BTreeSet<Scope>), NEVec<SupervisorError>> {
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
    let scoped = async |scope: Scope| -> Result<(BTreeSet<String>, Option<u64>, bool), SupervisorError> {
        if managed(on, scope).await? {
            let mine = folder(Os::Linux, EngineHome::new(scope, home));
            let units = units(on, scope, &format!("{prefix}*.service")).await?;
            let listed = units.keys().filter_map(|unit| Some(Path::new(unit).file_stem()?.to_str()?.to_owned()));
            let filed = held.keys().filter(|path| path.parent() == Some(mine.as_path()) && matches!(Kind::of(path), Some(Kind::Service)));
            let names = iter::chain(listed, filed.filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()))).collect::<BTreeSet<_>>();
            let nofile = match scope {
                Scope::User => ceiling(on).await?,
                Scope::System => None,
            };
            Ok((names, nofile, false))
        } else {
            Ok((BTreeSet::new(), None, true))
        }
    };
    let (user, system) = future::join(scoped(Scope::User), scoped(Scope::System)).await;
    let ((user, nofile, user_offline), (system, _, system_offline)) = Validated::from(user).map2(Validated::from(system), |user, system| (user, system)).ok()?;
    let offline = [(Scope::User, user_offline), (Scope::System, system_offline)].into_iter().filter_map(|(scope, offline)| offline.then_some(scope)).collect();
    let names = user.into_iter().map(|name| (name, Scope::User)).chain(system.into_iter().map(|name| (name, Scope::System)));
    let read = stream::iter(names).map(async |(name, scope)| read_status(on, scope, &name).await.map(|answer| (JobKey::new(name, scope), answer)));
    let loaded = read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()?;
    Ok((loaded, nofile, offline))
}

pub(crate) async fn read_status(on: Endpoint<'_>, scope: Scope, name: &str) -> Result<Shown, SupervisorError> {
    let properties = "--property=MainPID,ExecMainCode,ExecMainStatus,NeedDaemonReload,DropInPaths";
    let (_, answer) = ran(on, systemctl(on, scope, Scope::User).args(["show", properties]).arg(format!("{name}.service")), &[]).await?;
    decode_status(name, answer.status, &String::from_utf8_lossy(&answer.stdout))
}

pub(crate) async fn timed(on: Endpoint<'_>, scope: Scope, name: &str) -> Result<Option<State>, SupervisorError> {
    let timer = format!("{name}.timer");
    let loaded = async |state: &str| {
        let (command, answer) = ran(on, systemctl(on, scope, Scope::User).args([state, "--quiet", &timer]), &[]).await?;
        match answer.status {
            1 | 3 | 4 => Ok(false),
            _ => succeeded(on, (command, answer)).map(|_| true),
        }
    };
    if managed(on, scope).await? { Ok(Some(if loaded("is-active").await? && loaded("is-enabled").await? { State::Loaded } else { State::Unloaded })) } else { Ok(None) }
}

pub(crate) async fn apply(on: Endpoint<'_>, home: &Path, change: &Change) -> Result<(), SupervisorError> {
    let Change { job: JobKey { name, scope }, act, .. } = change;
    let scoped = EngineHome::new(*scope, home);
    let (written, removal) = match act {
        Act::Load(files) | Act::Reload(files) | Act::Write(files) => (Some(files), None),
        Act::Remove(paths) => (None, Some(paths)),
        Act::Unchanged | Act::Blocked(_) => (None, None),
    };
    let mut kinds = iter::chain(written.into_iter().flat_map(BTreeMap::values).map(|file| Some(file.kind)), removal.into_iter().flatten().map(|path| Kind::of(path)));
    let ticking = kinds.any(|kind| matches!(kind, Some(Kind::Timer)));
    let unit = format!("{name}.{}", if ticking { "timer" } else { "service" });
    let running = match (on, *scope, act) {
        (Endpoint::Machine(_), Scope::User, Act::Load(_) | Act::Reload(_)) | (_, _, Act::Write(_) | Act::Remove(_)) => managed(on, *scope).await?,
        (_, _, Act::Load(_) | Act::Reload(_)) => true,
        (_, _, Act::Unchanged | Act::Blocked(_)) => false,
    };
    let offline = matches!((on, *scope), (Endpoint::Machine(_), Scope::User)) && !running;
    let (done, stopped): (&[u32], &[u32]) = (&[0], &[0, 5]);
    let steps: &[(&[&str], &[u32])] = match (act, ticking) {
        (Act::Load(_) | Act::Reload(_) | Act::Write(_) | Act::Remove(_), _) if !running => &[],
        (Act::Load(_) | Act::Reload(_), false) => &[(&["daemon-reload"], done), (&["reenable", &unit], done), (&["restart", &unit], done)],
        (Act::Write(_), false) => &[(&["daemon-reload"], done), (&["reenable", &unit], done)],
        (Act::Remove(_), false) => &[(&["stop", &unit], stopped)],
        (Act::Load(_), true) => &[(&["daemon-reload"], done), (&["enable", "--now", &unit], done)],
        (Act::Reload(_), true) => &[(&["daemon-reload"], done), (&["restart", &unit], done)],
        (Act::Write(_), true) | (Act::Unchanged | Act::Blocked(_), _) => &[],
        (Act::Remove(_), true) => &[(&["stop", &unit], stopped)],
    };
    OptionFuture::from(written.map(|files| laid(on, home, change, files))).await.transpose()?;
    OptionFuture::from((offline && written.is_some()).then(async || {
        let mut reenable = command(on, Scope::User, "env");
        reenable.args(["SYSTEMD_OFFLINE=1", "systemctl", "--user", "--no-reload", "reenable", &unit]);
        succeeded(on, ran(on, &mut reenable, &[]).await?).map(drop)
    }))
    .await
    .transpose()?;
    OptionFuture::from((running && !ticking && matches!(act, Act::Reload(_))).then(|| reset(on, *scope, &unit))).await.transpose()?;
    stream::iter(steps.iter().map(Ok))
        .try_for_each(async |&(arguments, accepted)| {
            let (command, answer) = ran(on, systemctl(on, *scope, *scope).args(arguments), &[]).await?;
            accepted.contains(&answer.status).ok_or_else(|| failed(on, (command, answer)))
        })
        .await?;
    if let Some(paths) = removal {
        removed(on, *scope, iter::chain(paths.iter().cloned(), [kept(scoped, Own::Uploads { name })])).await?;
        if running {
            succeeded(on, ran(on, systemctl(on, *scope, *scope).arg("daemon-reload"), &[]).await?)?;
            match ticking {
                true => Ok(()),
                false => reset(on, *scope, &unit).await,
            }
        } else {
            Ok(())
        }
    } else {
        Ok(())
    }
}

async fn reset(on: Endpoint<'_>, scope: Scope, unit: &str) -> Result<(), SupervisorError> {
    if units(on, scope, unit).await?.is_empty() { Ok(()) } else { succeeded(on, ran(on, systemctl(on, scope, scope).args(["reset-failed", unit]), &[]).await?).map(drop) }
}

async fn managed(on: Endpoint<'_>, scope: Scope) -> Result<bool, SupervisorError> {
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

async fn units(on: Endpoint<'_>, scope: Scope, pattern: &str) -> Result<BTreeMap<String, Active>, SupervisorError> {
    #[derive(Deserialize)]
    struct Unit {
        #[serde(rename = "unit")]
        name: String,
        active: Active,
    }
    let (command, answer) = ran(on, systemctl(on, scope, Scope::User).args(["list-units", "--all", "--output=json", pattern]), &[]).await?;
    let listed = succeeded(on, (command.clone(), answer))?;
    let units: Vec<Unit> = zirbana_document::wire::read(&listed.stdout).map_err(|source| SupervisorError::Undecoded { call: Call::Command { command }, source })?;
    Ok(units.into_iter().map(|Unit { name, active }| (name, active)).collect())
}

fn systemctl(on: Endpoint<'_>, scope: Scope, by: Scope) -> Command {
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

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod recovery;

pub fn decode_status(name: &str, exit: u32, output: &str) -> Result<Shown, SupervisorError> {
    let properties = output.lines().filter_map(|line| line.split_once('=')).collect::<BTreeMap<_, _>>();
    let failed = || SupervisorError::Status { supervisor: zirbana_document::host::Supervisor::Systemd, label: name.to_owned(), exit, output: output.to_owned() };
    let pid = properties.get("MainPID").and_then(|text| text.parse::<u32>().ok());
    let code = properties.get("ExecMainCode").and_then(|text| text.parse::<u8>().ok());
    let result = properties.get("ExecMainStatus").and_then(|text| text.parse::<u8>().ok());
    let status = match (exit, pid.map(NonZero::new), code, result) {
        (0, Some(Some(pid)), Some(_), Some(_)) => Some(Status::Running { pid }),
        (0, Some(None), Some(0), Some(_)) => Some(Status::Unloaded),
        (0, Some(None), Some(1), Some(code)) => Some(Status::Exited { code }),
        (0, Some(None), Some(2 | 3), Some(signal)) => NonZero::new(signal).map(|signal| Status::Signalled { signal }),
        _ => None,
    }.ok_or_else(failed)?;
    let reload = match properties.get("NeedDaemonReload").copied() {
        Some("yes") => true,
        Some("no") | None => false,
        Some(_) => return Err(failed()),
    };
    let drop_ins = properties.get("DropInPaths").into_iter().flat_map(|paths| paths.split_whitespace()).map(PathBuf::from).collect();
    Ok(Shown { status, reload, drop_ins })
}
