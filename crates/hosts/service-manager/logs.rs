use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Seek, SeekFrom};
use std::path::{self, Path, PathBuf};

use futures::{StreamExt, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_with::{BytesOrString, DefaultOnError, DisplayFromStr, OneOrMany};
use tokio::task::spawn_blocking;
use validated::Validated;
use zirbana_filesystem::existing;
use zirbana_machine::{MachineError, files::Entry};

use crate::service::{FileKind, ServiceId, grouped};
use crate::supervision::{Field, Logs, Manager, Scope};
use crate::{errors::ServiceError, manager::ServiceManager};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogStart {
    Last(usize),
    Since(Timestamp),
    After(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogEntry {
    pub message: String,
    pub at: Option<Timestamp>,
    pub severity: Option<Severity>,
    pub pid: Option<NonZero<u32>>,
    pub cursor: Option<String>,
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

#[serde_with::serde_as]
#[derive(Deserialize)]
struct JournalEntry {
    #[serde(rename = "MESSAGE", default)]
    #[serde_as(as = "OneOrMany<BytesOrString>")]
    message: Vec<Vec<u8>>,
    #[serde(rename = "__REALTIME_TIMESTAMP")]
    #[serde_as(as = "DisplayFromStr")]
    timestamp_micros: i64,
    #[serde(rename = "PRIORITY", default)]
    #[serde_as(as = "DefaultOnError<Option<DisplayFromStr>>")]
    priority: Option<usize>,
    #[serde(rename = "_PID", default)]
    #[serde_as(as = "Option<DisplayFromStr>")]
    pid: Option<NonZero<u32>>,
    #[serde(rename = "__CURSOR")]
    cursor: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn logs(&self, service: &ServiceId, start: &LogStart, follow: bool) -> Result<BoxStream<'static, Result<LogEntry, MachineError>>, ServiceError> {
        let (machine, privilege) = (self.machine.clone(), service.scope.into());
        Ok(match (self.manager, start) {
            (Manager::Launchd, LogStart::Last(count)) => {
                let count = count.to_string();
                let words = ["tail", "-n", &count].into_iter().chain(follow.then_some("-F")).map(OsString::from).chain([self.log_path(service).into()]);
                let written = machine.lines(words, privilege).await?;
                written.map(|line| line.map(|line| LogEntry { message: String::from_utf8_lossy_owned(line), at: None, severity: None, pid: None, cursor: None })).boxed()
            }
            (Manager::Launchd, LogStart::Since(_) | LogStart::After(_)) => return Err(self.unsupported(&service.name, Field::Logs, format!("{start:?}"))),
            (Manager::Systemd, _) => {
                let from = match start {
                    LogStart::Last(count) => format!("--lines={count}"),
                    LogStart::Since(at) => format!("--since=@{}us", at.as_microsecond()),
                    LogStart::After(cursor) => format!("--after-cursor={cursor}"),
                };
                let unit = format!("--unit={}.service", service.name);
                let words = ["journalctl", "--quiet", "--all", "--output=json", "--output-fields=MESSAGE,PRIORITY,_PID", &from, &unit];
                let whole = (!matches!(start, LogStart::Last(_))).then_some("--no-tail");
                let words = words.into_iter().chain(whole).chain(follow.then_some("--follow")).chain((service.scope == Scope::User).then_some("--user"));
                let entries = machine.lines(words, privilege).await?;
                let entry = move |line: Result<Vec<u8>, MachineError>| {
                    let JournalEntry { message, timestamp_micros, priority, pid, cursor } = machine.decode("journal entry", &line?)?;
                    let (at, severity) = (Timestamp::from_microsecond(timestamp_micros).ok(), priority.and_then(Severity::from_repr));
                    Ok(LogEntry { message: String::from_utf8_lossy_owned(message.join(&b'\n')), at, severity, pid, cursor: Some(cursor) })
                };
                entries.map(entry).boxed()
            }
        })
    }

    pub async fn rotate_logs(&self, prefix: &str, scope: Scope) -> Result<(), NEVec<ServiceError>> {
        let units = match self.manager {
            Manager::Systemd => return Ok(()),
            Manager::Launchd => self.read_units(scope, prefix).await?,
        };
        let installed = units.keys().filter(|path| matches!(FileKind::of(path), Some(FileKind::Plist | FileKind::Journal))).filter_map(|path| path.file_stem()?.to_str());
        let limits = installed.map(|name| {
            let id = ServiceId::new(name.to_owned(), scope);
            let stated = match units.get(&self.state_path(&id, "logs")) {
                Some(Entry::File(bytes)) => self.machine.decode(&format!("log limits of {id}"), bytes)?,
                _ => Logs::default(),
            };
            Ok((self.log_path(&id), stated))
        });
        let limits = limits.collect::<Result<BTreeMap<_, _>, ServiceError>>()?;
        let (folder, prefix) = (self.folders(scope).logs.clone(), prefix.to_owned());
        let rotating = spawn_blocking(move || {
            let is_owned = |log: &Path| log.extension() == Some(OsStr::new("log")) && log.file_name().and_then(OsStr::to_str).is_some_and(|name| name.starts_with(&prefix));
            let owned = log_generations(&folder).map_err(ServiceError::from)?.into_iter().filter(|(log, _)| is_owned(log));
            let settled = owned.map(|(log, archives)| match limits.get(&log) {
                Some(limits) => limits.rotate_files(&log, &archives),
                None => archives.iter().map(|&generation| archive(&log, generation)).chain([log.clone()]).try_for_each(remove_if_present),
            });
            settled.map(|settled| settled.map_err(ServiceError::from)).collect::<Validated<(), _>>().ok()
        });
        rotating.await.map_err(io::Error::from).map_err(ServiceError::from)?
    }
}

impl Logs {
    pub fn rotate(&self, log: &Path) -> io::Result<()> {
        let log = path::absolute(log)?;
        log_generations(log.parent().ok_or(ErrorKind::InvalidFilename)?)?.get(&log).map_or(Ok(()), |archives| self.rotate_files(&log, archives))
    }

    fn rotate_files(&self, log: &Path, archives: &BTreeSet<u32>) -> io::Result<()> {
        let kept = self.max_files.get();
        archives.iter().filter(|generation| !(1..kept).contains(*generation)).try_for_each(|&generation| remove_if_present(archive(log, generation)))?;
        if existing(fs_err::metadata(log))?.is_none_or(|held| held.len() <= self.max_size.get()) {
            return Ok(());
        }
        let mut live = fs_err::OpenOptions::new().read(true).write(true).open(log)?;
        if kept > 1 {
            let staged = archive(log, 0);
            fs_err::copy(log, &staged).inspect_err(|_| drop(remove_if_present(staged.clone())))?;
            let mut copy = fs_err::OpenOptions::new().append(true).open(staged)?;
            copy.sync_all()?;
            let shifted = (1..kept - 1).take_while(|generation| archives.contains(generation)).last().unwrap_or(0);
            (0..=shifted).rev().try_for_each(|generation| fs_err::rename(archive(log, generation), archive(log, generation + 1)))?;
            live.seek(SeekFrom::Start(copy.metadata()?.len()))?;
            io::copy(&mut live, &mut copy)?;
        }
        live.set_len(0)
    }
}

fn archive(log: &Path, generation: u32) -> PathBuf { log.with_added_extension(generation.to_string()) }

fn remove_if_present(file: PathBuf) -> io::Result<()> { existing(fs_err::remove_file(file)).map(drop) }

fn log_generations(folder: &Path) -> io::Result<BTreeMap<PathBuf, BTreeSet<u32>>> {
    let files = existing(fs_err::read_dir(folder))?.into_iter().flatten().map_ok(|file| {
        let file = file.path();
        let generation = file.extension().and_then(OsStr::to_str).and_then(|digits| digits.parse::<u32>().ok().filter(|number| number.to_string() == digits));
        (if generation.is_some() { file.with_extension("") } else { file }, generation)
    });
    Ok(grouped(files.collect::<io::Result<Vec<_>>>()?))
}
