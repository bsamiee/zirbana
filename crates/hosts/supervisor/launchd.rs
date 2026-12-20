use core::iter;
use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use backon::{BackoffBuilder, ExponentialBuilder};
use croner::time::days_in_month;
use futures::future::OptionFuture;
use futures::{StreamExt, future, stream};
use itertools::{Either, iproduct};
use nonempty_collections::NEVec;
use plist::Value;
use serde::{Deserialize, Serialize};
use tokio::time;
use validated::Validated;
use zirbana_document::host::paths::{Directory, EngineHome, Location};
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::{CommandLine, Daemon, Limits, Logs};
use zirbana_document::measure::Size;
use zirbana_document::names::VariableName;
use zirbana_document::process::{Keep, Restart, Start, Stop};

use crate::endpoint::{Endpoint, command, contents, laid, ran, removed, succeeded};
use crate::error::SupervisorError;
use crate::jobs::{Act, Change, Control, File, Filed, JobKey, Kind, Shown, Status, job_path, text};
use crate::schedule::{Recurrence, Schedule, ScheduledJob};

// --- [CONSTANTS] -----------------------------------------------------------------------

const HERE: Endpoint<'static> = Endpoint::Here(Os::Macos);

// --- [MODELS] --------------------------------------------------------------------------

#[serde_with::skip_serializing_none]
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Job<'job> {
    environment_variables: Option<BTreeMap<&'job str, &'job str>>,
    exit_time_out: Option<u64>,
    hard_resource_limits: Option<ResourceLimits>,
    keep_alive: Option<KeepAlive>,
    label: &'job str,
    limit_load_to_session_type: &'static [&'static str],
    #[serde(rename = "LowPriorityIO")]
    low_priority_io: Option<bool>,
    nice: Option<u8>,
    program_arguments: Vec<&'job str>,
    run_at_load: bool,
    soft_resource_limits: Option<ResourceLimits>,
    standard_error_path: &'job str,
    standard_out_path: &'job str,
    start_calendar_interval: Option<BTreeSet<Calendar>>,
    start_interval: Option<u64>,
    user_name: Option<&'job str>,
    working_directory: Option<&'job str>,
    zirbana_logs_max_files: NonZero<u32>,
    zirbana_logs_max_size: NonZero<u64>,
}

impl<'job> Job<'job> {
    fn new(name: &'job str, scope: Scope, program: impl Iterator<Item = &'job str>, log: &'job str, Logs { max_size: Size(limit), max_files }: Logs) -> Self {
        let sessions: &'static [&'static str] = match scope {
            Scope::User => &["Aqua", "Background"],
            Scope::System => &["System"],
        };
        Self {
            environment_variables: None,
            exit_time_out: None,
            hard_resource_limits: None,
            keep_alive: None,
            label: name,
            limit_load_to_session_type: sessions,
            low_priority_io: None,
            nice: None,
            program_arguments: program.collect(),
            run_at_load: true,
            soft_resource_limits: None,
            standard_error_path: log,
            standard_out_path: log,
            start_calendar_interval: None,
            start_interval: None,
            user_name: None,
            working_directory: None,
            zirbana_logs_max_files: max_files,
            zirbana_logs_max_size: limit,
        }
    }

    fn written(&self) -> Result<Vec<u8>, SupervisorError> {
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, self).map_err(|source| SupervisorError::PropertyList { name: self.label.to_owned(), source })?;
        Ok(bytes)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Held {
    program: Option<String>,
    program_arguments: Option<Vec<String>>,
    zirbana_logs_max_files: Option<Value>,
    zirbana_logs_max_size: Option<Value>,
}

pub(crate) fn is_scheduled(bytes: &[u8]) -> bool { plist::from_bytes::<plist::Dictionary>(bytes).is_ok_and(|file| file.contains_key("StartCalendarInterval") || file.contains_key("StartInterval")) }

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "PascalCase")]
struct ResourceLimits {
    number_of_files: NonZero<u32>,
}

#[derive(Serialize)]
#[serde(untagged, rename_all_fields = "PascalCase")]
enum KeepAlive {
    Always(bool),
    Exited { successful_exit: bool },
}

