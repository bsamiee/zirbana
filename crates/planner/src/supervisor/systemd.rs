//! The unit and environment file systemd reads of a daemon, and the link its `[Install]` section makes.

use core::iter;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use itertools::Itertools as _;
use zirbana_document::{CommandLine, Daemon, Limits, Logs, Scope};
use zirbana_resolver::Keep;
use zirbana_types::{Attempts, Os, Ready, Restart, Size, Start, Stop};

use super::{folder, path};
use crate::tend::MINUTES;

/// The unit of a daemon running `program`, after the daemons `after` names, reading `environment`, its output to `log`, and run in `cwd`.
///
/// Each time is in whole seconds, each size in bytes, a signal is `SIG` and its name, and each daemon it starts after is its unit's name (decision
/// 382), with the backoff of section 08.2 and the quoting of decision 384 in `ExecStart=`. A path or a user is written with `%` doubled, since
/// systemd expands specifiers in each, and one holding a line break or a carriage return, which ends a line of a unit, fails. `'notify'` waits
/// the 60 seconds of section 08.2 row 04 for its notice, a `'manual'` unit has no `[Install]` section, so no `enable` links it (section 08.2
/// row 01), and its last section holds the limit its log rotates past (decision 485).
pub(super) fn unit(program: &str, daemon: &Daemon<Keep, Scope>, after: impl Iterator<Item = String>, environment: &str, log: &str, cwd: &str) -> io::Result<String> {
    let Daemon {
        id: _,
        command: CommandLine { program: _, arguments },
        binary: _,
        scope,
        env: _,
        cwd: _,
        user,
        limits: Limits { memory, cpus, files },
        after: _,
        logs: Logs { max_size: Size(limit) },
        keep: Keep { start, restart, attempts, ready, stop: Stop { signal, within } },
        on: (),
    } = daemon;
    let ordered = after.flat_map(|before| [format!("After={before}.service"), format!("Wants={before}.service")]);
    let limited = match attempts {
        Attempts::Unlimited => "StartLimitIntervalSec=0".to_owned(),
        Attempts::Count(count) => format!("StartLimitBurst={count}\nStartLimitIntervalSec=infinity"),
    };
    // A path or a user is read whole, so `%` is doubled and a line break, which would end the line, fails.
    let raw = |text: &str| if text.contains(['\n', '\r']) { Err(io::Error::new(io::ErrorKind::InvalidInput, "a line break ends a line of a unit")) } else { Ok(text.replace('%', "%%")) };
    let line = iter::once(word(program, false)).chain(arguments.iter().map(|argument| word(argument, true)));
    let service = [
        Some(
            match ready {
                Some(Ready::Notify) => "Type=notify\nTimeoutStartSec=60",
                Some(Ready::Http(_) | Ready::Tcp(_) | Ready::Exec(_)) | None => "Type=exec",
            }
            .to_owned(),
        ),
        Some(format!("ExecStart={}", line.format(" "))),
        Some(format!("EnvironmentFile={}", raw(environment)?)),
        Some(format!("WorkingDirectory={}", raw(cwd)?)),
        user.as_deref().map(raw).transpose()?.map(|user| format!("User={user}")),
        memory.map(|Size(bytes)| format!("MemoryMax={bytes}")),
        cpus.map(|cpus| format!("CPUQuota={}%", u32::from(cpus.get()) * 100)),
        files.map(|files| format!("LimitNOFILE={files}")),
        Some(format!("StandardOutput=append:{0}\nStandardError=append:{0}", raw(log)?)),
        // systemd's word for no restart is `no`, and its other two are the words `Restart` prints.
        Some(match restart {
            Restart::Never => "Restart=no".to_owned(),
            Restart::OnFailure | Restart::Always => format!("Restart={restart}"),
        }),
        Some("RestartSec=100ms\nRestartSteps=10\nRestartMaxDelaySec=1min".to_owned()),
        signal.map(|signal| format!("KillSignal=SIG{signal}")),
        Some(format!("TimeoutStopSec={}", within.seconds())),
    ];
    let installed = match start {
        Start::Manual => String::new(),
        Start::Boot | Start::Login => format!("\n[Install]\nWantedBy={}\n", target(*scope)),
    };
    let (unit, service) = (ordered.chain([limited]).format("\n"), service.into_iter().flatten().format("\n"));
    Ok(format!("[Unit]\n{unit}\n\n[Service]\n{service}\n{installed}\n[{SECTION}]\n{KEY}={limit}\n"))
}

