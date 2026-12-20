use core::iter;
use core::num::{NonZero, TryFromIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::Cursor;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use futures::future::OptionFuture;
use futures::{StreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use plist::Value;
use serde::{Deserialize, Serialize};
use tokio::time::{self, Instant};
use validated::Validated;
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::{CommandLine, Daemon, Limits, Logs};
use zirbana_document::measure::Size;
use zirbana_document::process::{Keep, Restart, Start, Stop};
use zirbana_plan::folder::{EngineHome, Own, Subfolder, kept};
use zirbana_plan::keep::HOUSEKEEPING_MINUTES;

use crate::endpoint::{command, laid, ran, removed, succeeded};
use crate::jobs::{Act, Change, Filed, JobKey, Kind, Shown, Status, folder};
use crate::schedule::Schedule;
use crate::endpoint::Endpoint;
use crate::error::SupervisorError;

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
    start_calendar_interval: Option<Vec<Calendar>>,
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

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
#[serde_with::skip_serializing_none]
struct Calendar {
    hour: Option<i8>,
    minute: i8,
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
    let variables = iter::once(("PATH", Os::Macos.default_path())).chain(env.iter().map(|(key, value)| (key.as_ref(), value.as_str())));
    let alive = match restart {
        Restart::Never => None,
        Restart::OnFailure => Some(KeepAlive::Exited { successful_exit: false }),
        Restart::Always => Some(KeepAlive::Always(true)),
    };
    let limits = files.map(|number_of_files| ResourceLimits { number_of_files });
    let program = iter::once(program).chain(arguments.iter().map(String::as_str));
    let job = Job {
        environment_variables: Some(variables.collect()),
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

pub(crate) fn timer<'list>(name: &'list str, scope: Scope, removed: &'list [String; 4], tended: impl Iterator<Item = &'list str>, log: &'list str) -> Result<Vec<u8>, SupervisorError> {
    const WRAPPER: &str = r#"test -e "$5" || { rm -f "$1" "$2"; rmdir "$3" "$4"; exec launchctl remove "$0"; }; shift 4; exec "$@""#;
    let minutes = (0..60).step_by(HOUSEKEEPING_MINUTES.into()).map(|minute| Calendar { hour: None, minute });
    let words = iter::chain(["/bin/sh", "-c", WRAPPER, name], removed.iter().map(String::as_str)).chain(tended);
    let job = Job { low_priority_io: Some(true), nice: Some(1), start_calendar_interval: Some(minutes.collect()), ..Job::new(name, scope, words, log, Logs::default()) };
    job.written()
}

pub(crate) fn scheduled(name: &str, scope: Scope, command: &CommandLine, cwd: Option<&str>, log: &str, schedule: Schedule<'_>) -> Result<Vec<u8>, SupervisorError> {
    let (start_calendar_interval, start_interval) = match schedule {
        Schedule::Daily(times) => {
            let convert = |time: jiff::civil::Time| {
                (time.second() == 0 && time.subsec_nanosecond() == 0)
                    .then(|| Calendar { hour: Some(time.hour()), minute: time.minute() })
                    .ok_or(SupervisorError::Schedule { platform: Os::Macos, time })
            };
            (Some(times.iter().copied().sorted_unstable().dedup().map(convert).collect::<Result<_, _>>()?), None)
        }
        Schedule::Interval(every) => {
            let period = core::time::Duration::from(every);
            (period.subsec_nanos() == 0).ok_or(SupervisorError::Interval { platform: Os::Macos, every: period })?;
            (None, Some(period.as_secs()))
        }
    };
    let program = iter::once(command.program.as_ref()).chain(command.arguments.iter().map(String::as_str));
    Job { run_at_load: false, start_calendar_interval, start_interval, working_directory: cwd, ..Job::new(name, scope, program, log, Logs::default()) }.written()
}

pub(crate) fn parsed(bytes: &[u8]) -> Option<Filed> {
    let mut events = plist::stream::Reader::new(Cursor::new(bytes));
    let held = serde_path_to_error::deserialize(&mut plist::Deserializer::new(&mut events));
    match held {
        Ok(Held { program, program_arguments, zirbana_logs_max_files, zirbana_logs_max_size }) if events.next().is_none() => {
            let counted = |value: Option<Value>| value.as_ref().and_then(Value::as_unsigned_integer).and_then(NonZero::new);
            let files = match counted(zirbana_logs_max_files).map(NonZero::<u32>::try_from) {
                Some(Ok(kept)) => Some(kept),
                Some(Err(TryFromIntError { .. })) | None => None,
            };
            let words = program.into_iter().chain(program_arguments.into_iter().flatten());
            let logs = counted(zirbana_logs_max_size).map(|limit| Logs { max_size: Size(limit), max_files: files.unwrap_or(Logs::default().max_files) });
            Some(Filed { logs, words: words.collect() })
        }
        Ok(_) | Err(serde_path_to_error::Error { .. }) => None,
    }
}

pub(crate) async fn observed(prefix: &str, bound: NonZero<usize>) -> Result<BTreeMap<JobKey, Shown>, NEVec<SupervisorError>> {
    let listed = async |scope: Scope| -> Result<Vec<(String, Scope)>, SupervisorError> {
        let printed = succeeded(HERE, ran(HERE, command(HERE, Scope::User, "launchctl").arg("print").arg(domain(scope).await?), &[]).await?)?;
        Ok(labels(&String::from_utf8_lossy(&printed.stdout), prefix).into_iter().map(|label| (label, scope)).collect())
    };
    let (user, system) = future::join(listed(Scope::User), listed(Scope::System)).await;
    let jobs = Validated::from(user).map2(Validated::from(system), iter::chain).ok()?;
    let read = stream::iter(jobs).map(async |(label, scope)| read_status(scope, &label).await.map(|answer| (JobKey::new(label, scope), answer)));
    read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()
}

pub(crate) async fn read_status(scope: Scope, name: &str) -> Result<Shown, SupervisorError> {
    let (_, answer) = ran(HERE, command(HERE, scope, "launchctl").args(["list", name]), &[]).await?;
    decode_status(name, answer.status, &String::from_utf8_lossy(&answer.stdout))
}

pub(crate) async fn apply(home: &Path, change: &Change) -> Result<(), SupervisorError> {
    async fn booted_out(scope: Scope, target: &str) -> Result<(), SupervisorError> {
        let (invocation, answer) = ran(HERE, command(HERE, scope, "launchctl").args(["bootout", target]), &[]).await?;
        match answer.status {
            0 | 3 | 113 => Ok(()),
            36 => {
                let started = Instant::now();
                loop {
                    let (invocation, answer) = ran(HERE, command(HERE, scope, "launchctl").args(["print", target]), &[]).await?;
                    match answer.status {
                        3 | 113 => break Ok(()),
                        0 => time::sleep(started.elapsed()).await,
                        _ => break succeeded(HERE, (invocation, answer)).map(drop),
                    }
                }
            }
            _ => succeeded(HERE, (invocation, answer)).map(drop),
        }
    }
    let Change { job: JobKey { name, scope }, act, .. } = change;
    let scoped = EngineHome::new(*scope, home);
    let install = async |files: &BTreeMap<_, _>| {
        let logs = kept(scoped, Own::In(Subfolder::Logs));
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
            removed(HERE, *scope, iter::chain(paths.iter().cloned(), [kept(scoped, Own::Uploads { name })])).await
        }
        Act::Load(files) | Act::Reload(files) => {
            let domain = domain(*scope).await?;
            let target = format!("{domain}/{name}");
            OptionFuture::from(matches!(act, Act::Reload(_)).then(|| booted_out(*scope, &target))).await.transpose()?;
            install(files).await?;
            if let Some((job, _)) = files.iter().find(|(_, file)| matches!(file.kind, Kind::List)) {
                let enabling = job.starts_with(folder(Os::Macos, scoped))
                    && disabled(&String::from_utf8_lossy(&succeeded(HERE, ran(HERE, command(HERE, Scope::User, "launchctl").args(["print-disabled", &domain]), &[]).await?)?.stdout), name);
                if enabling {
                    succeeded(HERE, ran(HERE, command(HERE, *scope, "launchctl").args(["enable", &target]), &[]).await?)?;
                }
                let bootstrap = [OsStr::new("bootstrap"), OsStr::new(&domain), job.as_os_str()];
                succeeded(HERE, ran(HERE, command(HERE, *scope, "launchctl").args(bootstrap), &[]).await?).map(drop)
            } else {
                Ok(())
            }
        }
    }
}

async fn domain(scope: Scope) -> Result<String, SupervisorError> {
    match scope {
        Scope::System => Ok("system".to_owned()),
        Scope::User => {
            let uid = rustix::process::getuid().as_raw();
            let console = fs_err::tokio::metadata("/dev/console").await?.uid();
            Ok(format!("{}/{uid}", if console == uid { "gui" } else { "user" }))
        }
    }
}

pub fn decode_status(name: &str, exit: u32, output: &str) -> Result<Shown, SupervisorError> {
    let fields = output.lines().filter_map(|line| line.strip_prefix('\t')?.strip_suffix(';')?.split_once(" = ")).collect::<BTreeMap<_, _>>();
    let pid = fields.get("\"PID\"").map(|text| text.parse::<NonZero<u32>>());
    let wait = fields.get("\"LastExitStatus\"").and_then(|text| text.parse::<u16>().ok()).map(u16::to_le_bytes);
    let status = match (exit, pid, wait) {
        (113, _, _) => Some(Status::Unloaded),
        (0, Some(Ok(pid)), _) => Some(Status::Running { pid }),
        (0, None, Some([0 | 0x80, code])) => Some(Status::Exited { code }),
        (0, None, Some([low, _])) => NonZero::new(low & 0x7F).filter(|signal| signal.get() < 0x7F).map(|signal| Status::Signalled { signal }),
        _ => None,
    };
    status.map(|status| Shown { status, reload: false, drop_ins: Vec::new() }).ok_or_else(|| SupervisorError::Status {
        supervisor: zirbana_document::host::Supervisor::Launchd,
        label: name.to_owned(),
        exit,
        output: output.to_owned(),
    })
}

#[must_use]
pub fn disabled(printed: &str, label: &str) -> bool {
    printed.lines().any(|line| line.trim().strip_prefix('"').and_then(|line| line.strip_prefix(label)).and_then(|line| line.strip_prefix('"')) == Some(" => disabled"))
}

#[must_use]
pub fn labels(printed: &str, prefix: &str) -> BTreeSet<String> {
    let section = printed.lines().map(str::trim).skip_while(|line| line.strip_suffix(" = {") != Some("services")).skip(1);
    let listed = section.take_while(|line| line.strip_prefix('}').is_none()).filter_map(|line| line.rsplit_once(char::is_whitespace));
    listed.map(|(_, label)| label).filter(|label| label.starts_with(prefix)).map(str::to_owned).collect()
}
