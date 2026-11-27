mod launchd;
mod systemd;

use core::num::{NonZero, ParseIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use zirbana_document::{Binary, CommandLine, Daemon, Program};
use zirbana_resolver::Keep;
use zirbana_types::{Name, Os, Ready, Refusal, Scope, Size, Start, Subject};

use crate::folder::{Own, kept};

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

#[derive(Debug, thiserror::Error)]
#[error("`{command}` exited {exit} with no status of its job: {output}")]
pub struct ParseStatusError {
    command: String,
    exit: i32,
    output: String,
}

pub fn files(os: Os, prefix: &str, daemon: &Daemon<Keep, Scope>, home: &Path) -> io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let name = format!("{prefix}{}", daemon.id.name);
    let text = |path: PathBuf| path.into_os_string().into_string().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a path of the engine's folder is no UTF-8"));
    let log = text(kept(daemon.scope, home, Own::Log { name: &name }))?;
    let cwd = daemon.cwd.as_ref().map_or_else(|| text(kept(daemon.scope, home, Own::Folder)), |cwd| Ok(cwd.as_ref().to_owned()))?;
    let program = uploaded(prefix, daemon, home).map_or_else(|| Ok(daemon.command.program.as_ref().to_owned()), |(copy, _)| text(copy))?;
    Ok(match os {
        Os::Macos => {
            let path = match daemon.keep.start {
                Start::Manual => kept(daemon.scope, home, Own::Job { name: &name }),
                Start::Boot | Start::Login => folder(os, daemon.scope, home).join(format!("{name}.plist")),
            };
            BTreeMap::from([(path, launchd::job(&name, &program, daemon, &log, &cwd)?)])
        }
        Os::Linux => {
            let variables = kept(daemon.scope, home, Own::Environment { name: &name });
            let after = daemon.after.iter().map(|before| format!("{prefix}{}", before.name));
            let unit = systemd::unit(&program, daemon, after, &text(variables.clone())?, &log, &cwd)?;
            BTreeMap::from([(folder(os, daemon.scope, home).join(format!("{name}.service")), unit.into_bytes()), (variables, systemd::environment(daemon).into_bytes())])
        }
    })
}

#[must_use]
pub fn uploaded<K>(prefix: &str, daemon: &Daemon<K, Scope>, home: &Path) -> Option<(PathBuf, PathBuf)> {
    match (&daemon.command.program, &daemon.binary) {
        (Program::Bare(file), Binary::File(source)) => Some((kept(daemon.scope, home, Own::Upload { name: &format!("{prefix}{}", daemon.id.name), file }), PathBuf::from(source))),
        (Program::Bare(_) | Program::Absolute(_), Binary::Present) | (Program::Absolute(_), Binary::File(_)) => None,
    }
}

#[must_use]
pub const fn path(os: Os) -> &'static str {
    match os {
        Os::Macos => "/usr/bin:/bin:/usr/sbin:/sbin",
        Os::Linux => "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
    }
}

pub fn located(daemons: Vec<Daemon<Keep, Scope>>, found: &BTreeMap<(Scope, String), String>) -> Result<Vec<Daemon<Keep, Scope>>, NEVec<Refusal>> {
    let (located, refused): (Vec<_>, Vec<_>) = daemons
        .into_iter()
        .map(|daemon| match (&daemon.command.program, &daemon.binary) {
            (Program::Bare(program), Binary::Present) => match found.get(&(daemon.scope, program.clone())) {
                Some(path) => Ok(Daemon { command: CommandLine { program: Program::Absolute(path.clone()), ..daemon.command }, ..daemon }),
                None => Err(Refusal::Unresolved { subject: (&daemon.id).into(), names: Subject::Program(program.clone()), within: Box::new(Subject::Local) }),
            },
            (Program::Absolute(_), Binary::Present | Binary::File(_)) | (Program::Bare(_), Binary::File(_)) => Ok(daemon),
        })
        .partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(located), Err)
}

#[must_use]
pub fn disabled(printed: &str, label: &str) -> bool {
    printed.lines().any(|line| line.trim().strip_prefix('"').and_then(|line| line.strip_prefix(label)).and_then(|line| line.strip_prefix('"')) == Some(" => disabled"))
}

