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
use crate::schedule::{Recurrence, Schedule};
use crate::service::Service;
use crate::supervision::{Restart, Scope};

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
    let Service { id, arguments, user, limits, logs, start, schedule, background, restart, stop, .. } = service;
    let (program, working_directory) = manager.execution(service)?;
    let (start_calendar_interval, start_interval) = match schedule {
        None => (None, None),
        Some(Schedule::Calendar { zone: Some(zone), .. }) => return Err(manager.unsupported(&id.name, Field::TimeZone, format!("{zone:?}"))),
        Some(schedule) => match schedule.timing(manager, &id.name, rows)? {
            Either::Left(rows) => (Some(rows), None),
            Either::Right(every) if every.subsec_nanos() == 0 => (None, Some(every.as_secs())),
            Either::Right(every) => return Err(manager.unsupported(&id.name, Field::Schedule, duration(every).to_string())),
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

pub(crate) fn command(bytes: &[u8]) -> Option<BTreeSet<String>> {
    let PropertyList { program, program_arguments, .. } = plist::from_bytes(bytes).ok()?;
    Some(program.into_iter().chain(program_arguments).collect())
}

fn exit_timeout(bytes: &[u8]) -> Option<Duration> { plist::from_bytes::<PropertyList>(bytes).ok()?.exit_time_out.map(Duration::from_secs) }
