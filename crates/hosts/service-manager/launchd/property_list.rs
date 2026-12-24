use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Either;
use serde::{Deserialize, Serialize};
use zirbana_machine::files::Entry;

use super::Launchd;
use super::calendar::{Calendar, rows};
use crate::errors::{Field, ServiceError};
use crate::manager::{InitSystem, ServiceManager};
use crate::schedule::{Schedule, ScheduledService};
use crate::service::{Service, ServiceId};
use crate::supervision::{Restart, Scope, Start};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_with::skip_serializing_none]
#[derive(Default, Serialize)]
#[serde(rename_all = "PascalCase")]
struct PropertyList<'job> {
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
}

impl<'job> PropertyList<'job> {
    fn new(ServiceId { name, scope }: &'job ServiceId, program: &'job str, arguments: &'job [String], log: &'job str) -> Self {
        let sessions: &'static [&'static str] = match scope {
            Scope::User => &["Aqua", "Background"],
            Scope::System => &["System"],
        };
        Self {
            label: name,
            limit_load_to_session_type: sessions,
            program_arguments: iter::chain([program], arguments.iter().map(String::as_str)).collect(),
            run_at_load: true,
            standard_error_path: log,
            standard_out_path: log,
            ..Self::default()
        }
    }

    fn file(&self) -> Result<Entry, ServiceError> {
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, self).map_err(|source| ServiceError::Encode { subject: self.label.to_owned(), source: Box::new(source) })?;
        Ok(Entry::File(bytes))
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn service(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    let Service { id, program, arguments, environment, working_directory, user, limits, logs, start, restart, stop, .. } = service;
    let name = &id.name;
    let keep_alive = match restart {
        Restart::Never => None,
        Restart::OnFailure => Some(KeepAlive::Exited { successful_exit: false }),
        Restart::Always => Some(KeepAlive::Always(true)),
    };
    let limits = limits.files.map(|number_of_files| ResourceLimits { number_of_files });
    let program = manager.upload(service).map_or_else(|| Ok(program.clone()), |(copy, _)| manager.text(name, &copy))?;
    let log = manager.text(name, &manager.log_path(id))?;
    let folder = manager.text(name, working_directory.as_deref().unwrap_or(&manager.folders(id.scope).working))?;
    let list = PropertyList {
        environment_variables: Some(variables(environment)),
        exit_time_out: Some(stop.within.as_secs() + u64::from(stop.within.subsec_nanos() > 0)),
        hard_resource_limits: limits,
        keep_alive,
        soft_resource_limits: limits,
        user_name: user.as_deref(),
        working_directory: Some(&folder),
        ..PropertyList::new(id, &program, arguments, &log)
    };
    let bounded = logs.as_ref().map(serde_json::to_vec).transpose().map_err(|source| ServiceError::Encode { subject: name.clone(), source: Box::new(source) })?;
    Ok(iter::once((manager.unit_path(id, *start), list.file()?)).chain(bounded.map(|bytes| (manager.state_path(id, "logs"), Entry::File(bytes)))).collect())
}

pub(super) fn schedule(manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    let ScheduledService { id, schedule, program, arguments, environment, working_directory, background } = scheduled;
    let name = &id.name;
    let (start_calendar_interval, start_interval) = match schedule {
        Schedule::Calendar { zone: Some(zone), .. } => Err(manager.unsupported(name, Field::TimeZone, format!("{zone:?}"))),
        Schedule::Calendar { zone: None, .. } | Schedule::Interval(_) => match scheduled.timing(manager, rows)? {
            Either::Left(rows) => Ok((Some(rows), None)),
            Either::Right(every) if every.subsec_nanos() == 0 => Ok((None, Some(every.as_secs()))),
            Either::Right(every) => Err(manager.unsupported(name, Field::Schedule, crate::errors::duration(every).to_string())),
        },
    }?;
    let log = manager.text(name, &manager.log_path(id))?;
    let folder = working_directory.as_deref().map(|path| manager.text(name, path)).transpose()?;
    let list = PropertyList {
        environment_variables: (!environment.is_empty()).then(|| variables(environment)),
        low_priority_io: background.then_some(true),
        nice: background.then_some(1),
        run_at_load: *background,
        start_calendar_interval,
        start_interval,
        working_directory: folder.as_deref(),
        ..PropertyList::new(id, program, arguments, &log)
    };
    Ok(BTreeMap::from([(manager.unit_path(id, Start::Login), list.file()?)]))
}

pub(super) fn command(bytes: &[u8]) -> Option<BTreeSet<String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Launch {
        program: Option<String>,
        program_arguments: Option<Vec<String>>,
    }
    let Launch { program, program_arguments } = plist::from_bytes(bytes).ok()?;
    Some(program.into_iter().chain(program_arguments.into_iter().flatten()).collect())
}

pub(super) fn is_scheduled(bytes: &[u8]) -> bool { plist::from_bytes::<plist::Dictionary>(bytes).is_ok_and(|file| file.contains_key("StartCalendarInterval") || file.contains_key("StartInterval")) }

pub(super) fn exit_timeout(bytes: &[u8]) -> Option<Duration> {
    let list = plist::from_bytes::<plist::Dictionary>(bytes).ok()?;
    list.get("ExitTimeOut").and_then(plist::Value::as_unsigned_integer).map(Duration::from_secs)
}

fn variables(environment: &BTreeMap<String, String>) -> BTreeMap<&str, &str> {
    iter::chain([("PATH", Launchd.default_path())], environment.iter().map(|(key, value)| (key.as_str(), value.as_str()))).collect()
}
