use core::iter;
use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use async_trait::async_trait;
use croner::time::days_in_month;
use futures::future::OptionFuture;
use itertools::{Either, iproduct};
use plist::{Dictionary, Value};
use serde::Serialize;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::Entry;
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::process::ExitStatus;

use crate::errors::{ServiceError, duration};
use crate::manager::{Control, ServiceManager, Supervisor};
use crate::plan::Difference;
use crate::schedule::{Recurrence, Schedule};
use crate::service::{Service, ServiceId};
use crate::status::{ProcessState, ServiceStatus};
use crate::supervision::{Field, Restart, Scope, Start};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [JOBS]

#[serde_with::skip_serializing_none]
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct PropertyList<'service> {
    environment_variables: Option<BTreeMap<&'service str, &'service str>>,
    exit_time_out: u64,
    hard_resource_limits: Option<BTreeMap<&'static str, NonZero<u32>>>,
    keep_alive: Option<KeepAlive>,
    label: &'service str,
    limit_load_to_session_type: &'static [&'static str],
    #[serde(rename = "LowPriorityIO")]
    low_priority_io: Option<bool>,
    nice: Option<u8>,
    program_arguments: Vec<&'service str>,
    run_at_load: bool,
    soft_resource_limits: Option<BTreeMap<&'static str, NonZero<u32>>>,
    standard_error_path: &'service str,
    standard_out_path: &'service str,
    start_calendar_interval: Option<BTreeSet<Calendar>>,
    start_interval: Option<u64>,
    user_name: Option<&'service str>,
    working_directory: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged, rename_all_fields = "PascalCase")]
enum KeepAlive {
    Always(bool),
    Exited {
        successful_exit: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        after_initial_demand: Option<bool>,
    },
}

#[serde_with::skip_serializing_none]
#[derive(Default, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Calendar {
    month: Option<u16>,
    day: Option<u16>,
    weekday: Option<u16>,
    hour: Option<u16>,
    minute: u16,
}

// --- [DOMAIN]

pub(crate) struct Domain<'manager> {
    manager: &'manager ServiceManager,
    scope: Scope,
    name: String,
}

impl<'manager> Domain<'manager> {
    pub(crate) async fn connect(manager: &'manager ServiceManager, scope: Scope) -> Result<Self, ServiceError> {
        const USER: &str = r#"uid=$(id -u) && if launchctl print "gui/$uid" >/dev/null 2>&1; then printf 'gui/%s' "$uid"; else printf 'user/%s' "$uid"; fi"#;
        let name = match scope {
            Scope::System => "system".to_owned(),
            Scope::User => String::from_utf8_lossy_owned(manager.machine.exec(shell(USER, [""; 0]), &[], Privilege::User).await?),
        };
        Ok(Self { manager, scope, name })
    }

    async fn jobs(&self) -> Result<BTreeMap<String, ProcessState>, ServiceError> {
        let printed = self.manager.machine.exec(["launchctl", "list"], &[], self.scope.into()).await?;
        let listed = String::from_utf8_lossy(&printed);
        let job = |line: &str| {
            let [pid, status, label] = line.split('\t').next_chunk().ok()?;
            let ended = || match status {
                "-" => Some(ExitStatus::Exited(0)),
                status => status.parse::<i32>().ok().map(|code| u32::try_from(code).map_or(ExitStatus::Signalled(code.saturating_neg()), ExitStatus::Exited)),
            };
            let process = pid.parse::<NonZero<u32>>().ok().map(|running| ProcessState::Running { pid: running }).or_else(|| ended().map(ProcessState::Ended));
            Some((label.to_owned(), process?))
        };
        listed.lines().skip(1).map(|line| job(line).ok_or_else(|| self.manager.machine.malformed(format!("launchd job `{line}`"), None).into())).collect()
    }

    async fn disabled(&self) -> Result<BTreeSet<String>, ServiceError> {
        let printed = self.manager.machine.exec(["launchctl", "print-disabled", &self.name], &[], Privilege::User).await?;
        let lines = String::from_utf8_lossy_owned(printed);
        Ok(lines.lines().filter_map(|line| line.trim().strip_prefix('"')?.strip_suffix("\" => disabled").map(str::to_owned)).collect())
    }

    async fn lists(&self, names: Vec<String>) -> Result<BTreeMap<String, (PathBuf, Dictionary)>, ServiceError> {
        let paths = |name: &str| {
            let id = ServiceId::new(name.to_owned(), self.scope);
            [Start::Login, Start::Manual].map(|start| self.manager.unit_path(&id, start))
        };
        let files = names.iter().flat_map(|name| paths(name)).collect::<Vec<_>>();
        let mut held = self.manager.machine.read_all(files.iter().map(PathBuf::as_path), self.scope.into()).await?;
        let lists = names.into_iter().filter_map(|name| {
            let (path, bytes) = paths(&name).iter().find_map(|path| held.remove_entry(path))?;
            Some((name, (path, plist::from_bytes(&bytes).unwrap_or_default())))
        });
        Ok(lists.collect())
    }