pub fn status(os: Os, name: &str, exit: i32, output: &str) -> Result<Status, ParseStatusError> {
    let read = match os {
        Os::Macos => {
            let value = |key: &str| output.lines().find_map(|line| line.strip_prefix('\t')?.strip_prefix(key)?.strip_prefix(" = ")?.strip_suffix(';'));
            match (exit, value(r#""PID""#).map(str::parse::<NonZero<u32>>), value(r#""LastExitStatus""#).map(str::parse::<u16>)) {
                (113, _, _) => Some(Status::Unloaded),
                (0, Some(Ok(pid)), _) => Some(Status::Running { pid }),
                (0, None, Some(Ok(wait))) => {
                    let [low, code] = wait.to_le_bytes();
                    Some(NonZero::new(low & 0x7F).map_or(Status::Exited { code }, |signal| Status::Signalled { signal }))
                }
                (0, Some(Err(ParseIntError { .. })), _) | (0, None, Some(Err(ParseIntError { .. })) | None) | (i32::MIN..=-1 | 1..=112 | 114..=i32::MAX, _, _) => None,
            }
        }
        Os::Linux => {
            let value = |key: &str| output.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('='));
            match (exit, value("MainPID").map(str::parse::<u32>), value("ExecMainCode").map(str::parse::<u8>), value("ExecMainStatus").map(str::parse::<u8>)) {
                (0, Some(Ok(pid)), Some(Ok(code)), Some(Ok(status))) => match (NonZero::new(pid), code) {
                    (Some(pid), _) => Some(Status::Running { pid }),
                    (None, 0) => Some(Status::Unloaded),
                    (None, 1) => Some(Status::Exited { code: status }),
                    (None, 2 | 3) => NonZero::new(status).map(|signal| Status::Signalled { signal }),
                    (None, 4..=u8::MAX) => None,
                },
                (i32::MIN..=-1 | 1..=i32::MAX, _, _, _)
                | (0, None | Some(Err(ParseIntError { .. })), _, _)
                | (0, _, None | Some(Err(ParseIntError { .. })), _)
                | (0, _, _, None | Some(Err(ParseIntError { .. }))) => None,
            }
        }
    };
    read.ok_or_else(|| ParseStatusError {
        command: match os {
            Os::Macos => format!("launchctl list {name}"),
            Os::Linux => format!("systemctl show {name}.service"),
        },
        exit,
        output: output.to_owned(),
    })
}