#[derive(Default, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Calendar {
    month: Option<u16>,
    day: Option<u16>,
    weekday: Option<u16>,
    hour: Option<u16>,
    minute: u16,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn job(name: &str, program: &str, daemon: &Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>, log: &str, cwd: &str) -> Result<Vec<u8>, SupervisorError> {
    let Daemon {
        id: _,
        command: CommandLine { program: _, arguments },
        binary: _,
        scope,
        env,
        cwd: _,
        user,
        limits: Limits { memory: _, cpus: _, files },
        after: _,
        logs,
        keep: Keep { start: _, restart, attempts: _, ready: _, stop: Stop { signal: _, within } },
        on: (),
    } = daemon;
    let alive = match restart {
        Restart::Never => None,
        Restart::OnFailure => Some(KeepAlive::Exited { successful_exit: false }),
        Restart::Always => Some(KeepAlive::Always(true)),
    };
    let limits = files.map(|number_of_files| ResourceLimits { number_of_files });
    let program = iter::once(program).chain(arguments.iter().map(String::as_str));
    let job = Job {
        environment_variables: Some(variables(env)),
        exit_time_out: Some(within.seconds().unsigned_abs()),
        hard_resource_limits: limits,
        keep_alive: alive,
        soft_resource_limits: limits,
        user_name: user.as_ref().map(AsRef::as_ref),
        working_directory: Some(cwd),
        ..Job::new(name, *scope, program, log, logs.unwrap_or_default())
    };
    job.written()
}

pub(crate) fn scheduled(job: &ScheduledJob<'_>, home: EngineHome<'_>, background: bool) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
    let ScheduledJob { job: JobKey { name, scope }, schedule, command: CommandLine { program, arguments }, env, cwd } = job;
    let platform = Os::Macos;
    let (start_calendar_interval, start_interval) = match schedule {
        Schedule::Calendar { patterns: _, zone: Some(zone) } => Err(SupervisorError::ScheduleTimeZone { platform, zone: format!("{zone:?}") }),
        Schedule::Calendar { patterns: _, zone: None } | Schedule::Interval(_) => match job.timing(platform, rows)? {
            Either::Left(rows) => Ok((Some(rows), None)),
            Either::Right(every) if every.subsec_nanos() == 0 => Ok((None, Some(every.as_secs()))),
            Either::Right(every) => Err(SupervisorError::Interval { platform, every }),
        },
    }?;
    let (log, cwd) = (text(home.path(Location::Log { name }))?, cwd.map(|path| text(path.to_owned())).transpose()?);
    let program = iter::chain([program.as_ref()], arguments.iter().map(String::as_str));
    let list = Job {
        environment_variables: (!env.is_empty()).then(|| variables(env)),
        low_priority_io: background.then_some(true),
        nice: background.then_some(1),
        run_at_load: background,
        start_calendar_interval,
        start_interval,
        working_directory: cwd.as_deref(),
        ..Job::new(name, *scope, program, &log, Logs::default())
    };
    Ok(BTreeMap::from([(job_path(platform, home, name, Start::Login), File { kind: Kind::List, bytes: list.written()? })]))
}

fn rows(Recurrence { years, months, days, from_end, weekdays, hours, minutes, seconds }: Recurrence) -> Option<Vec<Calendar>> {
    let each = |stated: Vec<u16>, every: RangeInclusive<u16>| if stated.is_empty() { every.collect() } else { stated };
    let dates = match (weekdays.as_slice(), months.as_slice(), days.as_slice()) {
        ([], [], []) => Some(vec![Calendar::default()]),
        (weekdays, [], []) => Some(weekdays.iter().map(|&weekday| Calendar { weekday: Some(weekday), ..Calendar::default() }).collect()),
        ([], [], days) if days.iter().all(|&day| day <= 28) => Some(days.iter().map(|&day| Calendar { day: Some(day), ..Calendar::default() }).collect()),
        ([], ..) => {
            let dates = iproduct!(each(months, 1..=12), each(days, 1..=31)).filter(|&(month, day)| u32::from(day) <= days_in_month(2_024, month.into()));
            dates.map(|(month, day)| ((month, day) != (2, 29)).then(|| Calendar { month: Some(month), day: Some(day), ..Calendar::default() })).collect()
        }
        _ => None,
    };
    let dates = dates.filter(|_| years.is_empty() && !from_end && seconds == [0])?;
    let hours = match (hours.as_slice(), dates.iter().any(|date| date.day.is_some())) {
        ([], false) => vec![None],
        _ => each(hours, 0..=23).into_iter().map(Some).collect(),
    };
    Some(iproduct!(dates, hours, each(minutes, 0..=59)).map(|(date, hour, minute)| Calendar { hour, minute, ..date }).collect())
}

