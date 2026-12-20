use core::num::NonZero;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future;
use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use validated::Validated;
use zirbana_document::host::paths::{EngineHome, Location};
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::{CommandLine, Daemon, Limits, Program};
use zirbana_document::measure::Size;
use zirbana_document::names::VariableName;
use zirbana_document::process::{Attempts, Keep, Ready, Restart, Start, Stop};

use crate::endpoint::{Endpoint, Invocation, command, failed, laid, ran, removed, succeeded};
use crate::error::{Call, SupervisorError};
use crate::jobs::{Act, Activity, Change, Control, File, Filed, JobKey, Kind, Shown, Status, folder, job_path, text};
use crate::schedule::{Recurrence, Schedule, ScheduledJob, TimerStatus};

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
    let held = home.path(Location::Environment { name });
    let (environment, cwd, user) = (directive(&text(held.clone())?)?, directive(cwd)?, user.as_ref().map(|user| directive(user.as_ref())).transpose()?);
    let line = iter::chain([word(program.as_ref(), Position::Program)], arguments.iter().map(|argument| word(argument, Position::Argument))).format(" ");
    let ordered = after.iter().flat_map(|before| ["After", "Wants"].map(|key| format!("{key}={prefix}{}.service", before.name())));
    let attempted = match attempts {
        Attempts::Unlimited => "StartLimitIntervalSec=0".to_owned(),
        Attempts::Count(count) => format!("StartLimitBurst={count}\nStartLimitIntervalSec=infinity"),
    };
    let (kind, gate) = match ready {
        Some(Ready::Notify) => (format!("Type=notify\nTimeoutStartSec={}", Ready::within().seconds()), None),
        Some(probe @ Ready::Probe { within: ready_within, .. }) => {
            let copy = text(home.path(Location::Engine { version: env!("CARGO_PKG_VERSION") }))?;
            let written = serde_json::to_string(probe).map_err(|source| SupervisorError::ProbeEncoding { name: name.to_owned(), source })?;
            let words = ["probe", name, written.as_str()].into_iter().map(|argument| word(argument, Position::Argument));
            let probed = iter::chain([word(&copy, Position::Program)], words).format(" ");
            let deadline = (core::time::Duration::from(*ready_within) + core::time::Duration::from(*within)).as_micros();
            ("Type=exec".to_owned(), Some(format!("ExecStartPost=:{probed}\nTimeoutStartSec={deadline}us")))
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
    let unit = job_path(Os::Linux, home, name, *start);
    let unit = (unit, File { kind: Kind::Service, bytes: sections.into_iter().flatten().join("\n").into_bytes() });
    Ok(BTreeMap::from([unit, (held, variables(env))]))
}

pub(crate) fn parsed(unit: &str) -> Option<Filed> {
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
    pending.is_empty().then_some(Filed { logs: None, words })
}

pub(crate) fn link(os: Os, home: EngineHome<'_>, name: &str) -> Option<PathBuf> {
    match os {
        Os::Linux => Some(folder(os, home).join(format!("{}.wants/{name}.service", target(home.scope())))),
        Os::Macos => None,
    }
}

const TIMERS_TARGET: &str = "timers.target";

pub(crate) fn scheduled(job: &ScheduledJob<'_>, home: EngineHome<'_>, background: bool) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
    let ScheduledJob { job: JobKey { name, scope: _ }, schedule, command: CommandLine { program, arguments }, env, cwd } = job;
    let platform = Os::Linux;
    let zone = match schedule {
        Schedule::Calendar { patterns: _, zone } => zone.map(|zone| zone.iana_name().ok_or_else(|| SupervisorError::ScheduleTimeZone { platform, zone: format!("{zone:?}") })).transpose()?,
        Schedule::Interval(_) => Some("UTC"),
    };
    let timing = match job.timing(platform, |recurrence| Some([recurrence]))? {
        Either::Left(recurrences) => {
            let accuracy = recurrences.iter().any(|recurrence| recurrence.seconds != [0]).then_some("AccuracySec=1us\n");
            let events = recurrences.iter().map(|recurrence| format!("OnCalendar={}\n", event(recurrence, zone)));
            events.chain(accuracy.map(str::to_owned)).chain(["Persistent=true\n".to_owned()]).collect()
        }
        Either::Right(every) => format!("OnActiveSec={0}us\nOnUnitActiveSec={0}us\nAccuracySec=1us\n", every.as_micros()),
    };
    let held = (!env.is_empty()).then(|| (home.path(Location::Environment { name }), variables(env)));
    let line = iter::chain([word(program.as_ref(), Position::Program)], arguments.iter().map(|argument| word(argument, Position::Argument))).format(" ");
    let stated = |key: &str, path: &Path| directive(&text(path.to_owned())?).map(|path| format!("{key}={path}\n"));
    let options = [
        held.as_ref().map(|(path, _)| stated("EnvironmentFile", path)).transpose()?,
        cwd.map(|path| stated("WorkingDirectory", path)).transpose()?,
        background.then(|| "Nice=1\nIOSchedulingClass=idle\n".to_owned()),
    ];
    let (timer, service) = timer_files(&folder(platform, home), name);
    let units = [
        (timer, File { kind: Kind::Timer, bytes: format!("[Timer]\n{timing}\n[Install]\nWantedBy={TIMERS_TARGET}\n").into_bytes() }),
        (service, File { kind: Kind::Service, bytes: format!("[Service]\nType=oneshot\nExecStart=:{line}\n{}", options.into_iter().flatten().format("")).into_bytes() }),
    ];
    Ok(iter::chain(units, held).collect())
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
    let count = if *from_end { '~' } else { '-' };
    let clock = format!("{years}-{months}{count}{days} {hours}:{minutes}:{seconds}");
    iter::chain(weekdays.as_deref(), [clock.as_str()]).chain(zone).join(" ")
}