/// The section of a unit, which systemd ignores whole as its name opens with `X-`, and its key that holds the size in bytes the log rotates past
/// (decision 485, systemd v262.2 `man/systemd.unit.xml:137-141`).
const SECTION: &str = "X-Zirbana";
const KEY: &str = "LogsMaxSize";

/// The size a unit's section of the limit holds under its key, none where it holds no count above zero there.
///
/// systemd reads a section its unit names twice as one, and the last assignment of a key as its value, so the key's last line under any header
/// of the section decides.
#[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 485: a file whose limit reads as no count above zero states none, and its log stays unrotated"))]
pub(super) fn limit(text: &str) -> Option<Size> {
    let lines = text.lines().map(str::trim).scan(false, |within, line| match line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
        Some(section) => {
            *within = section == SECTION;
            Some(None)
        }
        None => Some(within.then_some(line)),
    });
    lines.flatten().filter_map(|line| line.split_once('=').filter(|(key, _)| key.trim() == KEY)).last()?.1.trim().parse().ok().map(Size)
}

/// The environment file of a daemon: each variable with the `PATH` of decision 232 where it states none, in byte order of names, a value bare
/// where it holds `A-Z a-z 0-9 _ . / : @ + , = -` alone and else in double quotes with `\` and `"` escaped, a line break and a carriage return
/// written as they are, which systemd keeps inside double quotes (decision 384).
pub(super) fn environment(daemon: &Daemon<Keep, Scope>) -> String {
    let variables = iter::once(("PATH", path(Os::Linux))).chain(daemon.env.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    let variables = variables.collect::<BTreeMap<_, _>>();
    variables.into_iter().fold(String::new(), |mut file, (key, value)| {
        file.extend([key, "=", &quoted(value), "\n"]);
        file
    })
}

/// The link `enable` makes of a daemon's unit under the target its `[Install]` section names, on Linux alone.
pub(super) fn link(os: Os, scope: Scope, home: &Path, name: &str) -> Option<PathBuf> {
    match os {
        Os::Linux => Some(folder(os, scope, home).join(format!("{}.wants/{name}.service", target(scope)))),
        Os::Macos => None,
    }
}

/// The two files of the `tend` timer by extension: the timer, every 15 minutes and catching up a run missed while the host was off (decision
/// 250), and the service it starts, running `program` with `tend` and the arguments naming what it sweeps once per start at `Nice=1` in the
/// idle I/O class.
pub(super) fn timer(program: &str, swept: &[String]) -> [(&'static str, String); 2] {
    let line = iter::once(word(program, false)).chain(["tend".to_owned()]).chain(swept.iter().map(|argument| word(argument, true))).format(" ");
    [
        ("timer", format!("[Timer]\nOnCalendar=*:0/{MINUTES}\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n")),
        ("service", format!("[Service]\nType=oneshot\nExecStart={line}\nNice=1\nIOSchedulingClass=idle\n")),
    ]
}

/// Whether a unit's text names `program` as the first word of its `ExecStart=`, as [`word`] writes it.
pub(super) fn names(text: &str, program: &str) -> bool { text.contains(&word(program, false)) }

/// The target a unit of a scope is wanted by: `default.target` of a user's manager, and `multi-user.target` of the system's.
const fn target(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    }
}

/// One word of `ExecStart=` (decision 384): an empty one as `""`, else quoted, a line break and a carriage return as `\n` and `\r`, `%` doubled,
/// since systemd expands specifiers in every word, and `$` doubled in an argument, since systemd expands variables in each word after the program.
fn word(text: &str, argument: bool) -> String {
    let quoted = if text.is_empty() { r#""""#.to_owned() } else { quoted(text).replace('\n', r"\n").replace('\r', r"\r").replace('%', "%%") };
    if argument { quoted.replace('$', "$$") } else { quoted }
}

/// Text bare where it holds `A-Z a-z 0-9 _ . / : @ + , = -` alone, else in double quotes with `\` and `"` escaped (decision 384).
fn quoted(text: &str) -> String {
    if text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_./:@+,=-".contains(&byte)) { text.to_owned() } else { format!(r#""{}""#, text.replace('\\', r"\\").replace('"', r#"\""#)) }
}
