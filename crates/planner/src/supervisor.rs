//! Each daemon of `local` under the supervisor of its host, and the files and lifetimes the engine keeps on a host.
//!
//! The bytes of a daemon's launchd property list and the text of its systemd unit, which a driver compares with what it reads on disk (decision 235),
//! the status `launchctl list` printed, where the engine keeps each of its own files, and the arithmetic of an expiring container's deadline.

use core::iter;
use core::num::{NonZero, ParseIntError};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use quick_xml::escape::partial_escape;
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::writer::Writer;
use zirbana_document::{Daemon, Limits, Scope};
use zirbana_resolver::Keep;
use zirbana_types::{Attempts, Duration, Name, Ready, Restart, Signal, Size, Stop};

/// A daemon's service unit, and the environment file it names.
#[derive(Debug)]
pub struct Unit {
    pub service: String,
    pub environment: String,
}

/// What `launchctl list <label>` printed of a job (decision 233).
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

/// A reading of `launchctl list` that states no status: an exit other than 0 and 113, or output with neither key (decision 233).
#[derive(Debug, thiserror::Error)]
#[error("`launchctl list {label}` exited {exit} with no status of its job: {output}")]
pub struct Unread {
    label: String,
    exit: i32,
    output: String,
}

/// One of the engine's own files in its folder on a host, each `name` a daemon's or a container's, `zirbana.<backend>.<environment>.<name>`.
#[derive(Debug, Clone, Copy)]
pub enum Own<'name> {
    /// The folder itself.
    Folder,
    /// A daemon's output.
    Log { name: &'name str },
    /// A daemon's uploaded binary, under its file's base name.
    Upload { name: &'name str, file: &'name str },
    /// A daemon's variables, as systemd reads them.
    Environment { name: &'name str },
    /// The engine's own copy of one release.
    Engine { version: &'name str },
    /// A container's renewed deadline.
    Deadline { name: &'name str },
}

/// The property list of a daemon, as `plutil -convert xml1` writes it: the XML declaration, Apple's doctype, tab indentation, and each dictionary
/// in byte order of its keys (decision 230).
///
/// Where the daemon states none it holds the `PATH` of decision 232, the engine's folder as its folder, and no user (decision 391), and `command`
/// is written as given.
pub fn property_list(backend: &Name, environment: &Name, daemon: &Daemon<Keep>, home: &Path) -> io::Result<Vec<u8>> {
    /// One value of a property list.
    enum Value<'key> {
        String(String),
        Integer(i64),
        Bool(bool),
        Array(Vec<Self>),
        Dict(BTreeMap<&'key str, Self>),
    }
    fn written<W>(writer: &mut Writer<W>, value: &Value<'_>) -> io::Result<()>
    where W: io::Write {
        // `plutil` writes `&`, `<`, and `>` as entities and both quotes as they are.
        let text = |text: &str| BytesText::from_escaped(partial_escape(text).into_owned());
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
    let Daemon {
        id,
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
    } = daemon;
    let name = named(backend, environment, &id.name);
    let log = kept(*scope, home, Own::Log { name: &name }).display().to_string();
    let files = || files.map(|files| Value::Dict(BTreeMap::from([("NumberOfFiles", Value::Integer(NonZero::<i64>::from(files).get()))])));
    let job = [
        ("EnvironmentVariables", Some(Value::Dict(variables(daemon, "/usr/bin:/bin:/usr/sbin:/sbin").map(|(key, value)| (key, Value::String(value.to_owned()))).collect()))),
        ("ExitTimeOut", Some(Value::Integer(seconds(*within)))),
        ("HardResourceLimits", files()),
        (
            "KeepAlive",
            match restart {
                Restart::Never => None,
                Restart::OnFailure => Some(Value::Dict(BTreeMap::from([("SuccessfulExit", Value::Bool(false))]))),
                Restart::Always => Some(Value::Bool(true)),
            },
        ),
        ("Label", Some(Value::String(name))),
        ("ProgramArguments", Some(Value::Array(command.iter().cloned().map(Value::String).collect()))),
        ("RunAtLoad", Some(Value::Bool(true))),
        ("SoftResourceLimits", files()),
        ("StandardErrorPath", Some(Value::String(log.clone()))),
        ("StandardOutPath", Some(Value::String(log))),
        ("UserName", user.clone().map(Value::String)),
        ("WorkingDirectory", Some(Value::String(folder(daemon, home)))),
    ];
    let mut header = Writer::new_with_indent(Vec::new(), b'\t', 1);
    header.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;
    header.write_event(Event::DocType(BytesText::from_escaped(r#"plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd""#)))?;
    header.write_event(Event::Start(BytesStart::new("plist").with_attributes([("version", "1.0")])))?;
    // `plutil` writes the root dictionary at the margin under `plist`, so a second writer starts its indentation afresh.
    let mut writer = Writer::new_with_indent(header.into_inner(), b'\t', 1);
    writer.write_indent()?;
    written(&mut writer, &Value::Dict(job.into_iter().filter_map(|(key, value)| Some((key, value?))).collect()))?;
    writer.write_event(Event::End(BytesEnd::new("plist")))?;
    writer.write_indent()?;
    Ok(writer.into_inner())
}

/// The unit of a daemon and its environment file.
///
/// Each time is in whole seconds, each size in bytes, a signal is `SIG` and its name, and each daemon it starts after is its unit's name (decision
/// 382), with the backoff of section 08.2 and the quoting of decision 384.
///
/// Where the daemon states none it holds the `PATH` of decision 232, the engine's folder as its folder, and no user (decision 391), and `command`
/// is written as given.
#[must_use]
pub fn unit(backend: &Name, environment: &Name, daemon: &Daemon<Keep>, home: &Path) -> Unit {
    let Daemon {
        id,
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
    } = daemon;
    let name = named(backend, environment, &id.name);
    let log = kept(*scope, home, Own::Log { name: &name }).display().to_string();
    let ordered = after.iter().map(|before| named(backend, environment, &before.name)).flat_map(|before| [format!("After={before}.service"), format!("Wants={before}.service")]);
    let limited = match attempts {
        Attempts::Unlimited => vec!["StartLimitIntervalSec=0".to_owned()],
        Attempts::Count(count) => vec![format!("StartLimitBurst={count}"), "StartLimitIntervalSec=infinity".to_owned()],
    };
    // Text bare where it holds `A-Z a-z 0-9 _ . / : @ + , = -` alone, else in double quotes with `\` and `"` escaped (decision 384).
    let quoted = |text: &str| {
        if text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_./:@+,=-".contains(&byte)) { text.to_owned() } else { format!(r#""{}""#, text.replace('\\', r"\\").replace('"', r#"\""#)) }
    };
    // Every argument doubles `$` and `%`, which systemd expands in a command line alone, and an empty one is quoted, else it would be none.
    let arguments = command.iter().map(|argument| if argument.is_empty() { r#""""#.to_owned() } else { quoted(argument).replace('$', "$$").replace('%', "%%") });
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
        Some(format!("WorkingDirectory={}", folder(daemon, home))),
        user.as_ref().map(|user| format!("User={user}")),
        memory.map(|Size(bytes)| format!("MemoryMax={bytes}")),
        cpus.map(|cpus| format!("CPUQuota={}%", u32::from(cpus.get()) * 100)),
        files.map(|files| format!("LimitNOFILE={files}")),
        Some(format!("StandardOutput=append:{log}")),
        Some(format!("StandardError=append:{log}")),
        Some(format!(
            "Restart={}",
            match restart {
                Restart::Never => "no",
                Restart::OnFailure => "on-failure",
                Restart::Always => "always",
            }
        )),
        Some("RestartSec=100ms\nRestartSteps=10\nRestartMaxDelaySec=1min".to_owned()),
        // `Signal` prints no word of its own.
        signal.map(|signal| {
            format!(
                "KillSignal=SIG{}",
                match signal {
                    Signal::Hup => "HUP",
                    Signal::Int => "INT",
                    Signal::Quit => "QUIT",
                    Signal::Kill => "KILL",
                    Signal::Usr1 => "USR1",
                    Signal::Usr2 => "USR2",
                    Signal::Term => "TERM",
                    Signal::Winch => "WINCH",
                }
            )
        }),
        Some(format!("TimeoutStopSec={}", seconds(*within))),
    ];
    let wanted = match scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    };
    Unit {
        service: format!(
            "[Unit]\n{}\n\n[Service]\n{}\n\n[Install]\nWantedBy={wanted}\n",
            ordered.chain(limited).collect::<Vec<_>>().join("\n"),
            service.into_iter().flatten().collect::<Vec<_>>().join("\n")
        ),
        environment: format!("{}\n", variables(daemon, "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin").map(|(key, value)| format!("{key}={}", quoted(value))).collect::<Vec<_>>().join("\n")),
    }
}

/// The status of a job from what `launchctl list <label>` printed and its exit (decision 233): exit 113 is unloaded, a `PID` is running, and a
/// `LastExitStatus` is a wait status of an exit code or a signal.
pub fn status(label: &str, exit: i32, output: &str) -> Result<Status, Unread> {
    // A key of the job's own dictionary sits one tab in, so a key inside an argument is none.
    let value = |key: &str| output.lines().find_map(|line| line.strip_prefix('\t')?.strip_prefix(key)?.strip_prefix(" = ")?.strip_suffix(';'));
    match (exit, value(r#""PID""#).map(str::parse::<NonZero<u32>>), value(r#""LastExitStatus""#).map(str::parse::<u16>)) {
        (113, _, _) => Ok(Status::Unloaded),
        (0, Some(Ok(pid)), _) => Ok(Status::Running { pid }),
        (0, None, Some(Ok(wait))) => {
            let [low, code] = wait.to_le_bytes();
            Ok(NonZero::new(low & 0x7F).map_or(Status::Exited { code }, |signal| Status::Signalled { signal }))
        }
        (0, Some(Err(ParseIntError { .. })), _) | (0, None, Some(Err(ParseIntError { .. })) | None) | (i32::MIN..=-1 | 1..=112 | 114..=i32::MAX, _, _) =>
            Err(Unread { label: label.to_owned(), exit, output: output.to_owned() }),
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
        Own::Upload { name, file } => folder.join(format!("daemons/{name}/{file}")),
        Own::Environment { name } => folder.join(format!("daemons/{name}.env")),
        Own::Engine { version } => folder.join(format!("engine/{version}/zirbana")),
        Own::Deadline { name } => folder.join(format!("deadlines/{name}")),
    }
}

/// The first deadline of a thing created at an instant, its stated time later in UTC (decision 226).
pub fn deadline(created: Timestamp, time: Duration) -> Result<Timestamp, jiff::Error> { created.checked_add(*time.as_ref()) }

/// A deadline renewed at an instant: now plus the stated time, where that moves it later by more than 5% of the time, and none otherwise
/// (decision 227).
pub fn renewed(deadline: Timestamp, now: Timestamp, time: Duration) -> Result<Option<Timestamp>, jiff::Error> {
    let later = now.checked_add(*time.as_ref())?;
    Ok((later.duration_since(deadline).as_nanos() * 20 > time.as_ref().as_nanos()).then_some(later))
}

/// Whether an instant is past a deadline, the deadline itself being no past (decision 252).
#[must_use]
pub fn expired(deadline: Timestamp, now: Timestamp) -> bool { now > deadline }

/// A daemon's name, `zirbana.<backend>.<environment>.<name>`, as launchd label and unit name (section 08.4).
fn named(backend: &Name, environment: &Name, name: &Name) -> String { format!("zirbana.{backend}.{environment}.{name}") }

/// The folder a daemon runs in: its own, or the engine's folder for its scope (decision 391).
fn folder(daemon: &Daemon<Keep>, home: &Path) -> String { daemon.cwd.clone().unwrap_or_else(|| kept(daemon.scope, home, Own::Folder).display().to_string()) }

/// A daemon's variables by name, with the supervisor's `PATH` where it states none (decision 232).
fn variables<'daemon>(daemon: &'daemon Daemon<Keep>, path: &'daemon str) -> impl Iterator<Item = (&'daemon str, &'daemon str)> {
    iter::once(("PATH", path)).chain(daemon.env.iter().map(|(key, value)| (key.as_str(), value.as_str()))).collect::<BTreeMap<_, _>>().into_iter()
}

/// A time in whole seconds, rounded up (decision 220).
fn seconds(time: Duration) -> i64 { time.as_ref().as_secs().saturating_add(i64::from(time.as_ref().subsec_nanos() > 0)) }