fn variables(env: &BTreeMap<VariableName, String>) -> BTreeMap<&str, &str> {
    iter::chain([("PATH", Os::Macos.default_path())], env.iter().map(|(key, value)| (key.as_ref(), value.as_str()))).collect()
}

pub(crate) fn parsed(bytes: &[u8]) -> Option<Filed> {
    let Held { program, program_arguments, zirbana_logs_max_files, zirbana_logs_max_size } = plist::from_bytes(bytes).ok()?;
    let counted = |value: Option<Value>| value.as_ref().and_then(Value::as_unsigned_integer).and_then(NonZero::new);
    let files = counted(zirbana_logs_max_files).and_then(|value| NonZero::<u32>::try_from(value).ok());
    let words = program.into_iter().chain(program_arguments.into_iter().flatten());
    let logs = counted(zirbana_logs_max_size).map(|limit| Logs { max_size: Size(limit), max_files: files.unwrap_or(Logs::default().max_files) });
    Some(Filed { logs, words: words.collect() })
}

pub(crate) async fn observed(prefix: &str, bound: NonZero<usize>) -> Result<BTreeMap<JobKey, Shown>, NEVec<SupervisorError>> {
    let listed = async |scope: Scope| -> Result<Vec<(String, Scope, bool)>, SupervisorError> {
        let resolved = match scope {
            Scope::User => user_domain().await?,
            Scope::System => ("system".to_owned(), None),
        };
        let printed = match resolved {
            (_, Some(output)) => output,
            (name, None) => String::from_utf8_lossy_owned(succeeded(HERE, ran(HERE, command(HERE, Scope::User, "launchctl").args(["print", &name]), &[]).await?)?.stdout),
        };
        Ok(labels(&printed, prefix)
            .into_iter()
            .map(|label| {
                let off = disabled(&printed, &label);
                (label, scope, off)
            })
            .collect())
    };
    let (user, system) = future::join(listed(Scope::User), listed(Scope::System)).await;
    let jobs = Validated::from(user).map2(Validated::from(system), iter::chain).ok()?;
    let read = stream::iter(jobs).map(async |(label, scope, off)| read_status(scope, &label).await.map(|answer| (JobKey::new(label, scope), Shown { enabled: off.then_some(false), ..answer })));
    read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()
}

pub(crate) async fn read_status(scope: Scope, name: &str) -> Result<Shown, SupervisorError> {
    let (_, answer) = ran(HERE, command(HERE, scope, "launchctl").args(["list", name]), &[]).await?;
    decode_status(name, answer.status, &String::from_utf8_lossy(&answer.stdout))
}

async fn booted_out(scope: Scope, target: &str) -> Result<(), SupervisorError> {
    let default = core::time::Duration::from(Stop::within());
    let inspected = time::timeout(default, ran(HERE, command(HERE, Scope::User, "launchctl").args(["print", target]), &[])).await;
    let grace = inspected.ok().and_then(Result::ok).and_then(|(_, answer)| {
        String::from_utf8_lossy(&answer.stdout).lines().find_map(|line| {
            let seconds = line.strip_prefix('\t')?.strip_prefix("exit timeout = ")?.parse::<NonZero<u64>>().ok()?;
            Some(core::time::Duration::from_secs(seconds.get()))
        })
    });
    let within = grace.unwrap_or(default).saturating_add(default);
    time::timeout(within, async {
        let (waited, (invocation, answer)) = match ran(HERE, command(HERE, scope, "launchctl").args(["bootout", "--wait", target]), &[]).await? {
            (_, answer) if answer.status == 64 => (false, ran(HERE, command(HERE, scope, "launchctl").args(["bootout", target]), &[]).await?),
            answer => (true, answer),
        };
        match (answer.status, waited) {
            (0, true) | (3 | 112 | 113, _) => Ok(()),
            (0, false) | (36, _) => {
                let delays = ExponentialBuilder::default().with_min_delay(core::time::Duration::from_millis(50)).with_max_delay(within / 20).without_max_times().build();
                for delay in delays {
                    let (inspection, printed) = ran(HERE, command(HERE, scope, "launchctl").args(["print", target]), &[]).await?;
                    match printed.status {
                        3 | 112 | 113 => return Ok(()),
                        0 => time::sleep(delay).await,
                        _ => return succeeded(HERE, (inspection, printed)).map(drop),
                    }
                }
                Ok(())
            }
            _ => succeeded(HERE, (invocation, answer)).map(drop),
        }
    })
    .await
    .map_err(|_| SupervisorError::Stalled { call: crate::error::Call::Command { command: format!("launchctl bootout {target}") }, within })?
}