    async fn observed(&self, select: impl FnOnce(BTreeMap<String, ProcessState>) -> BTreeMap<String, ProcessState> + Send) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        let (jobs, disabled) = tokio::join!(self.jobs(), self.disabled());
        let (jobs, disabled) = (select(jobs?), disabled?);
        let succeeded = jobs.iter().filter(|(_, process)| **process == ProcessState::Ended(ExitStatus::Exited(0))).map(|(name, _)| name.clone()).collect::<Vec<_>>();
        let lists = self.lists(succeeded).await?;
        let status = |(name, process): (String, ProcessState)| {
            let (enabled, finished) = (disabled.contains(&name).then_some(false), lists.get(&name).is_some_and(|(_, list)| is_run_once(list)));
            (name, ServiceStatus { process, enabled, finished, ..ServiceStatus::default() })
        };
        Ok(jobs.into_iter().map(status).collect())
    }

    async fn address(&self, service: &str, command: &[&str], absent: u32) -> Result<(), MachineError> {
        let background = self.name.strip_prefix("gui/").map(|uid| format!("user/{uid}"));
        let mut missed = None;
        for domain in iter::once(self.name.clone()).chain(background) {
            let target = format!("{domain}/{service}");
            let words = iter::once("launchctl").chain(command.iter().copied()).chain([target.as_str()]).collect::<Vec<_>>();
            match self.manager.machine.exec(words, &[], self.scope.into()).await {
                Err(error) if is_absent(&error, absent) => missed = Some(error),
                settled => return settled.map(drop),
            }
        }
        missed.map_or(Ok(()), Err)
    }

    async fn enroll(&self, service: &str, decision: &str) -> Result<(), ServiceError> {
        Ok(self.manager.machine.exec(["launchctl", decision, &format!("{}/{service}", self.name)], &[], self.scope.into()).await.map(drop)?)
    }

    async fn unload(&self, service: &str) -> Result<(), ServiceError> {
        const NO_PROCESS: u32 = 3;
        match self.address(service, &["bootout", "--wait"], NO_PROCESS).await {
            Err(error) if is_absent(&error, NO_PROCESS) => Ok(()),
            unloaded => Ok(unloaded?),
        }
    }
}

#[async_trait]
impl Supervisor for Domain<'_> {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        let is_listable = self.scope == Scope::User || !installed.is_empty() || (matches!(self.manager.machine, Machine::Local) && rustix::process::geteuid().is_root());
        let observing = is_listable.then(|| self.observed(|jobs| jobs.into_iter().filter(|(name, _)| name.starts_with(prefix)).collect()));
        Ok(OptionFuture::from(observing).await.transpose()?.unwrap_or_default())
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        let mut observed = self.observed(|mut jobs| BTreeMap::from([(name.to_owned(), jobs.remove(name).unwrap_or_default())])).await?;
        Ok(observed.remove(name).unwrap_or_default())
    }

    async fn start(&self, name: &str, restart: bool) -> Result<(), ServiceError> {
        const LOG: &str = r#"mkdir -p -- "$1" && { test -z "$3" || { : >> "$2" && chown -- "$3" "$2"; }; }"#;
        let machine = &self.manager.machine;
        let (jobs, disabled, lists) = tokio::join!(self.jobs(), self.disabled(), self.lists(vec![name.to_owned()]));
        let (jobs, disabled, mut lists) = (jobs?, disabled?, lists?);
        OptionFuture::from(disabled.contains(name).then(|| self.enroll(name, "enable"))).await.transpose()?;
        match jobs.get(name) {
            Some(ProcessState::Running { .. }) if !restart => Ok(()),
            loaded => {
                let (path, list) = lists.remove(name).ok_or_else(|| io::Error::new(ErrorKind::NotFound, format!("`{name}` has no property list")))?;
                let (folder, log) = (&self.manager.folders(self.scope).logs, self.manager.log_path(&ServiceId::new(name.to_owned(), self.scope)));
                let user = list.get("UserName").and_then(Value::as_string).unwrap_or_default();
                machine.exec(shell(LOG, [folder.as_os_str(), log.as_os_str(), OsStr::new(user)]), &[], self.scope.into()).await?;
                OptionFuture::from(loaded.map(|_| self.unload(name))).await.transpose()?;
                let words = ["launchctl", "bootstrap", &self.name].map(OsStr::new).into_iter().chain([path.as_os_str()]);
                Ok(machine.exec(words, &[], self.scope.into()).await.map(drop)?)
            }
        }
    }

    async fn stop(&self, name: &str, _: bool) -> Result<(), ServiceError> { self.unload(name).await }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError> {
        const NO_SERVICE: u32 = 113;
        let run: &[&str] = match action {
            Control::Stop => return self.unload(name).await,
            Control::Enable => return self.enroll(name, "enable").await,
            Control::Disable => return self.enroll(name, "disable").await,
            Control::Signal(signal) => return Ok(self.address(name, &["kill", &format!("SIG{signal}")], NO_SERVICE).await?),
            Control::Start => &["kickstart"],
            Control::Restart => &["kickstart", "-k"],
        };
        match self.address(name, run, NO_SERVICE).await {
            Err(error) if is_absent(&error, NO_SERVICE) => {
                self.start(name, false).await?;
                let is_waiting = self.lists(vec![name.to_owned()]).await?.values().any(|(_, list)| !is_run_at_load(list));
                Ok(OptionFuture::from(is_waiting.then(|| self.address(name, run, NO_SERVICE))).await.transpose().map(drop)?)
            }
            started => Ok(started?),
        }
    }
}

