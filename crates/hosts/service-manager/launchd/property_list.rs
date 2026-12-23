use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Either;
use serde::{Deserialize, Serialize};

use super::calendar::{Calendar, rows};
use crate::errors::{Field, ServiceError};
use crate::manager::{Manager, ServiceManager};
use crate::schedule::{Schedule, ScheduledService};
use crate::service::{File, FileKind, Restart, Scope, Service, ServiceId, Start};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_with::skip_serializing_none]
#[derive(Serialize)]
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
            environment_variables: None,
            exit_time_out: None,
            hard_resource_limits: None,
            keep_alive: None,
            label: name,
            limit_load_to_session_type: sessions,
            low_priority_io: None,
            nice: None,
            program_arguments: iter::chain([program], arguments.iter().map(String::as_str)).collect(),
            run_at_load: true,
            soft_resource_limits: None,
            standard_error_path: log,
            standard_out_path: log,
            start_calendar_interval: None,
            start_interval: None,
            user_name: None,
            working_directory: None,
        }
    }

    fn file(&self) -> Result<File, ServiceError> {
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, self).map_err(|source| ServiceError::Encode { subject: self.label.to_owned(), source: Box::new(source) })?;
        Ok(File { kind: FileKind::PropertyList, bytes })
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

pub(crate) fn service(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, File>, ServiceError> {
    let Service { id, program, arguments, environment, working_directory, user, limits, start, restart, stop, .. } = service;
    let name = &id.name;
    let keep_alive = match restart {
        Restart::Never => None,
        Restart::OnFailure => Some(KeepAlive::Exited { successful_exit: false }),
        Restart::Always => Some(KeepAlive::Always(true)),
    };
    let limits = limits.open_files.map(|number_of_files| ResourceLimits { number_of_files });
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
    Ok(BTreeMap::from([(manager.unit_path(id, *start), list.file()?)]))
}

pub(crate) fn schedule(manager: &ServiceManager, scheduled: &ScheduledService) -> Result<BTreeMap<PathBuf, File>, ServiceError> {
    let ScheduledService { id, schedule, program, arguments, environment, working_directory, background } = scheduled;
    let name = &id.name;
    let (start_calendar_interval, start_interval) = match schedule {
        Schedule::Calendar { zone: Some(zone), .. } => Err(manager.unsupported(name, Field::TimeZone, format!("{zone:?}"))),
        Schedule::Calendar { zone: None, .. } | Schedule::Interval(_) => match scheduled.timing(manager, rows)? {
            Either::Left(rows) => Ok((Some(rows), None)),
            Either::Right(every) if every.subsec_nanos() == 0 => Ok((None, Some(every.as_secs()))),
            Either::Right(every) => Err(manager.unsupported(name, Field::Interval, crate::errors::duration(every).to_string())),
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

pub(crate) fn command(bytes: &[u8]) -> Option<BTreeSet<String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Launch {
        program: Option<String>,
        program_arguments: Option<Vec<String>>,
    }
    let Launch { program, program_arguments } = plist::from_bytes(bytes).ok()?;
    Some(program.into_iter().chain(program_arguments.into_iter().flatten()).collect())
}

pub(crate) fn is_scheduled(bytes: &[u8]) -> bool { plist::from_bytes::<plist::Dictionary>(bytes).is_ok_and(|file| file.contains_key("StartCalendarInterval") || file.contains_key("StartInterval")) }

pub(crate) fn runs_at_load(bytes: &[u8]) -> bool { plist::from_bytes::<plist::Dictionary>(bytes).is_ok_and(|file| file.get("RunAtLoad").and_then(plist::Value::as_boolean) == Some(true)) }

fn variables(environment: &BTreeMap<String, String>) -> BTreeMap<&str, &str> {
    iter::chain([("PATH", Manager::Launchd.default_path())], environment.iter().map(|(key, value)| (key.as_str(), value.as_str()))).collect()
}
