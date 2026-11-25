//! Each daemon of `local` under the supervisor of its host, and the files the engine keeps on a host.
//!
//! The files each supervisor reads of a daemon, by path, with their bytes, the status each supervisor printed of a job, the plan of a host's
//! daemons against the files and jobs a driver read (decision 235), where the engine keeps each of its own files, and the files of the `tend`
//! timer. What differs per supervisor is written by its own module: the property list of launchd and the unit of systemd.

mod launchd;
mod systemd;

use core::num::{NonZero, ParseIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use itertools::Itertools as _;
use nonempty_collections::NEVec;
use sha2::{Digest as _, Sha256};
use zirbana_document::{Binary, CommandLine, Daemon, Program, Scope};
use zirbana_resolver::Keep;
use zirbana_types::{Name, Os, Refusal, Size, Start, Subject};

/// One change of a host's daemons: its daemon's name, `zirbana.<backend>.<environment>.<name>`, the scope whose supervisor carries it out, and
/// what it does (decisions 235, 405, 430, and 431).
///
/// A load, a reload, or a write copies its daemon's uploaded binary first, by its file in the engine's `daemons` folder and its source (decision
/// 241).
#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    pub scope: Scope,
    pub act: Act,
    pub upload: Option<(PathBuf, PathBuf)>,
}

/// What a change does, with every file its supervisor reads by path and its bytes, or every file it removes.
#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    /// Write each file and load the job.
    Load(BTreeMap<PathBuf, Vec<u8>>),
    /// Write each file and load the job again under them, with each file a supervisor reads at login or boot enabled and no other.
    Reload(BTreeMap<PathBuf, Vec<u8>>),
    /// Write each file and leave the job unloaded.
    Write(BTreeMap<PathBuf, Vec<u8>>),
    Unchanged,
    /// Unload the job and remove each file.
    Remove(BTreeSet<PathBuf>),
}

/// The status of a job, as `launchctl list <label>` (decision 233) or `systemctl show` (decision 421) printed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Loaded in no domain the reading reached.
    Unloaded,
    Running {
        pid: NonZero<u32>,
    },
    /// Its last run exited with this code.
    Exited {
        code: u8,
    },
    /// This signal ended its last run.
    Signalled {
        signal: NonZero<u8>,
    },
}

/// A reading of a supervisor's command that states no status, naming that command, `launchctl list <label>` or `systemctl show <unit>`, with its
/// exit and output (decisions 233 and 421).
#[derive(Debug, thiserror::Error)]
#[error("`{command}` exited {exit} with no status of its job: {output}")]
pub struct ParseStatusError {
    command: String,
    exit: i32,
    output: String,
}

