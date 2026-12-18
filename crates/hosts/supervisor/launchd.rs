use core::iter;
use core::num::{NonZero, TryFromIntError};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Cursor;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use futures::future::OptionFuture;
use futures::{StreamExt as _, TryStreamExt as _, future, stream};
use nonempty_collections::NEVec;
use plist::Value;
use serde::{Deserialize, Serialize};
use tokio::time::{self, Instant};
use validated::Validated;
use zirbana_document::{CommandLine, Daemon, Keep, Limits, Logs, Os, Restart, Scope, Size, Start, Stop};
use zirbana_plan::{EngineHome, HOUSEKEEPING_MINUTES, Own, Subfolder, kept};

use crate::control::{command, laid, ran, removed, succeeded};
use crate::daemon::{Act, Change, Filed, Kind, Shown, decode_status, disabled, folder, labels};
use crate::{Endpoint, SupervisorError};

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
            user_name: None,
            working_directory: None,
            zirbana_logs_max_files: max_files,
            zirbana_logs_max_size: limit,
        }
    }

    #[expect(clippy::expect_used, reason = "`plist` writes a record of text, numbers, flags, lists, and maps into a `Vec<u8>`, which meets no I/O")]
    fn written(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, self).expect("a property list written into memory");
        bytes
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Held {
    program_arguments: Option<Value>,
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
struct Calendar {
    minute: u16,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn job(name: &str, program: &str, daemon: &Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>, log: &str, cwd: &str) -> Vec<u8> {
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

pub(crate) fn timer<'list>(name: &'list str, scope: Scope, removed: &'list [String; 4], tended: impl Iterator<Item = &'list str>, log: &'list str) -> Vec<u8> {
    const WRAPPER: &str = r#"test -e "$5" || { rm -f "$1" "$2"; rmdir "$3" "$4"; exec launchctl remove "$0"; }; shift 4; exec "$@""#;
    let minutes = (0..60).step_by(HOUSEKEEPING_MINUTES.into()).map(|minute| Calendar { minute });
    let words = iter::chain(["/bin/sh", "-c", WRAPPER, name], removed.iter().map(String::as_str)).chain(tended);
    let job = Job { low_priority_io: Some(true), nice: Some(1), start_calendar_interval: Some(minutes.collect()), ..Job::new(name, scope, words, log, Logs::default()) };
    job.written()
}

pub(crate) fn parsed(bytes: &[u8]) -> Filed {
    let mut events = plist::stream::Reader::new(Cursor::new(bytes));
    let held = serde_path_to_error::deserialize(&mut plist::Deserializer::new(&mut events));
    match held {
        Ok(Held { program_arguments, zirbana_logs_max_files, zirbana_logs_max_size }) if events.next().is_none() => {
            let counted = |value: Option<Value>| value.as_ref().and_then(Value::as_unsigned_integer).and_then(NonZero::new);
            let files = match counted(zirbana_logs_max_files).map(NonZero::<u32>::try_from) {
                Some(Ok(kept)) => Some(kept),
                Some(Err(TryFromIntError { .. })) | None => None,
            };
            let words = program_arguments.and_then(Value::into_array).into_iter().flatten().filter_map(Value::into_string);
            let logs = counted(zirbana_logs_max_size).map(|bytes| Logs { max_size: Size(bytes), max_files: files.unwrap_or(Logs::default().max_files) });
            Filed { logs, words: words.collect() }
        }
        Ok(_) | Err(serde_path_to_error::Error { .. }) => Filed::default(),
    }
}

pub(crate) async fn observed(prefix: &str, bound: NonZero<usize>) -> Result<BTreeMap<(String, Scope), Shown>, NEVec<SupervisorError>> {
    let listed = async |scope: Scope| -> Result<Vec<(String, Scope)>, SupervisorError> {
        let printed = succeeded(HERE, ran(HERE, command(HERE, Scope::User, "launchctl").arg("print").arg(domain(scope).await?), &[]).await?)?;
        Ok(labels(&String::from_utf8_lossy(&printed.stdout), prefix).into_iter().map(|label| (label, scope)).collect())
    };
    let (user, system) = future::join(listed(Scope::User), listed(Scope::System)).await;
    let jobs = Validated::from(user).map2(Validated::from(system), iter::chain).ok()?;
    let read = stream::iter(jobs).map(async |(label, scope)| read_status(scope, &label).await.map(|answer| ((label, scope), answer)));
    read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()
}

pub(crate) async fn read_status(scope: Scope, name: &str) -> Result<Shown, SupervisorError> {
    let (_, answer) = ran(HERE, command(HERE, scope, "launchctl").args(["list", name]), &[]).await?;
    decode_status(Os::Macos, name, answer.status, &String::from_utf8_lossy(&answer.stdout))
}

pub(crate) async fn changed(home: &Path, change: &Change) -> Result<(), SupervisorError> {
    async fn booted_out(scope: Scope, target: &str) -> Result<(), SupervisorError> {
        let started = Instant::now();
        stream::try_unfold((), async |()| {
            let (command, answer) = ran(HERE, command(HERE, scope, "launchctl").args(["bootout", target]), &[]).await?;
            match answer.status {
                3 | 113 => Ok(None),
                0 | 36 => {
                    time::sleep(started.elapsed()).await;
                    Ok(Some(((), ())))
                }
                _ => succeeded(HERE, (command, answer)).map(|_| None),
            }
        })
        .try_collect::<()>()
        .await
    }
    let Change { name, scope, act, upload: _, ready: _ } = change;
    let (written, removal, stopping, loading) = match act {
        Act::Load(files) => (Some(files), None, false, true),
        Act::Write(files) => (Some(files), None, false, false),
        Act::Reload(files) => (Some(files), None, true, true),
        Act::Remove(paths) => (None, Some(paths), true, false),
        Act::Unchanged => (None, None, false, false),
    };
    if written.is_none() && removal.is_none() {
        Ok(())
    } else {
        let domain = domain(*scope).await?;
        let target = format!("{domain}/{name}");
        let scoped = EngineHome::new(*scope, home);
        let paths = removal.map(|paths| iter::chain(paths.iter().cloned(), [kept(scoped, Own::Uploads { name })]));
        OptionFuture::from(paths.map(|paths| removed(HERE, *scope, paths))).await.transpose()?;
        OptionFuture::from(stopping.then(|| booted_out(*scope, &target))).await.transpose()?;
        let install = written.map(async |files| {
            let logs = kept(scoped, Own::In(Subfolder::Logs));
            succeeded(HERE, ran(HERE, command(HERE, *scope, "mkdir").arg("-p").arg(logs), &[]).await?)?;
            laid(HERE, home, change, files).await
        });
        OptionFuture::from(install).await.transpose()?;
        let job = written.filter(|_| loading).into_iter().flat_map(BTreeMap::iter).find(|(_, file)| matches!(file.kind, Kind::List));
        if let Some((job, _)) = job {
            let enabling = job.starts_with(folder(Os::Macos, scoped))
                && disabled(&String::from_utf8_lossy(&succeeded(HERE, ran(HERE, command(HERE, Scope::User, "launchctl").args(["print-disabled", &domain]), &[]).await?)?.stdout), name);
            let enable = [OsStr::new("enable"), OsStr::new(&target)];
            let bootstrap = [OsStr::new("bootstrap"), OsStr::new(&domain), job.as_os_str()];
            let steps = iter::chain(enabling.then_some(enable.as_slice()), [bootstrap.as_slice()]);
            stream::iter(steps.map(Ok)).try_for_each(async |args| succeeded(HERE, ran(HERE, command(HERE, *scope, "launchctl").args(args), &[]).await?).map(drop)).await
        } else {
            Ok(())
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