fn variables(env: &BTreeMap<VariableName, String>) -> File {
    let stated = env.iter().map(|(key, value)| (key.as_ref(), value.as_str()));
    let variables = iter::chain([("PATH", Os::Linux.default_path())], stated).collect::<BTreeMap<_, _>>();
    let lines = variables.into_iter().format_with("", |(key, value), emit| emit(&format_args!("{key}={}\n", word(value, Position::Variable))));
    File { kind: Kind::Environment, bytes: lines.to_string().into_bytes() }
}

pub(crate) fn timer_paths(folder: &Path, name: &str) -> impl Iterator<Item = PathBuf> {
    let (timer, service) = timer_files(folder, name);
    let enabled = folder.join(format!("{TIMERS_TARGET}.wants")).join(timer.file_name().unwrap_or_default());
    [timer, service, enabled].into_iter()
}

fn timer_files(folder: &Path, name: &str) -> (PathBuf, PathBuf) { [Kind::Timer, Kind::Service].map(|kind| folder.join(format!("{name}.{}", <&str>::from(kind)))).into() }

fn directive(value: &str) -> Result<String, SupervisorError> {
    (!continued(value) && !value.contains(['\n', '\r', '\0'])).then(|| value.replace('%', "%%")).ok_or_else(|| SupervisorError::Broken { value: value.to_owned() })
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
    user_nofile: bool,
) -> Result<(BTreeMap<JobKey, Shown>, Option<u64>, BTreeSet<Scope>), NEVec<SupervisorError>> {
    let scoped = async |scope| {
        if managed(on, scope).await? {
            let mine = folder(Os::Linux, EngineHome::new(scope, home));
            let listing = async {
                let listed = units(on, scope, &format!("{prefix}*.service")).await?;
                let filed = held.keys().filter(|path| path.parent() == Some(mine.as_path()) && Kind::of(path) == Some(Kind::Service));
                let filed = filed.filter_map(|path| path.file_name()?.to_str().map(str::to_owned));
                let names = listed.into_keys().chain(filed).collect::<BTreeSet<_>>();
                read_services(on, scope, names).await
            };
            let ceiling = OptionFuture::from((scope == Scope::User && user_nofile).then(|| ceiling(on)));
            let (listed, nofile) = future::join(listing, ceiling).await;
            Ok((listed?, nofile.transpose()?.flatten(), None))
        } else {
            Ok::<_, SupervisorError>((BTreeMap::new(), None, Some(scope)))
        }
    };
    let (user, system) = future::join(Box::pin(scoped(Scope::User)), scoped(Scope::System)).await;
    Validated::from(user)
        .map2(Validated::from(system), |(mut user, nofile, user_offline), (system, _, system_offline)| {
            user.extend(system);
            (user, nofile, [user_offline, system_offline].into_iter().flatten().collect())
        })
        .ok()
}

