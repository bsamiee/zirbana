use core::iter;
use core::num::NonZero;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use croner::time::days_in_month;
use itertools::{Either, iproduct};
use serde::{Deserialize, Serialize};
use zirbana_machine::files::Entry;

use crate::errors::{Field, ServiceError, duration};
use crate::manager::ServiceManager;
use crate::schedule::{Recurrence, Schedule, ScheduledService};
use crate::service::{Service, ServiceId};
use crate::supervision::{Restart, Scope, Start};

pub(crate) mod launchctl;

// --- [TYPES] ---------------------------------------------------------------------------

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

impl PropertyList {
    fn new(manager: &ServiceManager, id: &ServiceId, program: &str, arguments: &[String]) -> Result<Self, ServiceError> {
        let sessions = match id.scope {
            Scope::User => ["Aqua", "Background"].as_slice(),
            Scope::System => &["System"],
        };
        let log = manager.text(&id.name, &manager.log_path(id))?;
        Ok(Self {
            label: id.name.clone(),
            limit_load_to_session_type: sessions.iter().map(|&session| session.to_owned()).collect(),
            program_arguments: iter::once(program).chain(arguments.iter().map(String::as_str)).map(str::to_owned).collect(),
            standard_error_path: log.clone(),
            standard_out_path: log,
            ..Self::default()
        })
    }

    fn file(&self) -> Result<Entry, ServiceError> {
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, self).map_err(io::Error::other)?;
        Ok(Entry::File(bytes))
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [WRITING]

pub(crate) fn service(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    let Service { id, arguments, environment, user, limits, logs, start, restart, stop, .. } = service;
    let (program, folder) = manager.execution(service)?;
    let files = limits.files.map(|files| BTreeMap::from([("NumberOfFiles".to_owned(), NonZero::get(files))]));
    let list = PropertyList {
        environment_variables: Some(variables(manager, environment)),
        exit_time_out: Some(stop.within.as_secs() + u64::from(stop.within.subsec_nanos() > 0)),
        hard_resource_limits: files.clone(),
        keep_alive: match restart {
            Restart::Never => None,
            Restart::OnFailure => Some(KeepAlive::Exited { successful_exit: false }),
            Restart::Always => Some(KeepAlive::Always(true)),
        },
        run_at_load: true,
        soft_resource_limits: files,
        user_name: user.clone(),
        working_directory: Some(folder),
        ..PropertyList::new(manager, id, &program, arguments)?
    };
    let bounded = logs.as_ref().map(serde_json::to_vec).transpose().map_err(io::Error::from)?;
    Ok(iter::once((manager.unit_path(id, *start), list.file()?)).chain(bounded.map(|bytes| (manager.state_path(id, "logs"), Entry::File(bytes)))).collect())
}

pub(crate) fn schedule(manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    let ScheduledService { id, schedule, program, arguments, environment, working_directory, background } = scheduled;
    if let Schedule::Calendar { zone: Some(zone), .. } = schedule {
        return Err(manager.unsupported(&id.name, Field::TimeZone, format!("{zone:?}")));
    }
    let (start_calendar_interval, start_interval) = match scheduled.timing(manager, rows)? {
        Either::Left(rows) => (Some(rows), None),
        Either::Right(every) if every.subsec_nanos() == 0 => (None, Some(every.as_secs())),
        Either::Right(every) => return Err(manager.unsupported(&id.name, Field::Schedule, duration(every).to_string())),
    };
    let list = PropertyList {
        environment_variables: (!environment.is_empty()).then(|| variables(manager, environment)),
        low_priority_io: background.then_some(true),
        nice: background.then_some(1),
        run_at_load: *background,
        start_calendar_interval,
        start_interval,
        working_directory: working_directory.as_deref().map(|path| manager.text(&id.name, path)).transpose()?,
        ..PropertyList::new(manager, id, program, arguments)?
    };
    Ok(BTreeMap::from([(manager.unit_path(id, Start::Login), list.file()?)]))
}

fn variables(manager: &ServiceManager, environment: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    manager.variables(environment).into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect()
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

pub(crate) fn command(bytes: &[u8]) -> Option<BTreeSet<String>> {
    let PropertyList { program, program_arguments, .. } = plist::from_bytes(bytes).ok()?;
    Some(program.into_iter().chain(program_arguments).collect())
}

pub(crate) fn is_scheduled(bytes: &[u8]) -> bool { plist::from_bytes::<PropertyList>(bytes).is_ok_and(|list| list.start_calendar_interval.is_some() || list.start_interval.is_some()) }

fn exit_timeout(bytes: &[u8]) -> Option<Duration> { plist::from_bytes::<PropertyList>(bytes).ok()?.exit_time_out.map(Duration::from_secs) }
