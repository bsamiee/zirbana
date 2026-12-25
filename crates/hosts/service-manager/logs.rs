use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Seek, SeekFrom};
use std::path::{self, Path, PathBuf};

use futures::StreamExt;
use futures::stream::BoxStream;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_with::{BytesOrString, DefaultOnError, DisplayFromStr, OneOrMany};
use tokio::task::spawn_blocking;
use validated::Validated;
use zirbana_filesystem::existing;
use zirbana_machine::files::Entry;
use zirbana_machine::{Machine, MachineError};

use crate::errors::ServiceError;
use crate::manager::ServiceManager;
use crate::service::{FileKind, ServiceId, grouped};
use crate::supervision::{Field, Logs, Manager, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum LogStart {
    #[display("the last {_0} entries")]
    Last(usize),
    #[display("entries since {_0}")]
    Since(Timestamp),
    #[display("entries after {_0}")]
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
struct Journaled {
    #[serde(rename = "MESSAGE", default)]
    #[serde_as(as = "OneOrMany<BytesOrString>")]
    message: Vec<Vec<u8>>,
    #[serde(rename = "__REALTIME_TIMESTAMP")]
    #[serde_as(as = "DisplayFromStr")]
    microsecond: i64,
    #[serde(rename = "PRIORITY", default)]
    #[serde_as(as = "DefaultOnError<Option<DisplayFromStr>>")]
    priority: Option<usize>,
    #[serde(rename = "_PID", default)]
    #[serde_as(as = "Option<DisplayFromStr>")]
    pid: Option<NonZero<u32>>,
    #[serde(rename = "__CURSOR")]
    cursor: String,
}

impl From<Journaled> for LogEntry {
    fn from(Journaled { message, microsecond, priority, pid, cursor }: Journaled) -> Self {
        Self {
            message: String::from_utf8_lossy_owned(message.join(&b'\n')),
            at: Timestamp::from_microsecond(microsecond).ok(),
            severity: priority.and_then(Severity::from_repr),
            pid,
            cursor: Some(cursor),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READING]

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
            (Manager::Launchd, LogStart::Since(_) | LogStart::After(_)) => return Err(self.unsupported(&service.name, Field::Logs, start.to_string())),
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
                entries.map(move |line| machine.decode::<Journaled>("journal entry", &line?).map(LogEntry::from)).boxed()
            }
        })
    }
}

// --- [ROTATION]

impl ServiceManager {
    pub async fn rotate_logs(&self, prefix: &str, scope: Scope) -> Result<(), NEVec<ServiceError>> {
        match (self.manager, &self.machine) {
            (Manager::Systemd, _) => return Ok(()),
            (Manager::Launchd, Machine::Local) => (),
            (Manager::Launchd, Machine::Ssh(_)) => return Err(self.unsupported(prefix, Field::Logs, self.machine.host().into_owned()).into()),
        }
        let folder = self.folders(scope).logs.clone();
        let written = spawn_blocking(move || written(&folder)).await.map_err(io::Error::from).flatten().map_err(ServiceError::from)?;
        let units = self.read_units(scope, prefix).await?;
        let installed = units.keys().filter(|path| matches!(FileKind::of(path), Some(FileKind::Plist | FileKind::Journal))).filter_map(|path| path.file_stem()).collect::<BTreeSet<_>>();
        let limited = written.into_iter().filter_map(|(log, archives)| {
            let name = log.file_name()?.to_str()?.strip_suffix(".log").filter(|name| name.starts_with(prefix))?;
            let limits = match units.get(&self.state_path(&ServiceId::new(name.to_owned(), scope), "logs")) {
                _ if !installed.contains(OsStr::new(name)) => Ok(None),
                Some(Entry::File(bytes)) => self.machine.decode::<Logs>(&format!("log limits of `{name}`"), bytes).map(Some),
                _ => Ok(Some(Logs::default())),
            };
            Some(limits.map(|limits| (log, archives, limits)))
        });
        let limited = limited.collect::<Vec<_>>();
        let rotating = spawn_blocking(move || {
            let settled = limited.into_iter().map(|limited| {
                let (log, archives, limits) = limited.map_err(ServiceError::from)?;
                let settled = match limits {
                    Some(limits) => limits.settle(&log, &archives),
                    None => archives.iter().map(|&generation| archive(&log, generation)).chain([log.clone()]).try_for_each(remove),
                };
                settled.map_err(ServiceError::from)
            });
            settled.collect::<Validated<(), _>>().ok()
        });
        rotating.await.map_err(io::Error::from).map_err(ServiceError::from)?
    }
}

impl Logs {
    pub fn rotate(&self, log: &Path) -> io::Result<()> {
        let log = path::absolute(log)?;
        let folder = log.parent().ok_or(ErrorKind::InvalidFilename)?;
        written(folder)?.get(&log).map_or(Ok(()), |archives| self.settle(&log, archives))
    }

    fn settle(&self, log: &Path, archives: &BTreeSet<u32>) -> io::Result<()> {
        let kept = self.max_files.get();
        archives.iter().filter(|generation| !(1..kept).contains(*generation)).try_for_each(|&generation| remove(archive(log, generation)))?;
        if existing(fs_err::metadata(log))?.is_none_or(|held| held.len() <= self.max_size.get()) {
            return Ok(());
        }
        let mut live = fs_err::OpenOptions::new().read(true).write(true).open(log)?;
        match kept {
            1 => live.set_len(0),
            _ => {
                fs_err::copy(log, archive(log, 0))?;
                let mut copy = fs_err::OpenOptions::new().append(true).open(archive(log, 0))?;
                copy.sync_all()?;
                let shifted = (1..kept - 1).take_while(|generation| archives.contains(generation)).last().unwrap_or(0);
                (0..=shifted).rev().try_for_each(|generation| fs_err::rename(archive(log, generation), archive(log, generation + 1)))?;
                live.seek(SeekFrom::Start(copy.metadata()?.len()))?;
                io::copy(&mut live, &mut copy)?;
                live.set_len(0)?;
                copy.sync_all()
            }
        }
    }
}

fn archive(log: &Path, generation: u32) -> PathBuf { log.with_added_extension(generation.to_string()) }

fn remove(file: PathBuf) -> io::Result<()> { existing(fs_err::remove_file(file)).map(drop) }

fn written(folder: &Path) -> io::Result<BTreeMap<PathBuf, BTreeSet<u32>>> {
    let files = existing(fs_err::read_dir(folder))?.into_iter().flatten().map_ok(|file| {
        let file = file.path();
        let generation = file.extension().and_then(OsStr::to_str).and_then(|digits| digits.parse::<u32>().ok().filter(|number| number.to_string() == digits));
        (if generation.is_some() { file.with_extension("") } else { file }, generation)
    });
    Ok(grouped(files.collect::<io::Result<Vec<_>>>()?))
}
