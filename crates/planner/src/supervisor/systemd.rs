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

const SECTION: &str = "X-Zirbana";
const KEY: &str = "LogsMaxSize";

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

pub(super) fn environment(daemon: &Daemon<Keep, Scope>) -> String {
    let variables = iter::once(("PATH", path(Os::Linux))).chain(daemon.env.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    let variables = variables.collect::<BTreeMap<_, _>>();
    variables.into_iter().fold(String::new(), |mut file, (key, value)| {
        file.extend([key, "=", &quoted(value), "\n"]);
        file
    })
}

pub(super) fn link(os: Os, scope: Scope, home: &Path, name: &str) -> Option<PathBuf> {
    match os {
        Os::Linux => Some(folder(os, scope, home).join(format!("{}.wants/{name}.service", target(scope)))),
        Os::Macos => None,
    }
}

pub(super) fn timer(program: &str, swept: &[String]) -> [(&'static str, String); 2] {
    let line = iter::once(word(program, false)).chain(["tend".to_owned()]).chain(swept.iter().map(|argument| word(argument, true))).format(" ");
    [
        ("timer", format!("[Timer]\nOnCalendar=*:0/{MINUTES}\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n")),
        ("service", format!("[Service]\nType=oneshot\nExecStart={line}\nNice=1\nIOSchedulingClass=idle\n")),
    ]
}

pub(super) fn names(text: &str, program: &str) -> bool { text.contains(&word(program, false)) }

const fn target(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    }
}

fn word(text: &str, argument: bool) -> String {
    let quoted = if text.is_empty() { r#""""#.to_owned() } else { quoted(text).replace('\n', r"\n").replace('\r', r"\r").replace('%', "%%") };
    if argument { quoted.replace('$', "$$") } else { quoted }
}

fn quoted(text: &str) -> String {
    if text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_./:@+,=-".contains(&byte)) { text.to_owned() } else { format!(r#""{}""#, text.replace('\\', r"\\").replace('"', r#"\""#)) }
}
