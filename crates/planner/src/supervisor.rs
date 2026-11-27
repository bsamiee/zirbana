use core::iter;
use core::num::{NonZero, ParseIntError};
use core::str::Utf8Error;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde_json::Value;
use zirbana_document::{Binary, CommandLine, Daemon, Program};
use zirbana_resolver::Keep;
use zirbana_types::{By, Field, Name, Os, Ready, Refusal, Rule, Scope, Size, Start, Subject, Supervisor, grouped};

use crate::PlanError;
use crate::folder::{Own, Subfolder, kept};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const OWN: &str = "zirbana.";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    pub scope: Scope,
    pub act: Act,
    pub upload: Option<(PathBuf, PathBuf)>,
    pub ready: Option<Box<Ready>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    Load(BTreeMap<PathBuf, Vec<u8>>),
    Reload(BTreeMap<PathBuf, Vec<u8>>),
    Write(BTreeMap<PathBuf, Vec<u8>>),
    Unchanged,
    Remove(BTreeSet<PathBuf>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Unloaded,
    Running { pid: NonZero<u32> },
    Exited { code: u8 },
    Signalled { signal: NonZero<u8> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn own(word: &str) -> String { format!("{OWN}{word}") }

#[must_use]
pub fn prefixed(backend: &Name, environment: &Name) -> String { format!("{OWN}{backend}.{environment}.") }

#[must_use]
pub const fn path(os: Os) -> &'static str {
    match os {
        Os::Macos => "/usr/bin:/bin:/usr/sbin:/sbin",
        Os::Linux => "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
    }
}

#[must_use]
pub fn folder(os: Os, scope: Scope, home: &Path) -> PathBuf {
    match (os, scope) {
        (Os::Macos, Scope::User) => home.join("Library/LaunchAgents"),
        (Os::Macos, Scope::System) => PathBuf::from("/Library/LaunchDaemons"),
        (Os::Linux, Scope::User) => home.join(".config/systemd/user"),
        (Os::Linux, Scope::System) => PathBuf::from("/etc/systemd/system"),
    }
}

#[must_use]
pub fn uploaded<K>(prefix: &str, daemon: &Daemon<K, Scope>, home: &Path) -> Option<(PathBuf, PathBuf)> {
    match (&daemon.command.program, &daemon.binary) {
        (Program::Bare(file), Binary::File(source)) => Some((kept(daemon.scope, home, Own::Upload { name: &format!("{prefix}{}", daemon.id.name), file }), PathBuf::from(source))),
        (Program::Bare(_) | Program::Absolute(_), Binary::Present) | (Program::Absolute(_), Binary::File(_)) => None,
    }
}

pub fn files(os: Os, prefix: &str, daemon: &Daemon<Keep, Scope>, home: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, PlanError> {
    let name = format!("{prefix}{}", daemon.id.name);
    let log = text(kept(daemon.scope, home, Own::Log { name: &name }))?;
    let cwd = match &daemon.cwd {
        Some(cwd) => cwd.as_ref().to_owned(),
        None => text(kept(daemon.scope, home, Own::Folder))?,
    };
    let program = match uploaded(prefix, daemon, home) {
        Some((copy, _)) => text(copy)?.parse::<Program>().map_err(|refusal| PlanError::Refused(NEVec::new(refusal)))?,
        None => daemon.command.program.clone(),
    };
    Ok(match os {
        Os::Macos => {
            let path = match daemon.keep.start {
                Start::Manual => kept(daemon.scope, home, Own::Job { name: &name }),
                Start::Boot | Start::Login => folder(os, daemon.scope, home).join(format!("{name}.plist")),
            };
            BTreeMap::from([(path, launchd::job(&name, program.as_ref(), daemon, &log, &cwd))])
        }
        Os::Linux => {
            let variables = kept(daemon.scope, home, Own::Environment { name: &name });
            let after = daemon.after.iter().map(|before| format!("{prefix}{}", before.name));
            let unit = systemd::unit(&program, daemon, after, &text(variables.clone())?, &log, &cwd)?;
            BTreeMap::from([(folder(os, daemon.scope, home).join(format!("{name}.service")), unit.into_bytes()), (variables, systemd::environment(daemon).into_bytes())])
        }
    })
}

pub fn located(daemons: Vec<Daemon<Keep, Scope>>, found: &BTreeMap<(Scope, String), String>) -> Result<Vec<Daemon<Keep, Scope>>, NEVec<Refusal>> {
    let (located, refused): (Vec<_>, Vec<_>) = daemons
        .into_iter()
        .map(|daemon| match (&daemon.command.program, &daemon.binary) {
            (Program::Bare(program), Binary::Present) => match found.get(&(daemon.scope, program.clone())).map(|answered| answered.parse::<Program>()) {
                Some(Ok(absolute @ Program::Absolute(_))) => Ok(Daemon { command: CommandLine { program: absolute, ..daemon.command }, ..daemon }),
                Some(Ok(Program::Bare(answer))) => Err(Refusal::Value { rule: Rule::Program, found: answer }),
                Some(Err(refused)) => Err(refused),
                None => Err(Refusal::Unresolved { subject: (&daemon.id).into(), names: Subject::Program(program.clone()), within: Box::new(Subject::Local) }),
            },
            (Program::Absolute(_), Binary::Present | Binary::File(_)) | (Program::Bare(_), Binary::File(_)) => Ok(daemon),
        })
        .partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(located), Err)
}

pub fn status(os: Os, name: &str, exit: i32, output: &str) -> Result<Status, PlanError> {
    let (read, command) = match os {
        Os::Macos => {
            #[derive(Deserialize)]
            struct Job {
                #[serde(rename = "\"PID\"")]
                pid: Option<String>,
                #[serde(rename = "\"LastExitStatus\"")]
                wait: Option<String>,
            }
            let pairs = output.lines().filter_map(|line| line.strip_prefix('\t')?.strip_suffix(';')?.split_once(" = "));
            let job = serde_path_to_error::deserialize::<_, Job>(Value::Object(pairs.map(|(key, value)| (key.to_owned(), Value::String(value.to_owned()))).collect()));
            let job = job.map(|Job { pid, wait }| (pid.map(|pid| pid.parse::<NonZero<u32>>()), wait.map(|wait| wait.parse::<u16>().map(u16::to_le_bytes))));
            let read = match (exit, job) {
                (113, _) => Some(Status::Unloaded),
                (0, Ok((Some(Ok(pid)), _))) => Some(Status::Running { pid }),
                (0, Ok((None, Some(Ok([0 | 0x80, code]))))) => Some(Status::Exited { code }),
                (0, Ok((None, Some(Ok([low, _]))))) => NonZero::new(low & 0x7F).filter(|signal| signal.get() < 0x7F).map(|signal| Status::Signalled { signal }),
                (0, Ok((Some(Err(ParseIntError { .. })), _) | (None, Some(Err(ParseIntError { .. })) | None)) | Err(serde_path_to_error::Error { .. }))
                | (i32::MIN..=-1 | 1..=112 | 114..=i32::MAX, _) => None,
            };
            (read, format!("launchctl list {name}"))
        }
        Os::Linux => {
            #[derive(Deserialize)]
            #[serde(rename_all = "PascalCase")]
            struct Service {
                #[serde(rename = "MainPID")]
                main_pid: Option<String>,
                exec_main_code: Option<String>,
                exec_main_status: Option<String>,
            }
            let pairs = output.lines().filter_map(|line| line.split_once('='));
            let service = serde_path_to_error::deserialize::<_, Service>(Value::Object(pairs.map(|(key, value)| (key.to_owned(), Value::String(value.to_owned()))).collect()));
            let service = service.map(|Service { main_pid, exec_main_code, exec_main_status }| {
                (main_pid.map(|pid| pid.parse::<u32>().map(NonZero::new)), exec_main_code.map(|code| code.parse::<u8>()), exec_main_status.map(|ended| ended.parse::<u8>()))
            });
            let read = match (exit, service) {
                (0, Ok((Some(Ok(Some(pid))), Some(Ok(_)), Some(Ok(_))))) => Some(Status::Running { pid }),
                (0, Ok((Some(Ok(None)), Some(Ok(0)), Some(Ok(_))))) => Some(Status::Unloaded),
                (0, Ok((Some(Ok(None)), Some(Ok(1)), Some(Ok(code))))) => Some(Status::Exited { code }),
                (0, Ok((Some(Ok(None)), Some(Ok(2 | 3)), Some(Ok(signal))))) => NonZero::new(signal).map(|signal| Status::Signalled { signal }),
                (
                    0,
                    Ok(
                        (Some(Ok(None)), Some(Ok(4..=u8::MAX)), Some(Ok(_)))
                        | (None | Some(Err(ParseIntError { .. })), _, _)
                        | (_, None | Some(Err(ParseIntError { .. })), _)
                        | (_, _, None | Some(Err(ParseIntError { .. }))),
                    )
                    | Err(serde_path_to_error::Error { .. }),
                )
                | (i32::MIN..=-1 | 1..=i32::MAX, _) => None,
            };
            (read, format!("systemctl show {name}.service"))
        }
    };
    read.ok_or_else(|| PlanError::Status { command, exit, output: output.to_owned() })
}

#[must_use]
pub fn disabled(printed: &str, label: &str) -> bool {
    printed.lines().any(|line| line.trim().strip_prefix('"').and_then(|line| line.strip_prefix(label)).and_then(|line| line.strip_prefix('"')) == Some(" => disabled"))
}

#[must_use]
pub fn labels(printed: &str, prefix: &str) -> BTreeSet<String> {
    let section = printed.lines().map(str::trim).skip_while(|line| line.strip_suffix(" = {") != Some("services")).skip(1);
    let listed = section.take_while(|line| line.strip_prefix('}').is_none()).filter_map(|line| line.rsplit_once(char::is_whitespace));
    listed.map(|(_, label)| label).filter(|label| label.starts_with(prefix)).map(str::to_owned).collect()
}

pub fn planned(
    os: Os,
    prefix: &str,
    home: &Path,
    nofile: Option<u64>,
    wanted: &[Daemon<Keep, Scope>],
    held: &BTreeMap<PathBuf, Vec<u8>>,
    loaded: &BTreeMap<(String, Scope), Status>,
) -> Result<Vec<Change>, PlanError> {
    let refused = wanted.iter().filter_map(|daemon| match (os, daemon.scope, daemon.limits.files, nofile) {
        (Os::Linux, Scope::User, Some(files), Some(hard)) if u64::from(files.get()) > hard =>
            Some(Refusal::Unhonored { subject: (&daemon.id).into(), field: Field::Files, by: By::Supervisor(Supervisor::Systemd) }),
        (Os::Macos | Os::Linux, Scope::User | Scope::System, _, _) => None,
    });
    NEVec::try_from_vec(refused.collect()).map_or(Ok(()), |refusals| Err(PlanError::Refused(refusals)))?;
    let waiting = wanted.iter().map(|daemon| Ok((format!("{prefix}{}", daemon.id.name), (daemon, files(os, prefix, daemon, home)?)))).collect::<Result<BTreeMap<_, _>, PlanError>>()?;
    let named = |word: &str| match Name::try_new(word) {
        Ok(name) => Some(format!("{prefix}{name}")),
        Err(
            Refusal::Value { rule: _, found: _ }
            | Refusal::Duplicate { subject: _, by: _ }
            | Refusal::Unresolved { subject: _, names: _, within: _ }
            | Refusal::Unhonored { subject: _, field: _, by: _ }
            | Refusal::Cycle { daemon: _ },
        ) => None,
    };
    let scoped = |path: &Path| {
        let parent = path.parent()?;
        [Scope::User, Scope::System].into_iter().find(|scope| parent == folder(os, *scope, home) || parent == kept(*scope, home, Own::In(Subfolder::Daemons)))
    };
    let carrying = held.keys().filter_map(|path| Some(((named(path.file_name()?.to_str()?.strip_prefix(prefix)?.split_once('.')?.0)?, scoped(path)?), Some(path.clone()))));
    let listed = loaded.keys().filter_map(|(name, scope)| Some(((named(name.strip_prefix(prefix)?)?, *scope), None)));
    let present = grouped::<_, _, BTreeSet<PathBuf>>(carrying.chain(listed));
    let removals = present
        .into_iter()
        .filter_map(|((name, scope), paths)| {
            let own = waiting.get(&name).filter(move |(daemon, _)| daemon.scope == scope);
            let stray = paths.into_iter().filter(move |path| own.is_none_or(move |(_, rendered)| !rendered.contains_key(path))).collect::<BTreeSet<_>>();
            let link = systemd::link(os, scope, home, &name);
            (own.is_none() || !stray.is_empty()).then(move || Change { name, scope, act: Act::Remove(iter::chain(stray, link).collect()), upload: None, ready: None })
        })
        .collect::<Vec<_>>();
    let cleared = removals.iter().filter(|change| waiting.get(&change.name).is_some_and(move |(daemon, _)| daemon.scope == change.scope)).map(|change| change.name.as_str()).collect::<BTreeSet<_>>();
    let start = waiting.values().map(|(daemon, _)| (&daemon.id.name, *daemon)).collect::<BTreeMap<_, _>>();
    let layers = iter::successors(Some(start), |left| {
        let holding = left.iter().filter(move |(_, daemon)| daemon.after.iter().any(move |before| left.contains_key(&before.name)));
        let next = holding.map(|(name, daemon)| (*name, *daemon)).collect::<BTreeMap<_, _>>();
        match (left.is_empty(), next.len() == left.len()) {
            (true, _) => None,
            (false, true) => Some(BTreeMap::new()),
            (false, false) => Some(next),
        }
    });
    let ranks = layers.enumerate().flat_map(|(rank, layer)| layer.into_keys().map(move |name| (name, rank))).collect::<BTreeMap<_, _>>();
    let changes = waiting.into_iter().sorted_by_key(|(_, (daemon, _))| ranks.get(&daemon.id.name).copied()).map(|(name, (daemon, files))| {
        let removed = cleared.contains(name.as_str());
        let status = loaded.get(&(name.clone(), daemon.scope)).copied().filter(move |_| !removed).unwrap_or(Status::Unloaded);
        let running = match status {
            Status::Unloaded => false,
            Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ } => true,
        };
        let manual = match daemon.keep.start {
            Start::Manual => true,
            Start::Boot | Start::Login => false,
        };
        let differ = files.iter().any(|(path, bytes)| held.get(path) != Some(bytes));
        let act = match (running, differ, manual) {
            (true, true, _) => Act::Reload(files),
            (false, _, false) => Act::Load(files),
            (false, true, true) => Act::Write(files),
            (true, false, _) | (false, false, true) => Act::Unchanged,
        };
        let (upload, ready) = match &act {
            Act::Load(_) | Act::Reload(_) => (uploaded(prefix, daemon, home), daemon.keep.ready.clone().map(Box::new)),
            Act::Write(_) => (uploaded(prefix, daemon, home), None),
            Act::Unchanged | Act::Remove(_) => (None, None),
        };
        Change { name, scope: daemon.scope, act, upload, ready }
    });
    let changes = changes.collect::<Vec<_>>();
    Ok(iter::chain(removals, changes).collect())
}