/// One of the engine's own files in its folder on a host, each `name` a daemon's, `zirbana.<backend>.<environment>.<name>`.
#[derive(Debug, Clone, Copy)]
pub enum Own<'name> {
    /// The folder itself.
    Folder,
    /// A daemon's output.
    Log { name: &'name str },
    /// A daemon's variables, as systemd reads them.
    Environment { name: &'name str },
    /// The property list of a daemon whose start is `'manual'`, which no domain of launchd loads at login or boot.
    Job { name: &'name str },
    /// The folder of a daemon's uploaded binary.
    Uploads { name: &'name str },
    /// A daemon's uploaded binary, by its file's name.
    Upload { name: &'name str, file: &'name str },
    /// The engine's own copy of this version.
    Engine { version: &'name str },
    /// The renewed deadline of an expiring container, by Docker's name for it (decision 226).
    Deadline { name: &'name str },
    /// The socket the session process of this engine version listens on (decision 242).
    Session { version: &'name str },
}

/// Every file a host's supervisor reads of a daemon named `prefix` and its id, by path, with its bytes (decisions 230, 239, and 405).
///
/// A daemon of `local` takes the prefix of its backend and environment, and a job of the engine's own [`OWN`] alone (decision 240). On a Mac it is
/// its property list, in the folder of its scope or, for a `'manual'` daemon, in the engine's `daemons` folder, and on Linux its unit beside its
/// environment file. Where the daemon states none they hold the `PATH` of decision 232, the engine's folder as its folder, and no user (decision
/// 391). The program is its uploaded file in the engine's `daemons` folder where `binary` uploads one (decision 232), and as written otherwise,
/// which [`located`] gives from `/`. A home that is no UTF-8 fails, since both files are text.
pub fn files(os: Os, prefix: &str, daemon: &Daemon<Keep, Scope>, home: &Path) -> io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let name = format!("{prefix}{}", daemon.id.name);
    let text = |path: PathBuf| path.into_os_string().into_string().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a path of the engine's folder is no UTF-8"));
    let log = text(kept(daemon.scope, home, Own::Log { name: &name }))?;
    let cwd = daemon.cwd.clone().map_or_else(|| text(kept(daemon.scope, home, Own::Folder)), Ok)?;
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

/// The file a daemon's binary is uploaded to and the file it is copied from, where its `binary` uploads one (decisions 232, 241, and 420).
///
/// The first is its program's name in the engine's `daemons` folder of its scope, and the second the path `file(...)` states, which a relative
/// path reads from the definition's folder, where the engine runs. A program from `/` names no upload, and runs as written.
#[must_use]
pub fn uploaded<K>(prefix: &str, daemon: &Daemon<K, Scope>, home: &Path) -> Option<(PathBuf, PathBuf)> {
    match (&daemon.command.program, &daemon.binary) {
        (Program::Bare(file), Binary::File(source)) => Some((kept(daemon.scope, home, Own::Upload { name: &format!("{prefix}{}", daemon.id.name), file }), PathBuf::from(source))),
        (Program::Bare(_) | Program::Absolute(_), Binary::Present) | (Program::Absolute(_), Binary::File(_)) => None,
    }
}

/// The `PATH` of decision 232, each supervisor's own search path.
///
/// A daemon that states none runs under it, and a driver finds an unqualified program along it, the first folder holding it first.
#[must_use]
pub const fn path(os: Os) -> &'static str {
    match os {
        Os::Macos => "/usr/bin:/bin:/usr/sbin:/sbin",
        Os::Linux => "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
    }
}

/// Each daemon with the unqualified program its host holds written from `/` (decisions 232, 419, and 441).
///
/// `found` holds each such program the driver found along [`path`] for the scope of a daemon that names it, by that scope and its name, with its
/// path. A program from `/` and one of an uploaded binary stay as written, and an unqualified one `found` lacks is refused as `Unresolved`,
/// naming the daemon, the program, and `local`, beside every other refusal of the daemons.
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

/// Whether `launchctl print-disabled <domain>` printed `label` as disabled.
///
/// Such an entry of launchd's database of overrides refuses the job's `bootstrap` until an `enable`, which writes an entry of its own that no
/// command removes (section 08.2 row 01).
#[must_use]
pub fn disabled(printed: &str, label: &str) -> bool {
    printed.lines().any(|line| line.trim().strip_prefix('"').and_then(|line| line.strip_prefix(label)).and_then(|line| line.strip_prefix('"')) == Some(" => disabled"))
}

/// The status of a job from what its supervisor printed and its exit, `name` being the label or the unit's daemon.
///
/// The reading is `launchctl list <label>` (decision 233) or `systemctl show <unit>` of `MainPID`, `ExecMainCode`, and `ExecMainStatus`
/// (decision 421).
pub fn status(os: Os, name: &str, exit: i32, output: &str) -> Result<Status, ParseStatusError> {
    let read = match os {
        // Exit 113 is unloaded, a `PID` running, and a `LastExitStatus` a wait status of an exit code or a signal, any other exit, or an exit 0
        // with neither key, stating none. A key of the job's own dictionary sits one tab in, and a key of a nested dictionary two or more.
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
        // A main process is running, code 0 with none is not loaded, code 1 an exit of `ExecMainStatus`, codes 2 and 3 a signal of it, and any
        // other code, exit, or output states none.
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

/// The plan of the daemons named under `prefix` on a host: the changes of each daemon's name in byte order of names.
///
/// `held` holds each file the driver read with its bytes, a path under `home` being of user scope and any other of system scope, and `loaded`
/// the status of each job under the prefix its scope's supervisor lists (decision 431). A name under the prefix that a held file carries, its first
/// dot-free word after the prefix where that word is a `Name` (decision 240), or that `loaded` lists, is removed in each scope no wanted daemon of
/// that name takes, with its held files there and on systemd the link its `[Install]` section makes.
/// A held file of a wanted daemon's own scope at a path its files lack, as after a change of its start on a Mac, is removed with its job before
/// its change (decision 430).
///
/// A wanted daemon's bytes differ where a file of `files` is absent from `held` or holds other bytes, and its job is loaded where its status is
/// any but `Unloaded` and no removal of its own scope came before: a loaded job whose bytes differ is reloaded, an unloaded one loaded, and a
/// manual one written and left unloaded (decisions 233, 235, and 405). Each change but `Unchanged` of a daemon whose binary is uploaded carries
/// that upload, and a driver leaves a daemon's files out of `held` where its uploaded file differs from its source, so it reads as differing
/// (decision 241).
pub fn planned(os: Os, prefix: &str, home: &Path, wanted: &[Daemon<Keep, Scope>], held: &BTreeMap<PathBuf, Vec<u8>>, loaded: &BTreeMap<(String, Scope), Status>) -> io::Result<Vec<Change>> {
    // A word after the prefix that is no name carries no daemon's name (decision 240), and a name refuses nothing else.
    let under = |word: &str| match Name::try_new(word) {
        Ok(name) => Some(format!("{prefix}{name}")),
        Err(Refusal::Value { rule: _, found: _ } | Refusal::Duplicate { .. } | Refusal::Unresolved { .. } | Refusal::Unhonored { .. } | Refusal::Cycle { .. }) => None,
    };
    let carrying = held.keys().filter_map(|path| {
        let name = under(path.file_name()?.to_str()?.strip_prefix(prefix)?.split_once('.')?.0)?;
        Some(((name, if path.starts_with(home) { Scope::User } else { Scope::System }), Some(path)))
    });
    let listed = loaded.keys().filter_map(|(name, scope)| Some(((under(name.strip_prefix(prefix)?)?, *scope), None)));
    let mut present = carrying.chain(listed).fold(BTreeMap::<String, BTreeMap<Scope, BTreeSet<PathBuf>>>::new(), |mut present, ((name, scope), path)| {
        present.entry(name).or_default().entry(scope).or_default().extend(path.cloned());
        present
    });
    let mut wanted = wanted.iter().map(|daemon| (format!("{prefix}{}", daemon.id.name), daemon)).collect::<BTreeMap<_, _>>();
    let names = present.keys().chain(wanted.keys()).cloned().collect::<BTreeSet<_>>();
    let mut plan = Vec::new();
    for name in names {
        let daemon = wanted.remove(&name);
        let files = daemon.map(|daemon| files(os, prefix, daemon, home)).transpose()?;
        let mut cleared = false;
        for (scope, mut paths) in present.remove(&name).unwrap_or_default() {
            let own = daemon.zip(files.as_ref()).filter(|(daemon, _)| daemon.scope == scope);
            paths.retain(|path| own.is_none_or(|(_, rendered)| !rendered.contains_key(path)));
            if own.is_none() || !paths.is_empty() {
                cleared |= own.is_some();
                paths.extend(systemd::link(os, scope, home, &name));
                plan.push(Change { name: name.clone(), scope, act: Act::Remove(paths), upload: None });
            }
        }
        let Some((daemon, files)) = daemon.zip(files) else { continue };
        let status = if cleared { Status::Unloaded } else { loaded.get(&(name.clone(), daemon.scope)).copied().unwrap_or(Status::Unloaded) };
        let differ = files.iter().any(|(path, bytes)| held.get(path) != Some(bytes));
        let act = match (status == Status::Unloaded, differ, daemon.keep.start == Start::Manual) {
            (false, true, _) => Act::Reload(files),
            (true, _, false) => Act::Load(files),
            (true, true, true) => Act::Write(files),
            (false, false, _) | (true, false, true) => Act::Unchanged,
        };
        let upload = uploaded(prefix, daemon, home).filter(|_| !matches!(act, Act::Unchanged));
        plan.push(Change { name, scope: daemon.scope, act, upload });
    }
    Ok(plan)
}

/// The folder of a host's supervisor files under a scope: `~/Library/LaunchAgents` or `/Library/LaunchDaemons` on a Mac, and
/// `~/.config/systemd/user` or `/etc/systemd/system` on Linux (section 08.3 row 03).
#[must_use]
pub fn folder(os: Os, scope: Scope, home: &Path) -> PathBuf {
    match (os, scope) {
        (Os::Macos, Scope::User) => home.join("Library/LaunchAgents"),
        (Os::Macos, Scope::System) => PathBuf::from("/Library/LaunchDaemons"),
        (Os::Linux, Scope::User) => home.join(".config/systemd/user"),
        (Os::Linux, Scope::System) => PathBuf::from("/etc/systemd/system"),
    }
}

/// Where the engine keeps one of its own files: in `~/.zirbana` under user scope and `/var/lib/zirbana` under system scope, on a Mac and on Linux
/// alike (decision 205).
#[must_use]
pub fn kept(scope: Scope, home: &Path, own: Own<'_>) -> PathBuf {
    let folder = match scope {
        Scope::User => home.join(".zirbana"),
        Scope::System => PathBuf::from("/var/lib/zirbana"),
    };
    match own {
        Own::Folder => folder,
        Own::Log { name } => folder.join(format!("logs/{name}.log")),
        Own::Environment { name } => folder.join(format!("daemons/{name}.env")),
        Own::Job { name } => folder.join(format!("daemons/{name}.plist")),
        Own::Uploads { name } => folder.join(format!("daemons/{name}")),
        Own::Upload { name, file } => folder.join(format!("daemons/{name}/{file}")),
        Own::Engine { version } => folder.join(format!("engine/{version}/zirbana")),
        Own::Deadline { name } => folder.join(format!("deadlines/{name}")),
        Own::Session { version } => folder.join(format!("session/{version}.sock")),
    }
}

/// The size in bytes a daemon's log rotates past, as its own supervisor file at `path` holds it: a key of a property list on a Mac and of a unit
/// on Linux, which each module writes and reads by one name (decision 485). Any other file, as an environment file whose variable holds that
/// key's text (decision 384), and one that holds none, as a timer's or one an engine before that decision wrote, gives none.
#[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 485: a file whose limit reads as no count above zero states none, and its log stays unrotated"))]
pub(crate) fn limit(os: Os, path: &Path, bytes: &[u8]) -> Option<Size> {
    match (os, path.extension().and_then(OsStr::to_str)) {
        (Os::Macos, Some("plist")) => launchd::limit(bytes),
        (Os::Linux, Some("service")) => systemd::limit(core::str::from_utf8(bytes).ok()?),
        (Os::Macos | Os::Linux, _) => None,
    }
}

/// Whether a supervisor's file names `program` as its writer writes a program, which a sweep finds an own copy by: as XML text on a Mac
/// (decision 230) and as the first word of `ExecStart=` on Linux (decision 384), a file that is no UTF-8 naming none.
pub(crate) fn names(os: Os, bytes: &[u8], program: &str) -> bool {
    core::str::from_utf8(bytes).is_ok_and(|text| match os {
        Os::Macos => launchd::names(text, program),
        Os::Linux => systemd::names(text, program),
    })
}

/// The name of the `tend` timer of the engine's folder of a scope under `home`, its label on a Mac and its units' name on Linux.
///
/// It is `zirbana.tend.` and the first twelve hex digits of the SHA-256 of that folder's path, so two folders of one user each hold a timer of
/// their own, which sweeps its own folder (decision 488, open row 195).
#[must_use]
pub fn tend(scope: Scope, home: &Path) -> String {
    let digest = Sha256::digest(kept(scope, home, Own::Folder).as_os_str().as_encoded_bytes());
    own(&format!("tend.{}", hex::encode(digest.iter().take(6).copied().collect::<Vec<_>>())))
}

/// Every file of the `tend` timer of a host under a scope, by path, with its bytes (section 08.5, decisions 250 and 251).
///
/// Each runs the engine's own copy of `version` with `tend --home <home>` (decision 241) every 15 minutes, at low priority as Apple's own periodic
/// sweep `com.apple.newsyslog` runs: on a Mac the job [`tend`] names at those minutes of each hour, loading in each domain of its scope as a
/// daemon's property list does, and on Linux the timer of that name, which catches up a run missed while the host was off, and the service it
/// starts, which runs once per start. A home that is no UTF-8 fails.
pub fn timer(os: Os, scope: Scope, home: &Path, version: &str) -> io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let name = tend(scope, home);
    let within = home.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the home a timer sweeps is no UTF-8"))?;
    let folder = folder(os, scope, home);
    let copy =
        kept(scope, home, Own::Engine { version }).into_os_string().into_string().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the engine's own copy has a path that is no UTF-8"))?;
    Ok(match os {
        Os::Macos => BTreeMap::from([(folder.join(format!("{name}.plist")), launchd::timer(&name, scope, &copy, within)?)]),
        Os::Linux => systemd::timer(&copy, within).map(|(extension, text)| (folder.join(format!("{name}.{extension}")), text.into_bytes())).into(),
    })
}

/// The prefix of each job the engine writes, a job of its own taking it alone, with no backend and no environment (decisions 209, 240, and 250).
pub const OWN: &str = "zirbana.";

/// The name of a job of the engine's own, `zirbana.<word>`: the guest's agent's `zirbana.lima` and the word [`tend`] gives a timer, which
/// [`files`] gives a daemon named under [`OWN`].
#[must_use]
pub fn own(word: &str) -> String { format!("{OWN}{word}") }

/// The prefix of each daemon's name of an environment of a backend, `zirbana.<backend>.<environment>.` (section 08.4).
#[must_use]
pub fn prefixed(backend: &Name, environment: &Name) -> String { format!("{OWN}{backend}.{environment}.") }