async fn ceiling(on: Endpoint<'_>) -> Result<Option<u64>, SupervisorError> {
    let read = ran(on, command(on, Scope::User, "sh").args(["-c", r#"exec systemctl show --value --property=LimitNOFILE "user@$(id -u).service""#]), &[]).await?;
    let printed = succeeded(on, read)?.stdout;
    let limit = String::from_utf8_lossy(&printed);
    match limit.trim_ascii() {
        "infinity" => Ok(None),
        limit => limit.parse().map(Some).map_err(|_| SupervisorError::Status {
            supervisor: zirbana_document::host::Supervisor::Systemd,
            label: "user manager LimitNOFILE".to_owned(),
            exit: 0,
            output: limit.to_owned(),
        }),
    }
}

const SERVICE_PROPERTIES: &str = "--property=Id,LoadState,ActiveState,UnitFileState,FragmentPath,MainPID,ExecMainCode,ExecMainStatus,NeedDaemonReload,DropInPaths,NRestarts";

async fn read_services(on: Endpoint<'_>, scope: Scope, units: BTreeSet<String>) -> Result<BTreeMap<JobKey, Shown>, SupervisorError> {
    if units.is_empty() {
        Ok(BTreeMap::new())
    } else {
        let shown = succeeded(on, ran(on, systemctl(on, scope, Scope::User).args(["show", SERVICE_PROPERTIES, "--"]).args(&units), &[]).await?)?;
        let output = String::from_utf8_lossy(&shown.stdout);
        let invalid = || SupervisorError::Status { supervisor: zirbana_document::host::Supervisor::Systemd, label: units.iter().join(", "), exit: 0, output: output.to_string() };
        let mut services = output
            .split("\n\n")
            .filter(|block| !block.trim_ascii().is_empty())
            .map(|block| {
                let properties = properties(block);
                let unit = properties.get("Id").and_then(|unit| unit.strip_suffix(".service")).ok_or_else(invalid)?;
                status(unit, 0, block, &properties).map(|observed| (format!("{unit}.service"), observed))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        units
            .into_iter()
            .map(|unit| {
                let name = unit.strip_suffix(".service").unwrap_or(&unit).to_owned();
                services.remove(&unit).map(|observed| (JobKey::new(name, scope), observed)).ok_or_else(|| SupervisorError::Status {
                    supervisor: zirbana_document::host::Supervisor::Systemd,
                    label: unit,
                    exit: 0,
                    output: output.to_string(),
                })
            })
            .collect()
    }
}

pub(crate) async fn read_status(on: Endpoint<'_>, scope: Scope, name: &str) -> Result<Shown, SupervisorError> {
    let (_, answer) = ran(on, systemctl(on, scope, Scope::User).args(["show", SERVICE_PROPERTIES, "--"]).arg(format!("{name}.service")), &[]).await?;
    let output = match answer.stdout.as_slice() {
        [] => &answer.stderr,
        output => output,
    };
    decode_status(name, answer.status, &String::from_utf8_lossy(output))
}

pub(crate) async fn timed(on: Endpoint<'_>, scope: Scope, name: &str) -> Result<Option<TimerStatus>, SupervisorError> {
    #[derive(Default, Deserialize)]
    struct Elapse {
        next: Option<u64>,
        last: Option<u64>,
    }
    let read = async || {
        let timer = format!("{name}.timer");
        let shown = async { succeeded(on, ran(on, systemctl(on, scope, Scope::User).args(["show", "--property=ActiveState,UnitFileState", "--", &timer]), &[]).await?) };
        let (shown, elapses, run) = future::join3(shown, listed(on, scope, ["list-timers", &timer]), read_status(on, scope, name)).await;
        let shown = shown?.stdout;
        let output = String::from_utf8_lossy(&shown);
        let properties = properties(&output);
        let reads = |key, state| properties.get(key) == Some(&state);
        let Elapse { next, last } = elapses?.pop().unwrap_or_default();
        let [next, last] = [next, last].map(|time| time.filter(|&time| time > 0).and_then(|time| jiff::Timestamp::from_microsecond(i64::try_from(time).ok()?).ok()));
        Ok(TimerStatus { active: reads("ActiveState", "active"), enabled: Some(reads("UnitFileState", "enabled")), next, last, last_run: run?.status })
    };
    OptionFuture::from(managed(on, scope).await?.then(|| Box::pin(read()))).await.transpose()
}

pub(crate) async fn apply(on: Endpoint<'_>, home: &Path, change: &Change) -> Result<(), SupervisorError> {
    let Change { job: JobKey { name, scope }, act, .. } = change;
    let scope = *scope;
    let scoped = EngineHome::new(scope, home);
    let execute = async |arguments: &[&str], accepted: &[u32]| {
        let read = ran(on, systemctl(on, scope, scope).args(arguments), &[]).await?;
        accepted.contains(&read.1.status).ok_or_else(|| failed(on, read))
    };
    match act {
        Act::Unchanged | Act::Blocked(_) => Ok(()),
        Act::Load(files) | Act::Reload(files) | Act::Write(files) => {
            let timer = files.values().any(|file| file.kind == Kind::Timer);
            let unit = format!("{name}.{}", if timer { "timer" } else { "service" });
            let running = managed(on, scope).await?;
            laid(on, home, change, files).await?;
            if timer && !files.values().any(|file| file.kind == Kind::Environment) {
                removed(on, scope, [scoped.path(Location::Environment { name })]).await?;
            }
            match (running, on) {
                (true, _) => execute(&["--no-reload", "reenable", "--", &unit], &[0]).await?,
                (false, Endpoint::Machine(_)) => {
                    let manager = if scope == Scope::User { "--user" } else { "--system" };
                    let written = ran(on, command(on, scope, "env").args(["SYSTEMD_OFFLINE=1", "systemctl", manager, "--no-reload", "reenable", "--", &unit]), &[]).await?;
                    succeeded(on, written)?;
                }
                (false, Endpoint::Here(_)) => (),
            }
            match (running, act) {
                (true, Act::Write(_)) if !timer => execute(&["daemon-reload"], &[0]).await,
                (true, Act::Load(_) | Act::Reload(_) | Act::Write(_)) => {
                    execute(&["daemon-reload"], &[0]).await?;
                    reset(on, scope, &unit, matches!(act, Act::Reload(_))).await?;
                    let action = match act {
                        Act::Reload(_) => "restart",
                        _ => "start",
                    };
                    execute(&[action, "--", &unit], &[0]).await
                }
                (false, _) | (true, Act::Unchanged | Act::Blocked(_) | Act::Remove(_)) => Ok(()),
            }
        }
        Act::Remove(paths) => {
            let ticking = paths.iter().any(|path| Kind::of(path) == Some(Kind::Timer));
            let service = format!("{name}.service");
            let timer = ticking.then(|| format!("{name}.timer"));
            let running = managed(on, scope).await?;
            OptionFuture::from(running.then(async || {
                let mut arguments = vec!["stop", "--"];
                arguments.extend(timer.as_deref());
                arguments.push(&service);
                execute(&arguments, &[0, 5]).await?;
                let cleaned = timer.as_deref().map(async |unit| ran(on, systemctl(on, scope, scope).args(["clean", "--what=state", "--", unit]), &[]).await);
                OptionFuture::from(cleaned).await.transpose()?;
                OptionFuture::from(timer.as_deref().map(|unit| reset(on, scope, unit, false))).await.transpose()?;
                reset(on, scope, &service, false).await
            }))
            .await
            .transpose()?;
            removed(on, scope, iter::chain(paths.iter().cloned(), [scoped.path(Location::Uploads { name })])).await?;
            OptionFuture::from(running.then(async || execute(&["daemon-reload"], &[0]).await)).await.transpose().map(drop)
        }
    }
}

pub(crate) async fn ensure_linger(on: Endpoint<'_>) -> Result<(), SupervisorError> {
    match on {
        Endpoint::Machine(machine) if managed(on, Scope::System).await? => {
            let user = machine.user();
            let read = ran(on, command(on, Scope::User, "loginctl").args(["--no-ask-password", "show-user", "--property=Linger", "--value", "--", user]), &[]).await?;
            match (read.1.status, read.1.stdout.trim_ascii()) {
                (0, b"yes") => Ok(()),
                _ => {
                    let enable = async |scope| ran(on, command(on, scope, "loginctl").args(["--no-ask-password", "enable-linger", "--", user]), &[]).await;
                    match enable(Scope::User).await? {
                        (_, zirbana_ssh::exec::CommandOutput { status: 0, .. }) => Ok(()),
                        answer if user == "root" => succeeded(on, answer).map(drop),
                        _ => succeeded(on, enable(Scope::System).await?).map(drop),
                    }
                }
            }?;
            let within = core::time::Duration::from(Stop::within());
            let run = async {
                let delays = ExponentialBuilder::default().with_min_delay(within / 100).with_max_delay(within / 10).without_max_times().build();
                for delay in delays {
                    if managed(on, Scope::User).await? {
                        return Ok(());
                    }
                    tokio::time::sleep(delay).await;
                }
                Ok(())
            };
            tokio::time::timeout(within, run).await.map_err(|_| SupervisorError::UserManager { name: user.to_owned() })?
        }
        _ => Ok(()),
    }
}

pub(crate) async fn control(on: Endpoint<'_>, JobKey { name, scope }: &JobKey, action: Control) -> Result<(), SupervisorError> {
    let unit = format!("{name}.service");
    let mut invocation = systemctl(on, *scope, *scope);
    let operation = match action {
        Control::Start | Control::Restart => {
            if *scope == Scope::User {
                ensure_linger(on).await?;
            }
            reset(on, *scope, &unit, action == Control::Restart).await?;
            match action {
                Control::Restart => "restart",
                _ => "start",
            }
        }
        Control::Stop => "stop",
        Control::Enable => "enable",
        Control::Disable => "disable",
        Control::Signal(signal) => {
            invocation.args(["--kill-whom=main", &format!("--signal=SIG{signal}")]);
            "kill"
        }
    };
    succeeded(on, ran(on, invocation.args([operation, "--", &unit]), &[]).await?).map(drop)
}

pub(crate) async fn reset(on: Endpoint<'_>, scope: Scope, unit: &str, starting_again: bool) -> Result<(), SupervisorError> {
    match units(on, scope, unit).await?.get(unit) {
        Some(activity) if starting_again || *activity == Activity::Failed => succeeded(on, ran(on, systemctl(on, scope, scope).args(["reset-failed", "--", unit]), &[]).await?).map(drop),
        _ => Ok(()),
    }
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

async fn units(on: Endpoint<'_>, scope: Scope, pattern: &str) -> Result<BTreeMap<String, Activity>, SupervisorError> {
    #[derive(Deserialize)]
    struct Unit {
        #[serde(rename = "unit")]
        name: String,
        active: Activity,
    }
    Ok(listed(on, scope, ["list-units", pattern]).await?.into_iter().map(|Unit { name, active }| (name, active)).collect())
}

async fn listed<T: DeserializeOwned>(on: Endpoint<'_>, scope: Scope, [listing, pattern]: [&str; 2]) -> Result<Vec<T>, SupervisorError> {
    let (command, answer) = ran(on, systemctl(on, scope, Scope::User).args([listing, "--all", "--output=json", pattern]), &[]).await?;
    let listed = succeeded(on, (command.clone(), answer))?;
    zirbana_document::wire::read(&listed.stdout).map_err(|source| SupervisorError::Undecoded { call: Call::Command { command }, source })
}

pub(crate) fn systemctl(on: Endpoint<'_>, scope: Scope, by: Scope) -> Invocation {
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

pub fn decode_status(name: &str, exit: u32, output: &str) -> Result<Shown, SupervisorError> { status(name, exit, output, &properties(output)) }

fn properties(output: &str) -> BTreeMap<&str, &str> { output.lines().filter_map(|line| line.split_once('=')).collect() }

fn status(name: &str, exit: u32, output: &str, properties: &BTreeMap<&str, &str>) -> Result<Shown, SupervisorError> {
    let failed = || SupervisorError::Status { supervisor: zirbana_document::host::Supervisor::Systemd, label: name.to_owned(), exit, output: output.to_owned() };
    let load = properties.get("LoadState").copied();
    let pid = properties.get("MainPID").and_then(|text| text.parse::<u32>().ok());
    let code = properties.get("ExecMainCode").and_then(|text| text.parse::<u8>().ok());
    let result = properties.get("ExecMainStatus").and_then(|text| text.parse::<u8>().ok());
    let masked = load == Some("masked");
    let status = match (exit, load, pid.map(NonZero::new), code, result) {
        (0 | 4, Some("not-found" | "masked"), _, _, _) | (0, _, Some(None), Some(0), Some(_)) => Some(Status::Unloaded),
        (0, _, Some(Some(pid)), Some(_), Some(_)) => Some(Status::Running { pid }),
        (0, _, Some(None), Some(1), Some(code)) => Some(Status::Exited { code }),
        (0, _, Some(None), Some(2 | 3), Some(signal)) => NonZero::new(signal).map(|signal| Status::Signalled { signal }),
        _ => None,
    }
    .ok_or_else(failed)?;
    let reload = match properties.get("NeedDaemonReload").copied() {
        Some("yes") => Ok(true),
        Some("no") | None => Ok(false),
        Some(_) => Err(failed()),
    }?;
    let activity = properties.get("ActiveState").map(|value| match *value {
        "active" => Activity::Active,
        "activating" => Activity::Activating,
        "reloading" | "refreshing" => Activity::Reloading,
        "deactivating" => Activity::Deactivating,
        "inactive" => Activity::Inactive,
        "failed" => Activity::Failed,
        _ => Activity::Other,
    });
    let enabled = match properties.get("UnitFileState").copied() {
        Some("enabled") => Some(true),
        Some("enabled-runtime" | "disabled" | "static" | "indirect") => Some(false),
        _ => None,
    };
    let fragment = properties.get("FragmentPath").filter(|path| !path.is_empty()).map(PathBuf::from);
    let drop_ins = properties.get("DropInPaths").copied().map_or_else(Vec::new, drop_in_paths);
    let restarts = properties.get("NRestarts").and_then(|value| value.parse().ok());
    Ok(Shown { status, reload, drop_ins, activity, enabled, fragment, masked, restarts })
}

fn drop_in_paths(raw: &str) -> Vec<PathBuf> {
    let mut remaining = raw.trim_ascii();
    iter::from_fn(|| {
        let current = remaining;
        (!current.is_empty()).then(|| {
            let split = current.match_indices(".conf").find_map(|(index, marker)| {
                let end = index + marker.len();
                let after = current.get(end..)?.strip_prefix(' ')?.trim_start_matches(' ');
                after.starts_with('/').then_some((current.get(..end)?, after))
            });
            match split {
                Some((path, next)) => {
                    remaining = next;
                    PathBuf::from(path)
                }
                None => PathBuf::from(mem::take(&mut remaining)),
            }
        })
    })
    .collect()
}