#[must_use]
pub fn tend(scope: Scope, home: &Path) -> String {
    let digest = Hash::hash(kept(scope, home, Own::Folder).as_os_str().as_encoded_bytes());
    own(&format!("tend.{}", hex::encode(&digest[..6])))
}

pub fn timer(os: Os, scope: Scope, home: &Path, version: &str) -> Result<BTreeMap<PathBuf, Vec<u8>>, PlanError> {
    let name = tend(scope, home);
    let swept = match scope {
        Scope::User => vec!["--home".to_owned(), text(home.to_owned())?],
        Scope::System => vec!["--system".to_owned()],
    };
    let copy = text(kept(scope, home, Own::Engine { version }))?;
    let tended = iter::chain([copy.as_str(), "tend"], swept.iter().map(String::as_str));
    let folder = folder(os, scope, home);
    Ok(match os {
        Os::Macos => {
            let job = folder.join(format!("{name}.plist"));
            let log = text(kept(scope, home, Own::Log { name: &name }))?;
            let removed = [text(job.clone())?, log.clone(), text(kept(scope, home, Own::In(Subfolder::Logs)))?, text(kept(scope, home, Own::Folder))?];
            BTreeMap::from([(job, launchd::timer(&name, scope, &removed, tended, &log))])
        }
        Os::Linux => systemd::timer(&folder, &name, scope, tended)?,
    })
}

pub(crate) fn limit(os: Os, path: &Path, bytes: &[u8]) -> Option<Size> {
    let extension = path.extension()?;
    match (os, core::str::from_utf8(bytes)) {
        (Os::Macos, Ok(_) | Err(Utf8Error { .. })) if extension == "plist" => launchd::limit(bytes),
        (Os::Linux, Ok(unit)) if extension == "service" => systemd::limit(unit),
        (Os::Macos | Os::Linux, Ok(_) | Err(Utf8Error { .. })) => None,
    }
}

pub(crate) fn names(os: Os, bytes: &[u8], program: &str) -> bool {
    match (os, core::str::from_utf8(bytes)) {
        (Os::Macos, Ok(job)) => launchd::names(job, program),
        (Os::Linux, Ok(unit)) => systemd::names(unit, program),
        (Os::Macos | Os::Linux, Err(Utf8Error { .. })) => false,
    }
}

fn text(path: PathBuf) -> Result<String, PlanError> { path.into_os_string().into_string().map_err(|path| PlanError::Path { path: PathBuf::from(path) }) }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod launchd;
mod systemd;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use launchd::exit_timeout;
