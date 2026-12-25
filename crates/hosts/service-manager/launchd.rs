use core::iter;
use core::num::NonZero;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;

use async_trait::async_trait;
use backon::{BackoffBuilder, ExponentialBuilder};
use croner::time::days_in_month;
use itertools::{Either, iproduct};
use serde::{Deserialize, Serialize};
use tokio::time;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::Entry;
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::process::ExitStatus;

use crate::errors::{Field, ServiceError, duration};
use crate::manager::{Control, ServiceManager, Supervisor};
use crate::plan::Difference;
use crate::schedule::{Recurrence, Schedule};
use crate::service::{Service, ServiceId};
use crate::status::{ProcessState, ServiceStatus};
use crate::supervision::{Restart, Scope, Start};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [JOBS]

#[serde_with::skip_serializing_none]
#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
struct PropertyList {
    environment_variables: Option<BTreeMap<String, String>>,
    exit_time_out: Option<u64>,
    hard_resource_limits: Option<BTreeMap<String, u32>>,
    keep_alive: Option<KeepAlive>,
    label: String,
    limit_load_to_session_type: Vec<String>,
    #[serde(rename = "LowPriorityIO")]
    low_priority_io: Option<bool>,
    nice: Option<u8>,
    program: Option<String>,
    program_arguments: Vec<String>,
    run_at_load: bool,
    soft_resource_limits: Option<BTreeMap<String, u32>>,
    standard_error_path: String,
    standard_out_path: String,
    start_calendar_interval: Option<BTreeSet<Calendar>>,
    start_interval: Option<u64>,
    user_name: Option<String>,
    working_directory: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, rename_all_fields = "PascalCase")]
enum KeepAlive {
    Always(bool),
    Exited { successful_exit: bool },
}

#[serde_with::skip_serializing_none]
#[derive(Default, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(default, rename_all = "PascalCase")]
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

    fn target(&self, service: &str) -> String { format!("{}/{service}", self.name) }

    async fn run(&self, arguments: &[&str], tolerated: &[u32]) -> Result<(ExitStatus, Vec<u8>), ServiceError> {
        let output = self.manager.machine.run(iter::once(&"launchctl").chain(arguments), &[], self.scope.into()).await?;
        let status = output.status;
        match status {
            ExitStatus::Exited(code) if tolerated.contains(&code) => Ok((status, output.stdout)),
            _ => Ok((status, self.manager.machine.require_success(output, || format!("launchctl {}", arguments.join(" ")))?)),
        }
    }

    async fn jobs(&self) -> Result<BTreeMap<String, ProcessState>, ServiceError> {
        let (_, printed) = self.run(&["list"], &[]).await?;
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

    async fn unload(&self, service: &str) -> Result<(), ServiceError> {
        const GRACE: Duration = Duration::from_secs(10);
        const ABSENT_OR_LEAVING: [u32; 4] = [3, 36, 112, 113];
        let within =
            self.lists(service).await?.values().filter_map(|list| plist::from_bytes::<PropertyList>(list).ok()?.exit_time_out.map(Duration::from_secs)).max().unwrap_or(GRACE).saturating_add(GRACE);
        let arguments = ["bootout", &self.target(service)];
        let leaving = async {
            self.run(&arguments, &ABSENT_OR_LEAVING).await?;
            for delay in ExponentialBuilder::default().with_min_delay(Duration::from_millis(50)).with_max_delay(within / 20).without_max_times().build() {
                if !self.jobs().await?.contains_key(service) {
                    break;
                }
                time::sleep(delay).await;
            }
            Ok(())
        };
        time::timeout(within, leaving).await.map_err(|_| MachineError::Timeout { host: self.manager.machine.host().into_owned(), operation: format!("launchctl {}", arguments.join(" ")) })?
    }

    async fn lists(&self, service: &str) -> Result<BTreeMap<PathBuf, Vec<u8>>, ServiceError> {
        let id = ServiceId::new(service.to_owned(), self.scope);
        let lists = [Start::Login, Start::Manual].map(|start| self.manager.unit_path(&id, start));
        Ok(self.manager.machine.read_all(lists.iter().map(AsRef::as_ref), self.scope.into()).await?)
    }
}

