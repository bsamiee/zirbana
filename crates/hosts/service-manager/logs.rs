use core::num::NonZero;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use futures::StreamExt;
use futures::stream::BoxStream;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::task::spawn_blocking;
use validated::Validated;
use zirbana_filesystem::existing;
use zirbana_machine::MachineError;
use zirbana_machine::files::Entry;

use crate::errors::ServiceError;
use crate::manager::{Manager, ServiceManager};
use crate::service::{FileKind, ServiceId, grouped};
use crate::supervision::{Logs, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    pub message: String,
    pub at: Option<Timestamp>,
    pub severity: Option<Severity>,
    pub pid: Option<NonZero<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display, strum::FromRepr)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Severity {
    Emergency,
    Alert,
    Critical,
    Error,
    Warning,
    Notice,
    Info,
    Debug,
}

impl From<Map<String, Value>> for LogEntry {
    fn from(mut journaled: Map<String, Value>) -> Self {
        let message = journaled.remove("MESSAGE").map_or_default(text);
        let field = |name| journaled.get(name)?.as_str()?.parse::<i64>().ok();
        Self {
            message,
            at: field("__REALTIME_TIMESTAMP").and_then(|at| Timestamp::from_microsecond(at).ok()),
            severity: field("PRIORITY").and_then(|level| Severity::from_repr(level.try_into().ok()?)),
            pid: field("_PID").and_then(|pid| NonZero::new(pid.try_into().ok()?)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn logs(&self, service: &ServiceId, tail: usize, follow: bool) -> Result<BoxStream<'static, Result<LogEntry, MachineError>>, ServiceError> {
        let (machine, privilege, tail) = (self.machine.clone(), service.scope.into(), tail.to_string());
        Ok(match self.manager {
            Manager::Launchd => {
                let words = ["tail", "-n", &tail].into_iter().chain(follow.then_some("-F")).map(OsString::from).chain([self.log_path(service).into()]);
                let written = machine.lines(words, privilege).await?;
                written.map(|line| line.map(|line| LogEntry { message: String::from_utf8_lossy_owned(line), at: None, severity: None, pid: None })).boxed()
            }
            Manager::Systemd => {
                let unit = format!("--unit={}.service", service.name);
                let words = ["journalctl", "--quiet", "--all", "--output=json", "--output-fields=MESSAGE,PRIORITY,_PID", "--lines", &tail, &unit];
                let words = words.into_iter().chain(follow.then_some("--follow")).chain((service.scope == Scope::User).then_some("--user"));
                let entries = machine.lines(words, privilege).await?;
                entries.map(move |line| machine.decode::<Map<_, _>>("journal entry", &line?).map(LogEntry::from)).boxed()
            }
        })
    }

    pub async fn rotate_logs(&self, prefix: &str, scope: Scope) -> Result<(), NEVec<ServiceError>> {
        if self.manager == Manager::Systemd {
            return Ok(());
        }
        let units = self.read_units(scope, prefix).await?;
        let installed = units.keys().filter(|path| FileKind::of(path) == Some(FileKind::Plist)).filter_map(|path| path.file_stem()?.to_str());
        let limits = installed.map(|name| match units.get(&self.state_path(&ServiceId::new(name.to_owned(), scope), "logs")) {
            Some(Entry::File(bytes)) => Ok((name.to_owned(), self.machine.decode(&format!("log limits of `{name}`"), bytes)?)),
            _ => Ok((name.to_owned(), Logs::default())),
        });
        let limits = limits.collect::<Result<BTreeMap<_, _>, ServiceError>>()?;
        let (folder, prefix) = (self.folders(scope).logs.clone(), prefix.to_owned());
        let rotating = spawn_blocking(move || {
            let owned = generations(&folder).map_err(ServiceError::from)?.into_iter().filter(|(name, _)| name.starts_with(&prefix));
            let settled = owned.map(|(name, files)| match limits.get(&name) {
                Some(limits) => limits.settle(&files),
                None => files.values().try_for_each(|file| existing(fs_err::remove_file(file)).map(drop)),
            });
            settled.map(|settled| settled.map_err(ServiceError::from)).collect::<Validated<(), _>>().ok()
        });
        rotating.await.map_err(io::Error::from).map_err(ServiceError::from)?
    }
}

impl Logs {
    pub fn rotate(&self, log: &Path) -> io::Result<()> {
        let (Some(folder), Some(name)) = (log.parent(), log.file_stem().and_then(|name| name.to_str())) else { return Err(ErrorKind::InvalidFilename.into()) };
        generations(folder)?.get(name).map_or(Ok(()), |files| self.settle(files))
    }

    fn settle(&self, files: &BTreeMap<u32, PathBuf>) -> io::Result<()> {
        let kept = self.max_files.get();
        files.range(kept..).try_for_each(|(_, file)| existing(fs_err::remove_file(file)).map(drop))?;
        let Some(live) = files.get(&0) else { return Ok(()) };
        if fs_err::metadata(live)?.len() <= self.max_size.get() {
            return Ok(());
        }
        let archive = |generation: u32| live.with_added_extension(generation.to_string());
        files.iter().rev().filter(|&(generation, _)| (1..kept - 1).contains(generation)).try_for_each(|(&generation, file)| existing(fs_err::rename(file, archive(generation + 1))).map(drop))?;
        let mut open = fs_err::OpenOptions::new().read(true).write(true).open(live)?;
        if kept > 1 {
            zirbana_filesystem::replace(&archive(1), open.metadata()?.permissions().mode() & 0o777, &mut open)?;
        }
        open.set_len(0)
    }
}

fn text(field: Value) -> String {
    match field {
        Value::String(text) => text,
        Value::Array(bytes) if bytes.iter().all(Value::is_u64) => String::from_utf8_lossy_owned(bytes.iter().filter_map(|byte| byte.as_u64()?.try_into().ok()).collect()),
        Value::Array(repeated) => repeated.into_iter().map(text).join("\n"),
        _ => String::new(),
    }
}

fn generations(folder: &Path) -> io::Result<BTreeMap<String, BTreeMap<u32, PathBuf>>> {
    let files = existing(fs_err::read_dir(folder))?.into_iter().flatten().map(|file| file.map(|file| file.path())).collect::<io::Result<Vec<_>>>()?;
    let numbered = files.into_iter().filter_map(|file| {
        let (name, suffix) = file.file_name()?.to_str()?.rsplit_once(".log")?;
        let generation = match suffix.strip_prefix('.') {
            Some(digits) => digits.parse::<NonZero<u32>>().ok().filter(|number| number.to_string() == digits)?.get(),
            None => suffix.is_empty().then_some(0)?,
        };
        Some((name.to_owned(), [(generation, file.clone())]))
    });
    Ok(grouped(numbered))
}