pub(crate) async fn apply(home: &Path, change: &Change) -> Result<(), SupervisorError> {
    let Change { job: JobKey { name, scope }, act, .. } = change;
    let scoped = EngineHome::new(*scope, home);
    let install = async |files: &BTreeMap<_, _>| {
        let logs = scoped.path(Location::Directory(Directory::Logs));
        succeeded(HERE, ran(HERE, command(HERE, *scope, "mkdir").arg("-p").arg(logs), &[]).await?)?;
        laid(HERE, home, change, files).await
    };
    match act {
        Act::Unchanged | Act::Blocked(_) => Ok(()),
        Act::Write(files) => install(files).await,
        Act::Remove(paths) => {
            let domain = domain(*scope).await?;
            let target = format!("{domain}/{name}");
            booted_out(*scope, &target).await?;
            removed(HERE, *scope, iter::chain(paths.iter().cloned(), [scoped.path(Location::Uploads { name })])).await
        }
        Act::Load(files) | Act::Reload(files) => {
            let domain = domain(*scope).await?;
            let target = format!("{domain}/{name}");
            install(files).await?;
            let reloading = matches!(act, Act::Reload(_));
            OptionFuture::from(reloading.then(|| booted_out(*scope, &target))).await.transpose()?;
            if let Some((job, _)) = files.iter().find(|(_, file)| matches!(file.kind, Kind::List)) {
                let enabling = disabled(&String::from_utf8_lossy(&succeeded(HERE, ran(HERE, command(HERE, Scope::User, "launchctl").args(["print-disabled", &domain]), &[]).await?)?.stdout), name);
                if enabling {
                    succeeded(HERE, ran(HERE, command(HERE, *scope, "launchctl").args(["enable", &target]), &[]).await?)?;
                }
                let bootstrap_now = reloading
                    || match read_status(*scope, name).await?.status {
                        Status::Running { .. } => false,
                        Status::Exited { .. } | Status::Signalled { .. } => {
                            booted_out(*scope, &target).await?;
                            true
                        }
                        Status::Unloaded => true,
                    };
                if bootstrap_now {
                    let bootstrap = [OsStr::new("bootstrap"), OsStr::new(&domain), job.as_os_str()];
                    succeeded(HERE, ran(HERE, command(HERE, *scope, "launchctl").args(bootstrap), &[]).await?).map(drop)
                } else {
                    Ok(())
                }
            } else {
                Ok(())
            }
        }
    }
}

pub(crate) async fn stop(scope: Scope, name: &str) -> Result<(), SupervisorError> {
    let domain = domain(scope).await?;
    booted_out(scope, &format!("{domain}/{name}")).await
}

pub(crate) async fn resume(scope: Scope, file: &Path) -> Result<(), SupervisorError> {
    let domain = domain(scope).await?;
    let arguments = [OsStr::new("bootstrap"), OsStr::new(&domain), file.as_os_str()];
    succeeded(HERE, ran(HERE, command(HERE, scope, "launchctl").args(arguments), &[]).await?).map(drop)
}