pub fn planned(os: Os, prefix: &str, home: &Path, wanted: &[Daemon<Keep, Scope>], held: &BTreeMap<PathBuf, Vec<u8>>, loaded: &BTreeMap<(String, Scope), Status>) -> io::Result<Vec<Change>> {
    let under = |word: &str| match Name::try_new(word) {
        Ok(name) => Some(format!("{prefix}{name}")),
        Err(Refusal::Value { rule: _, found: _ } | Refusal::Duplicate { .. } | Refusal::Unresolved { .. } | Refusal::Unhonored { .. } | Refusal::Cycle { .. }) => None,
    };
    let carrying = held.keys().filter_map(|path| {
        let name = under(path.file_name()?.to_str()?.strip_prefix(prefix)?.split_once('.')?.0)?;
        Some(((name, if path.starts_with(home) { Scope::User } else { Scope::System }), Some(path)))
    });
    let listed = loaded.keys().filter_map(|(name, scope)| Some(((under(name.strip_prefix(prefix)?)?, *scope), None)));
    let present = carrying.chain(listed).fold(BTreeMap::<(String, Scope), BTreeSet<PathBuf>>::new(), |mut present, (key, path)| {
        present.entry(key).or_default().extend(path.cloned());
        present
    });
    let mut waiting = wanted.iter().map(|daemon| Ok((format!("{prefix}{}", daemon.id.name), (daemon, files(os, prefix, daemon, home)?)))).collect::<io::Result<BTreeMap<_, _>>>()?;
    let mut plan = present
        .into_iter()
        .filter_map(|((name, scope), mut paths)| {
            let own = waiting.get(&name).filter(|(daemon, _)| daemon.scope == scope);
            paths.retain(|path| own.is_none_or(|(_, rendered)| !rendered.contains_key(path)));
            (own.is_none() || !paths.is_empty()).then(|| {
                paths.extend(systemd::link(os, scope, home, &name));
                Change { name, scope, act: Act::Remove(paths), upload: None, ready: None }
            })
        })
        .collect::<Vec<_>>();
    let cleared = plan.iter().filter(|change| waiting.get(&change.name).is_some_and(|(daemon, _)| daemon.scope == change.scope)).map(|change| change.name.clone()).collect::<BTreeSet<_>>();
    while !waiting.is_empty() {
        let free = waiting.iter().filter(|(_, (daemon, _))| daemon.after.iter().all(|before| waiting.values().all(|(other, _)| other.id.name != before.name)));
        let round = free.map(|(name, _)| name.clone()).collect::<Vec<_>>();
        let round = if round.is_empty() { waiting.keys().cloned().collect() } else { round };
        for (name, (daemon, files)) in round.into_iter().filter_map(|name| waiting.remove_entry(&name)) {
            let status = if cleared.contains(&name) { Status::Unloaded } else { loaded.get(&(name.clone(), daemon.scope)).copied().unwrap_or(Status::Unloaded) };
            let differ = files.iter().any(|(path, bytes)| held.get(path) != Some(bytes));
            let act = match (status == Status::Unloaded, differ, daemon.keep.start == Start::Manual) {
                (false, true, _) => Act::Reload(files),
                (true, _, false) => Act::Load(files),
                (true, true, true) => Act::Write(files),
                (false, false, _) | (true, false, true) => Act::Unchanged,
            };
            let (upload, ready) = match &act {
                Act::Load(_) | Act::Reload(_) => (uploaded(prefix, daemon, home), daemon.keep.ready.clone().map(Box::new)),
                Act::Write(_) => (uploaded(prefix, daemon, home), None),
                Act::Unchanged | Act::Remove(_) => (None, None),
            };
            plan.push(Change { name, scope: daemon.scope, act, upload, ready });
        }
    }
    Ok(plan)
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

#[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A file whose limit reads as no count above zero states none, and its log stays unrotated"))]
pub(crate) fn limit(os: Os, path: &Path, bytes: &[u8]) -> Option<Size> {
    match (os, path.extension().and_then(OsStr::to_str)) {
        (Os::Macos, Some("plist")) => launchd::limit(bytes),
        (Os::Linux, Some("service")) => systemd::limit(core::str::from_utf8(bytes).ok()?),
        (Os::Macos | Os::Linux, _) => None,
    }
}

pub(crate) fn names(os: Os, bytes: &[u8], program: &str) -> bool {
    core::str::from_utf8(bytes).is_ok_and(|text| match os {
        Os::Macos => launchd::names(text, program),
        Os::Linux => systemd::names(text, program),
    })
}

#[must_use]
pub fn tend(scope: Scope, home: &Path) -> String {
    let digest = Hash::hash(kept(scope, home, Own::Folder).as_os_str().as_encoded_bytes());
    own(&format!("tend.{}", hex::encode(&digest[..6])))
}

pub fn timer(os: Os, scope: Scope, home: &Path, version: &str) -> io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let name = tend(scope, home);
    let unicode = |path: PathBuf, what: &str| path.into_os_string().into_string().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, format!("{what} is no UTF-8")));
    let swept = match scope {
        Scope::User => vec!["--home".to_owned(), unicode(home.to_owned(), "the home a timer sweeps")?],
        Scope::System => vec!["--system".to_owned()],
    };
    let copy = unicode(kept(scope, home, Own::Engine { version }), "the path of the engine's own copy")?;
    let folder = folder(os, scope, home);
    Ok(match os {
        Os::Macos => BTreeMap::from([(folder.join(format!("{name}.plist")), launchd::timer(&name, scope, &copy, &swept)?)]),
        Os::Linux => systemd::timer(&copy, &swept).map(|(extension, text)| (folder.join(format!("{name}.{extension}")), text.into_bytes())).into(),
    })
}

pub const OWN: &str = "zirbana.";

#[must_use]
pub fn own(word: &str) -> String { format!("{OWN}{word}") }

#[must_use]
pub fn prefixed(backend: &Name, environment: &Name) -> String { format!("{OWN}{backend}.{environment}.") }
