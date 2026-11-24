//! Each daemon of `local` under the supervisor of its host, and the files and lifetimes the engine keeps on a host.
//!
//! The bytes of a daemon's launchd property list and the text of its systemd unit, the status each supervisor printed of a job, the plan of a host's
//! daemons against the files and status a driver read (decision 235), where the engine keeps each of its own files, the files of the `tend` timer,
//! and the renewal of an expiring container's deadline.

use core::iter;
use core::num::{NonZero, ParseIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use bollard_stubs::models::{ContainerStatsResponse, ContainerSummary};
use jiff::{Span, Timestamp};
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::writer::Writer;
use zirbana_document::{Daemon, Limits, Scope};
use zirbana_resolver::{Keep, Os};
use zirbana_types::{Attempts, Duration, Name, Ready, Refusal, Restart, Size, Start, Stop};

use crate::docker::TIME;
use crate::tend::MINUTES;

/// A daemon's service unit, and the environment file it names.
#[derive(Debug)]
pub struct Unit {
    pub service: String,
    pub environment: String,
}

/// What a host's supervisor reads for one daemon: the bytes of its property list on a Mac, or its unit on Linux.
#[derive(Debug)]
pub enum Rendered {
    Launchd(Vec<u8>),
    Systemd(Unit),
}

/// The status of a job, as `launchctl list <label>` (decision 233) or `systemctl show` (decision 421) printed it.
#[derive(Debug, PartialEq, Eq)]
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

/// One change of a host's daemons, each `name` a daemon's `zirbana.<backend>.<environment>.<name>` and `files` every file its supervisor reads,
/// by path, with its bytes (decisions 235 and 405).
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    /// Write each file and load the job.
    Load {
        name: String,
        files: BTreeMap<PathBuf, Vec<u8>>,
    },
    /// Write each file and load the job again under them, enabling nothing.
    Reload {
        name: String,
        files: BTreeMap<PathBuf, Vec<u8>>,
    },
    /// Write each file and leave the job unloaded.
    Write {
        name: String,
        files: BTreeMap<PathBuf, Vec<u8>>,
    },
    Unchanged {
        name: String,
    },
    /// Unload the job and remove each of these files.
    Remove {
        name: String,
        files: BTreeSet<PathBuf>,
    },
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
    /// A daemon's uploaded binary, by its file's name.
    Upload { name: &'name str, file: &'name str },
    /// The engine's own copy of this version.
    Engine { version: &'name str },
    /// The renewed deadline of an expiring container, by Docker's name for it (decision 226).
    Deadline { name: &'name str },
    /// The socket the session process of this engine version listens on (decision 242).
    Session { version: &'name str },
}

/// The deadline file of an expiring container: its deadline, and the bytes it had received when a sweep last wrote it (decision 226).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub deadline: Timestamp,
    pub received: u64,
}

/// What fails a renewal: a `zirbana.time` label that states no time above zero, or jiff's refusal of that label's text or of the deadline it gives.
#[derive(Debug, thiserror::Error)]
pub enum RenewalError {
    #[error(transparent)]
    Time(#[from] Refusal),
    #[error(transparent)]
    Jiff(#[from] jiff::Error),
}

/// The property list of a daemon, as `plutil -convert xml1` writes it: the XML declaration, Apple's doctype, tab indentation, and each dictionary
/// in byte order of its keys (decision 230).
///
/// Where the daemon states none it holds the `PATH` of decision 232, the engine's folder as its folder, and no user (decision 391), and `command`
/// is written as given, and the job loads in each domain of its scope.
pub fn property_list(backend: &Name, environment: &Name, daemon: &Daemon<Keep, Scope>, home: &Path) -> io::Result<Vec<u8>> {
    let Daemon {
        id: _,
        command,
        binary: _,
        scope,
        env: _,
        cwd: _,
        user,
        limits: Limits { memory: _, cpus: _, files },
        after: _,
        logs: _,
        keep: Keep { start: _, restart, attempts: _, ready: _, stop: Stop { signal: _, within } },
        on: _,
    } = daemon;
    let [name, log, folder] = placed(backend, environment, daemon, home);
    let files = || files.map(|files| Value::Dict(BTreeMap::from([("NumberOfFiles", Value::Integer(files.get().into()))])));
    let job = [
        ("EnvironmentVariables", Some(Value::Dict(variables(daemon, "/usr/bin:/bin:/usr/sbin:/sbin").map(|(key, value)| (key, Value::String(value))).collect()))),
        ("ExitTimeOut", Some(Value::Integer(within.seconds()))),
        ("HardResourceLimits", files()),
        (
            "KeepAlive",
            match restart {
                Restart::Never => None,
                Restart::OnFailure => Some(Value::Dict(BTreeMap::from([("SuccessfulExit", Value::Bool(false))]))),
                Restart::Always => Some(Value::Bool(true)),
            },
        ),
        ("Label", Some(Value::String(&name))),
        ("LimitLoadToSessionType", Some(sessions(*scope))),
        ("ProgramArguments", Some(Value::Array(iter::once(command.program.as_ref()).chain(command.arguments.iter().map(String::as_str)).map(Value::String).collect()))),
        ("RunAtLoad", Some(Value::Bool(true))),
        ("SoftResourceLimits", files()),
        ("StandardErrorPath", Some(Value::String(&log))),
        ("StandardOutPath", Some(Value::String(&log))),
        ("UserName", user.as_deref().map(Value::String)),
        ("WorkingDirectory", Some(Value::String(&folder))),
    ];
    plist(job.into_iter().filter_map(|(key, value)| Some((key, value?))).collect())
}

/// The unit of a daemon and its environment file.
///
/// Each time is in whole seconds, each size in bytes, a signal is `SIG` and its name, and each daemon it starts after is its unit's name (decision
/// 382), with the backoff of section 08.2 and the quoting of decision 384, a line break and a carriage return inside a quoted argument written
/// as the escapes `\n` and `\r`, since systemd ends a line of a unit at either, and `$` of the program written once, since systemd runs its path
/// as written.
///
/// Where the daemon states none it holds the `PATH` of decision 232, the engine's folder as its folder, and no user (decision 391), and `command`
/// is written as given.
#[must_use]
pub fn unit(backend: &Name, environment: &Name, daemon: &Daemon<Keep, Scope>, home: &Path) -> Unit {
    let Daemon {
        id: _,
        command,
        binary: _,
        scope,
        env: _,
        cwd: _,
        user,
        limits: Limits { memory, cpus, files },
        after,
        logs: _,
        keep: Keep { start: _, restart, attempts, ready, stop: Stop { signal, within } },
        on: _,
    } = daemon;
    let [name, log, folder] = placed(backend, environment, daemon, home);
    let ordered = after.iter().map(|before| named(backend, environment, &before.name)).flat_map(|before| [format!("After={before}.service"), format!("Wants={before}.service")]);
    let limited = match attempts {
        Attempts::Unlimited => "StartLimitIntervalSec=0".to_owned(),
        Attempts::Count(count) => format!("StartLimitBurst={count}\nStartLimitIntervalSec=infinity"),
    };
    // Every argument doubles `$` and `%`, which systemd expands in a command line alone, and an empty one is quoted, else it would be none. The
    // program doubles `%` alone, since systemd expands specifiers in the path it runs and no variable.
    let arguments = command
        .arguments
        .iter()
        .map(|argument| if argument.is_empty() { r#""""#.to_owned() } else { quoted(argument).replace('$', "$$").replace('%', "%%").replace('\n', r"\n").replace('\r', r"\r") });
    let arguments = iter::once(quoted(command.program.as_ref()).replace('%', "%%")).chain(arguments);
    let service = [
        Some(format!(
            "Type={}",
            match ready {
                Some(Ready::Notify) => "notify",
                Some(Ready::Http(_) | Ready::Tcp(_) | Ready::Exec(_)) | None => "exec",
            }
        )),
        Some(format!("ExecStart={}", arguments.collect::<Vec<_>>().join(" "))),
        Some(format!("EnvironmentFile={}", kept(*scope, home, Own::Environment { name: &name }).display())),
        Some(format!("WorkingDirectory={folder}")),
        user.as_ref().map(|user| format!("User={user}")),
        memory.map(|Size(bytes)| format!("MemoryMax={bytes}")),
        cpus.map(|cpus| format!("CPUQuota={}%", u32::from(cpus.get()) * 100)),
        files.map(|files| format!("LimitNOFILE={files}")),
        Some(format!("StandardOutput=append:{log}\nStandardError=append:{log}")),
        // systemd's word for no restart is `no`, and its other two are the words `Restart` prints.
        Some(match restart {
            Restart::Never => "Restart=no".to_owned(),
            Restart::OnFailure | Restart::Always => format!("Restart={restart}"),
        }),
        Some("RestartSec=100ms\nRestartSteps=10\nRestartMaxDelaySec=1min".to_owned()),
        signal.map(|signal| format!("KillSignal=SIG{signal}")),
        Some(format!("TimeoutStopSec={}", within.seconds())),
    ];
    let wanted = match scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    };
    Unit {
        service: format!(
            "[Unit]\n{}\n\n[Service]\n{}\n\n[Install]\nWantedBy={wanted}\n",
            ordered.chain([limited]).collect::<Vec<_>>().join("\n"),
            service.into_iter().flatten().collect::<Vec<_>>().join("\n")
        ),
        environment: format!("{}\n", variables(daemon, "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin").map(|(key, value)| format!("{key}={}", quoted(value))).collect::<Vec<_>>().join("\n")),
    }
}

/// The status of a job from what `launchctl list <label>` printed and its exit (decision 233): exit 113 is unloaded, a `PID` is running, and a
/// `LastExitStatus` is a wait status of an exit code or a signal.
pub fn status(label: &str, exit: i32, output: &str) -> Result<Status, ParseStatusError> {
    // A key of the job's own dictionary sits one tab in, and a key of a nested dictionary two or more.
    let value = |key: &str| output.lines().find_map(|line| line.strip_prefix('\t')?.strip_prefix(key)?.strip_prefix(" = ")?.strip_suffix(';'));
    match (exit, value(r#""PID""#).map(str::parse::<NonZero<u32>>), value(r#""LastExitStatus""#).map(str::parse::<u16>)) {
        (113, _, _) => Ok(Status::Unloaded),
        (0, Some(Ok(pid)), _) => Ok(Status::Running { pid }),
        (0, None, Some(Ok(wait))) => {
            let [low, code] = wait.to_le_bytes();
            Ok(NonZero::new(low & 0x7F).map_or(Status::Exited { code }, |signal| Status::Signalled { signal }))
        }
        (0, Some(Err(ParseIntError { .. })), _) | (0, None, Some(Err(ParseIntError { .. })) | None) | (i32::MIN..=-1 | 1..=112 | 114..=i32::MAX, _, _) =>
            Err(ParseStatusError { command: format!("launchctl list {label}"), exit, output: output.to_owned() }),
    }
}

/// The status of a unit from what `systemctl show` printed of `MainPID`, `ExecMainCode`, and `ExecMainStatus`, and its exit (decision 421).
///
/// A main process is running, code 0 with none is not loaded, code 1 an exit of `ExecMainStatus`, codes 2 and 3 a signal of it, and any other
/// code, exit, or output fails the reading.
pub fn unit_status(unit: &str, exit: i32, output: &str) -> Result<Status, ParseStatusError> {
    let value = |key: &str| output.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix('='));
    let failed = || ParseStatusError { command: format!("systemctl show {unit}"), exit, output: output.to_owned() };
    match (exit, value("MainPID").map(str::parse::<u32>), value("ExecMainCode").map(str::parse::<u8>), value("ExecMainStatus").map(str::parse::<u8>)) {
        (0, Some(Ok(pid)), Some(Ok(code)), Some(Ok(status))) => match (NonZero::new(pid), code) {
            (Some(pid), _) => Ok(Status::Running { pid }),
            (None, 0) => Ok(Status::Unloaded),
            (None, 1) => Ok(Status::Exited { code: status }),
            (None, 2 | 3) => NonZero::new(status).map(|signal| Status::Signalled { signal }).ok_or_else(failed),
            (None, 4..=u8::MAX) => Err(failed()),
        },
        (i32::MIN..=-1 | 1..=i32::MAX, _, _, _)
        | (0, None | Some(Err(ParseIntError { .. })), _, _)
        | (0, _, None | Some(Err(ParseIntError { .. })), _)
        | (0, _, _, None | Some(Err(ParseIntError { .. }))) => Err(failed()),
    }
}

/// The plan of the daemons of `environment` of `backend` on a host: one change per daemon's name, in byte order of names.
///
/// Each wanted daemon comes beside what its supervisor reads and the status of its job, `held` holds each file the driver read with its bytes, and
/// `loaded` each name the supervisor lists as loaded (decision 431). A daemon's bytes differ where a file its supervisor reads is absent from
/// `held` or holds other bytes, and its job is loaded where its status is any but `Unloaded`: a loaded job whose bytes differ is reloaded, an
/// unloaded one loaded, and a manual one written and left unloaded (decisions 233, 235, and 405). A name under `zirbana.<backend>.<environment>.`
/// that a held file or `loaded` carries and no daemon wants is removed, a file carrying the first dot-free word after that prefix, where it is a
/// `Name` (decision 240), and a held file of a wanted name at a path its files lack is removed before its change (decision 430).
#[must_use]
pub fn planned(backend: &Name, environment: &Name, home: &Path, wanted: &[(Daemon<Keep, Scope>, Rendered, Status)], held: &BTreeMap<PathBuf, Vec<u8>>, loaded: &BTreeSet<String>) -> Vec<Change> {
    let prefix = prefixed(backend, environment);
    // A word after the prefix that is no name carries no daemon's name (decision 240), and a name refuses nothing else.
    let under = |word: &str| match Name::try_new(word) {
        Ok(name) => Some(format!("{prefix}{name}")),
        Err(Refusal::Value { rule: _, found: _ } | Refusal::Duplicate { .. } | Refusal::Unresolved { .. } | Refusal::Unhonored { .. } | Refusal::Cycle { .. }) => None,
    };
    let listed = loaded.iter().filter_map(|name| Some((under(name.strip_prefix(&prefix)?)?, None)));
    let carrying = held.keys().filter_map(|path| Some((under(path.file_name()?.to_str()?.strip_prefix(&prefix)?.split_once('.')?.0)?, Some(path.clone()))));
    let mut carried = listed.chain(carrying).fold(BTreeMap::<String, BTreeSet<PathBuf>>::new(), |mut carried, (name, path)| {
        carried.entry(name).or_default().extend(path);
        carried
    });
    let mut plan = wanted
        .iter()
        .map(|(daemon, rendered, status)| {
            let name = named(backend, environment, &daemon.id.name);
            // Every file the daemon's supervisor reads: its property list, or its unit beside its environment file (decision 239).
            let files = match rendered {
                Rendered::Launchd(bytes) => BTreeMap::from([(folder(Os::Macos, daemon.scope, home).join(format!("{name}.plist")), bytes.clone())]),
                Rendered::Systemd(Unit { service, environment: variables }) => BTreeMap::from([
                    (folder(Os::Linux, daemon.scope, home).join(format!("{name}.service")), service.clone().into_bytes()),
                    (kept(daemon.scope, home, Own::Environment { name: &name }), variables.clone().into_bytes()),
                ]),
            };
            let differ = files.iter().any(|(path, bytes)| held.get(path) != Some(bytes));
            let strays = carried.remove(&name).unwrap_or_default().into_iter().filter(|path| !files.contains_key(path)).collect::<BTreeSet<_>>();
            let change = match (*status == Status::Unloaded, differ, daemon.keep.start == Start::Manual) {
                (false, true, _) => Change::Reload { name: name.clone(), files },
                (true, _, false) => Change::Load { name: name.clone(), files },
                (true, true, true) => Change::Write { name: name.clone(), files },
                (false, false, _) | (true, false, true) => Change::Unchanged { name: name.clone() },
            };
            (name.clone(), [(!strays.is_empty()).then_some(Change::Remove { name, files: strays }), Some(change)])
        })
        .collect::<BTreeMap<_, _>>();
    plan.extend(carried.into_iter().map(|(name, strays)| (name.clone(), [Some(Change::Remove { name, files: strays }), None])));
    plan.into_values().flatten().flatten().collect()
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
        Own::Upload { name, file } => folder.join(format!("daemons/{name}/{file}")),
        Own::Engine { version } => folder.join(format!("engine/{version}/zirbana")),
        Own::Deadline { name } => folder.join(format!("deadlines/{name}")),
        Own::Session { version } => folder.join(format!("session/{version}.sock")),
    }
}

/// Every file of the `tend` timer of a host under a scope, by path, with its bytes (section 08.5, decisions 250 and 251).
///
/// Each runs the engine's own copy of `version` with `tend` (decision 241) every 15 minutes: on a Mac the job `zirbana.tend` at those minutes of
/// each hour, loading in each domain of its scope as a daemon's property list does, and on Linux the timer `zirbana.tend.timer`, which catches up
/// a run missed while the host was off, and the service `zirbana.tend.service` it starts, which runs once per start.
pub fn timer(os: Os, scope: Scope, home: &Path, version: &str) -> io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    const NAME: &str = "zirbana.tend";
    let (folder, copy) = (folder(os, scope, home), kept(scope, home, Own::Engine { version }));
    Ok(match os {
        Os::Macos => {
            let program = copy.display().to_string();
            let minutes = (0..60).step_by(MINUTES.into()).map(|minute| Value::Dict(BTreeMap::from([("Minute", Value::Integer(minute))])));
            let job = BTreeMap::from([
                ("Label", Value::String(NAME)),
                ("LimitLoadToSessionType", sessions(scope)),
                ("ProgramArguments", Value::Array(vec![Value::String(&program), Value::String("tend")])),
                ("StartCalendarInterval", Value::Array(minutes.collect())),
            ]);
            BTreeMap::from([(folder.join(format!("{NAME}.plist")), plist(job)?)])
        }
        Os::Linux => BTreeMap::from([
            (folder.join(format!("{NAME}.timer")), format!("[Timer]\nOnCalendar=*:0/{MINUTES}\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n").into_bytes()),
            (folder.join(format!("{NAME}.service")), format!("[Service]\nType=oneshot\nExecStart={} tend\n", quoted(&copy.display().to_string()).replace('%', "%%")).into_bytes()),
        ]),
    })
}

/// A deadline renewed at an instant: now plus the stated time, where that moves it later by more than 5% of the time, and none otherwise
/// (decision 227).
///
/// A move in whole nanoseconds exceeds 5% of the time exactly when it exceeds the time divided by 20 and rounded down.
pub fn renewed(deadline: Timestamp, now: Timestamp, time: Duration) -> Result<Option<Timestamp>, jiff::Error> {
    let later = now.checked_add(*time.as_ref())?;
    Ok((later.duration_since(deadline) > *time.as_ref() / 20).then_some(later))
}

/// The record a sweep writes for an expiring container that traffic renews, or none where it writes nothing (decision 228).
///
/// It reads the container's deadline file where one is held, the `deadline` of its label, the time of its `zirbana.time` label, and a one-shot
/// `stats`. With no file it records that deadline and the bytes received, summed over the container's networks. With a file it records the file's
/// deadline beside a count below the file's, a new baseline, renews by `renewed` past 16 KiB above the file's count, and writes nothing otherwise.
/// A container with no network in its `stats` is never renewed by traffic, and a first sweep of one records nothing, as a container with no time
/// label renews by nothing.
pub fn renewal(record: Option<&Record>, deadline: Timestamp, container: &ContainerSummary, stats: &ContainerStatsResponse, now: Timestamp) -> Result<Option<Record>, RenewalError> {
    let networks = stats.networks.iter().flatten().map(|(_, network)| network.rx_bytes.unwrap_or_default());
    let Some(received) = networks.reduce(u64::saturating_add) else { return Ok(None) };
    Ok(match (record, container.labels.as_ref().and_then(|labels| labels.get(TIME))) {
        (None, _) => Some(Record { deadline, received }),
        (Some(held), _) if received < held.received => Some(Record { deadline: held.deadline, received }),
        (Some(held), _) if received - held.received <= 16 * 1024 => None,
        (Some(held), Some(time)) => renewed(held.deadline, now, Duration::try_from(time.parse::<Span>()?)?)?.map(|renewed| Record { deadline: renewed, received }),
        (Some(_), None) => None,
    })
}

/// The prefix of each daemon's name of an environment of a backend, `zirbana.<backend>.<environment>.` (section 08.4).
#[must_use]
pub fn prefixed(backend: &Name, environment: &Name) -> String { format!("zirbana.{backend}.{environment}.") }

/// A daemon's name, `zirbana.<backend>.<environment>.<name>`, as launchd label and unit name (section 08.4).
fn named(backend: &Name, environment: &Name, name: &Name) -> String { format!("{}{name}", prefixed(backend, environment)) }

/// A daemon's name, the log both its outputs go to (decision 236), and the folder it runs in: its own, or the engine's folder for its scope
/// (decision 391).
fn placed(backend: &Name, environment: &Name, daemon: &Daemon<Keep, Scope>, home: &Path) -> [String; 3] {
    let name = named(backend, environment, &daemon.id.name);
    let log = kept(daemon.scope, home, Own::Log { name: &name }).display().to_string();
    [name, log, daemon.cwd.clone().unwrap_or_else(|| kept(daemon.scope, home, Own::Folder).display().to_string())]
}

/// One value of a property list.
enum Value<'job> {
    String(&'job str),
    Integer(i64),
    Bool(bool),
    Array(Vec<Self>),
    Dict(BTreeMap<&'job str, Self>),
}

/// A property list of one job's keys, as `plutil -convert xml1` writes it: the XML declaration, Apple's doctype, and tab indentation, the root
/// dictionary at the margin (decision 230).
fn plist(job: BTreeMap<&str, Value<'_>>) -> io::Result<Vec<u8>> {
    fn written<W>(writer: &mut Writer<W>, value: &Value<'_>) -> io::Result<()>
    where W: io::Write {
        // `plutil` writes `&`, `<`, and `>` as entities and every other character as it is, where quick-xml's `partial_escape` writes `\r` as `&#13;`.
        let text = |text: &str| BytesText::from_escaped(text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"));
        match value {
            Value::String(string) => writer.create_element("string").write_text_content(text(string))?,
            Value::Integer(integer) => writer.create_element("integer").write_text_content(BytesText::from_escaped(integer.to_string()))?,
            Value::Bool(flag) => writer.create_element(flag.to_string()).write_empty()?,
            Value::Array(items) => writer.create_element("array").write_inner_content(|writer| items.iter().try_for_each(|item| written(writer, item)))?,
            Value::Dict(entries) => writer.create_element("dict").write_inner_content(|writer| {
                entries.iter().try_for_each(|(key, entry)| {
                    writer.create_element("key").write_text_content(text(key))?;
                    written(writer, entry)
                })
            })?,
        };
        Ok(())
    }
    let mut header = Writer::new_with_indent(Vec::new(), b'\t', 1);
    header.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;
    header.write_event(Event::DocType(BytesText::from_escaped(r#"plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd""#)))?;
    header.write_event(Event::Start(BytesStart::new("plist").with_attributes([("version", "1.0")])))?;
    // `plutil` writes the root dictionary at the margin under `plist`, so a second writer starts its indentation afresh.
    let mut writer = Writer::new_with_indent(header.into_inner(), b'\t', 1);
    writer.write_indent()?;
    written(&mut writer, &Value::Dict(job))?;
    writer.write_event(Event::End(BytesEnd::new("plist")))?;
    writer.write_indent()?;
    Ok(writer.into_inner())
}

/// The session types of a scope's launchd domains: `Aqua` and `Background` for a user's `gui/<uid>` and `user/<uid>`, and `System` for the system,
/// since launchd refuses a job whose list names another domain's session.
fn sessions(scope: Scope) -> Value<'static> {
    let types = match scope {
        Scope::User => ["Aqua", "Background"].as_slice(),
        Scope::System => ["System"].as_slice(),
    };
    Value::Array(types.iter().copied().map(Value::String).collect())
}

/// Text of a unit bare where it holds `A-Z a-z 0-9 _ . / : @ + , = -` alone, else in double quotes with `\` and `"` escaped (decision 384).
fn quoted(text: &str) -> String {
    if text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_./:@+,=-".contains(&byte)) { text.to_owned() } else { format!(r#""{}""#, text.replace('\\', r"\\").replace('"', r#"\""#)) }
}

/// A daemon's variables by name, with the supervisor's `PATH` where it states none (decision 232).
fn variables<'daemon>(daemon: &'daemon Daemon<Keep, Scope>, path: &'daemon str) -> impl Iterator<Item = (&'daemon str, &'daemon str)> {
    iter::once(("PATH", path)).chain(daemon.env.iter().map(|(key, value)| (key.as_str(), value.as_str()))).collect::<BTreeMap<_, _>>().into_iter()
}