pub(crate) async fn control(home: &Path, JobKey { name, scope }: &JobKey, action: Control) -> Result<(), SupervisorError> {
    let domain = domain(*scope).await?;
    let target = format!("{domain}/{name}");
    let mut invocation = command(HERE, *scope, "launchctl");
    match action {
        Control::Start | Control::Restart => {
            let restart = (action == Control::Restart).then_some("-k");
            let started = ran(HERE, invocation.arg("kickstart").args(restart).arg(&target), &[]).await?;
            match started.1.status {
                113 => {
                    let scoped = EngineHome::new(*scope, home);
                    let [installed, manual] = [Start::Login, Start::Manual].map(|start| job_path(Os::Macos, scoped, name, start));
                    let held = contents(HERE, *scope, [installed.as_path(), manual.as_path()]).await?;
                    let (file, bytes) = [&installed, &manual].into_iter().find_map(|file| held.get(file).map(|bytes| (file, bytes))).ok_or_else(|| crate::endpoint::failed(HERE, started))?;
                    resume(*scope, file).await?;
                    let runs_on_load = plist::from_bytes::<plist::Dictionary>(bytes).is_ok_and(|dict| dict.get("RunAtLoad").and_then(Value::as_boolean) == Some(true));
                    if runs_on_load {
                        Ok(())
                    } else {
                        succeeded(HERE, ran(HERE, command(HERE, *scope, "launchctl").args(["kickstart", &target]), &[]).await?).map(drop)
                    }
                }
                _ => succeeded(HERE, started).map(drop),
            }
        }
        Control::Stop => booted_out(*scope, &target).await,
        Control::Enable | Control::Disable => {
            let operation = match action {
                Control::Enable => "enable",
                _ => "disable",
            };
            succeeded(HERE, ran(HERE, invocation.args([operation, &target]), &[]).await?).map(drop)
        }
        Control::Signal(signal) => succeeded(HERE, ran(HERE, invocation.args(["kill", &format!("SIG{signal}"), &target]), &[]).await?).map(drop),
    }
}

async fn user_domain() -> Result<(String, Option<String>), SupervisorError> {
    let uid = rustix::process::getuid().as_raw();
    let gui = format!("gui/{uid}");
    let answered = ran(HERE, command(HERE, Scope::User, "launchctl").args(["print", &gui]), &[]).await?;
    match answered.1.status {
        0 => Ok((gui, Some(String::from_utf8_lossy_owned(answered.1.stdout)))),
        112 | 113 => Ok((format!("user/{uid}"), None)),
        _ => succeeded(HERE, answered).map(|output| (gui, Some(String::from_utf8_lossy_owned(output.stdout)))),
    }
}

async fn domain(scope: Scope) -> Result<String, SupervisorError> {
    match scope {
        Scope::System => Ok("system".to_owned()),
        Scope::User => user_domain().await.map(|(name, _)| name),
    }
}

pub fn decode_status(name: &str, exit: u32, output: &str) -> Result<Shown, SupervisorError> {
    #[derive(Deserialize)]
    struct Listed {
        #[serde(rename = "PID")]
        pid: Option<NonZero<u32>>,
        #[serde(rename = "LastExitStatus")]
        wait: Option<u16>,
    }
    let output = output.trim_ascii_end();
    let status = match exit {
        112 | 113 => Some(Status::Unloaded),
        0 => plist::from_reader_ascii(output.strip_suffix(';').unwrap_or(output).as_bytes()).ok().and_then(|Listed { pid, wait }| match (pid, wait) {
            (Some(pid), _) => Some(Status::Running { pid }),
            (None, Some(wait)) => {
                let exited = ExitStatus::from_raw(i32::from(wait));
                match (exited.code(), exited.signal()) {
                    (Some(code), None) => u8::try_from(code).ok().map(|code| Status::Exited { code }),
                    (None, Some(signal)) => u8::try_from(signal).ok().and_then(NonZero::new).map(|signal| Status::Signalled { signal }),
                    _ => None,
                }
            }
            (None, None) => None,
        }),
        _ => None,
    };
    status.map(|status| Shown { status, ..Shown::default() }).ok_or_else(|| SupervisorError::Status {
        supervisor: zirbana_document::host::Supervisor::Launchd,
        label: name.to_owned(),
        exit,
        output: output.to_owned(),
    })
}

fn section<'text>(printed: &'text str, header: &'static str) -> impl Iterator<Item = &'text str> {
    printed.lines().map(str::trim).skip_while(move |line| line.strip_suffix(" = {") != Some(header)).skip(1).take_while(|line| line.strip_prefix('}').is_none())
}

#[must_use]
pub fn disabled(printed: &str, label: &str) -> bool {
    section(printed, "disabled services").any(|line| line.strip_prefix('"').and_then(|line| line.strip_prefix(label)).and_then(|line| line.strip_prefix('"')) == Some(" => disabled"))
}

#[must_use]
pub fn labels(printed: &str, prefix: &str) -> BTreeSet<String> {
    let listed = section(printed, "services").filter_map(|line| line.rsplit_once(char::is_whitespace));
    listed.map(|(_, label)| label).filter(|label| label.starts_with(prefix)).map(str::to_owned).collect()
}