#[async_trait]
impl Supervisor for Domain<'_> {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        let listable = self.scope == Scope::User || !installed.is_empty() || (matches!(self.manager.machine, Machine::Local) && rustix::process::geteuid().is_root());
        let jobs = if listable { self.jobs().await? } else { BTreeMap::new() };
        let owned = jobs.into_iter().filter(|(name, _)| name.starts_with(prefix)).collect::<Vec<_>>();
        let disabled = if owned.is_empty() { BTreeSet::new() } else { self.disabled().await? };
        let status = |(name, process): (String, ProcessState)| {
            let enabled = disabled.contains(&name).then_some(false);
            (name, ServiceStatus { process, enabled, ..ServiceStatus::default() })
        };
        Ok(owned.into_iter().map(status).collect())
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError> { Ok(ServiceStatus { process: self.jobs().await?.remove(name).unwrap_or_default(), ..ServiceStatus::default() }) }

    async fn start(&self, name: &str, restart: bool) -> Result<(), ServiceError> {
        let machine = &self.manager.machine;
        machine.exec(["mkdir", "-p", "--"].map(OsStr::new).into_iter().chain([self.manager.folders(self.scope).logs.as_os_str()]), &[], self.scope.into()).await?;
        if self.disabled().await?.contains(name) {
            self.run(&["enable", &self.target(name)], &[]).await?;
        }
        match self.status(name).await?.process {
            ProcessState::Running { .. } if !restart => return Ok(()),
            ProcessState::NotLoaded => (),
            ProcessState::Running { .. } | ProcessState::Ended(_) => self.unload(name).await?,
        }
        let agent = self.manager.unit_path(&ServiceId::new(name.to_owned(), self.scope), Start::Login);
        let held = self.lists(name).await?;
        let list = if held.contains_key(&agent) { &agent } else { held.keys().next().unwrap_or(&agent) };
        Ok(machine.exec(["launchctl", "bootstrap", &self.name].map(OsStr::new).into_iter().chain([list.as_os_str()]), &[], self.scope.into()).await.map(drop)?)
    }

    async fn stop(&self, name: &str, _: bool) -> Result<(), ServiceError> { self.unload(name).await }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError> {
        const UNLOADED: u32 = 113;
        let (target, signal) = (self.target(name), if let Control::Signal(signal) = action { format!("SIG{signal}") } else { String::new() });
        let arguments = match action {
            Control::Stop => return self.unload(name).await,
            Control::Start => vec!["kickstart", &target],
            Control::Restart => vec!["kickstart", "-k", &target],
            Control::Enable => vec!["enable", &target],
            Control::Disable => vec!["disable", &target],
            Control::Signal(_) => vec!["kill", &signal, &target],
        };
        let kicked = matches!(action, Control::Start | Control::Restart);
        match self.run(&arguments, if kicked { &[UNLOADED] } else { &[] }).await? {
            (ExitStatus::Exited(UNLOADED), _) => self.start(name, false).await,
            _ => Ok(()),
        }
    }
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
    let sessions = match id.scope {
        Scope::User => ["Aqua", "Background"].as_slice(),
        Scope::System => &["System"],
    };
    let files = limits.files.map(|files| BTreeMap::from([("NumberOfFiles".to_owned(), NonZero::get(files))]));
    let log = manager.text(&id.name, &manager.log_path(id))?;
    let list = PropertyList {
        environment_variables: manager.variables(service).map(|variables| variables.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect()),
        exit_time_out: Some(stop.within.as_secs() + u64::from(stop.within.subsec_nanos() > 0)),
        hard_resource_limits: files.clone(),
        keep_alive: match restart {
            Restart::Never => None,
            Restart::OnFailure => Some(KeepAlive::Exited { successful_exit: false }),
            Restart::Always => Some(KeepAlive::Always(true)),
        },
        label: id.name.clone(),
        limit_load_to_session_type: sessions.iter().map(|&session| session.to_owned()).collect(),
        low_priority_io: background.then_some(true),
        nice: background.then_some(1),
        program: None,
        program_arguments: iter::once(&program).chain(arguments).cloned().collect(),
        run_at_load: schedule.is_none() || *background,
        soft_resource_limits: files,
        standard_error_path: log.clone(),
        standard_out_path: log,
        start_calendar_interval,
        start_interval,
        user_name: user.clone(),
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
    let list = plist::from_bytes::<plist::Dictionary>(bytes).unwrap_or_default();
    let variables = list.get(VARIABLES).and_then(plist::Value::as_dictionary).into_iter().flatten().map(|(name, value)| (Difference::Variable(name.clone()), [format!("{value:?}")]));
    let settings = list.iter().filter(|(name, _)| *name != VARIABLES).map(|(name, value)| (Difference::Setting(name.clone()), [format!("{value:?}")]));
    variables.chain(settings).collect()
}

pub(crate) fn command(bytes: &[u8]) -> Option<BTreeSet<String>> {
    let PropertyList { program, program_arguments, .. } = plist::from_bytes(bytes).ok()?;
    Some(program.into_iter().chain(program_arguments).collect())
}