fn is_absent(error: &MachineError, absent: u32) -> bool {
    const NO_DOMAIN: u32 = 112;
    matches!(error, MachineError::Command { source, .. } if [NO_DOMAIN, absent].map(ExitStatus::Exited).contains(&source.status))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WRITING]

pub(crate) fn service(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    let Service { id, arguments, user, limits, logs, start, schedule, background, restart, stop, .. } = service;
    let (program, working_directory) = manager.execution(service)?;
    let (start_calendar_interval, start_interval) = match schedule {
        None => (None, None),
        Some(Schedule::Calendar { zone: Some(zone), .. }) => return Err(manager.unsupported(&id.name, Field::TimeZone, format!("{zone:?}"))),
        Some(schedule) => match schedule.timing(manager, &id.name, rows)? {
            Either::Left(rows) => (Some(rows), None),
            Either::Right(every) if every.subsec_nanos() == 0 => (None, Some(every.as_secs())),
            Either::Right(every) => return Err(manager.unsupported(&id.name, Field::Schedule, duration(every))),
        },
    };
    let sessions: &[_] = match id.scope {
        Scope::User => &["Aqua", "Background"],
        Scope::System => &["System"],
    };
    let files = limits.files.map(|files| BTreeMap::from([("NumberOfFiles", files)]));
    let log = manager.text(&id.name, &manager.log_path(id))?;
    let list = PropertyList {
        environment_variables: manager.variables(service),
        exit_time_out: stop.within.as_secs().saturating_add(u64::from(stop.within.subsec_nanos() > 0)).max(1),
        hard_resource_limits: files.clone(),
        keep_alive: match restart {
            Restart::Never => None,
            Restart::OnFailure => Some(KeepAlive::Exited { successful_exit: false, after_initial_demand: schedule.is_some().then_some(true) }),
            Restart::Always => Some(KeepAlive::Always(true)),
        },
        label: &id.name,
        limit_load_to_session_type: sessions,
        low_priority_io: background.then_some(true),
        nice: background.then_some(1),
        program_arguments: iter::once(&program).chain(arguments).map(String::as_str).collect(),
        run_at_load: schedule.is_none() || *background,
        soft_resource_limits: files,
        standard_error_path: &log,
        standard_out_path: &log,
        start_calendar_interval,
        start_interval,
        user_name: user.as_deref(),
        working_directory,
    };
    let mut written = Vec::new();
    plist::to_writer_xml(&mut written, &list).map_err(io::Error::other)?;
    let bounded = logs.as_ref().map(serde_json::to_vec).transpose().map_err(io::Error::from)?;
    Ok(iter::once((manager.unit_path(id, *start), Entry::File(written))).chain(bounded.map(|bytes| (manager.state_path(id, "logs"), Entry::File(bytes)))).collect())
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

// --- [READING]

pub(crate) fn settings(bytes: &[u8]) -> Vec<(Difference, [String; 1])> {
    const VARIABLES: &str = "EnvironmentVariables";
    let list = plist::from_bytes::<Dictionary>(bytes).unwrap_or_default();
    let variables = list.get(VARIABLES).and_then(Value::as_dictionary).into_iter().flatten().map(|(name, value)| (Difference::Variable(name.clone()), [format!("{value:?}")]));
    let settings = list.iter().filter(|(name, _)| *name != VARIABLES).map(|(name, value)| (Difference::Setting(name.clone()), [format!("{value:?}")]));
    variables.chain(settings).collect()
}

pub(crate) fn command(bytes: &[u8]) -> Option<BTreeSet<String>> {
    let list = plist::from_bytes::<Dictionary>(bytes).ok()?;
    let arguments = list.get("ProgramArguments").and_then(Value::as_array).into_iter().flatten();
    list.get("Program").into_iter().chain(arguments).map(|word| word.as_string().map(str::to_owned)).collect()
}

fn is_run_at_load(list: &Dictionary) -> bool { list.get("RunAtLoad").and_then(Value::as_boolean) == Some(true) }

fn is_run_once(list: &Dictionary) -> bool {
    let is_kept = list.get("KeepAlive").is_some_and(|kept| match kept.as_dictionary() {
        Some(conditions) => conditions.get("SuccessfulExit").and_then(Value::as_boolean) != Some(false),
        None => kept.as_boolean() != Some(false),
    });
    let is_scheduled = ["StartCalendarInterval", "StartInterval"].iter().any(|key| list.contains_key(key));
    is_run_at_load(list) && !is_kept && !is_scheduled
}
