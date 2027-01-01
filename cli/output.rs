use core::fmt::{self, Display};
use std::collections::btree_map::{BTreeMap, Entry};
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::sync::{Arc, nonpoison::Mutex};

use jiff::Timestamp;
use serde::Serialize;
use tracing_subscriber::filter::EnvFilter;
use zirbana::reference::Address;
use zirbana_deployment::host::Run;
use zirbana_deployment::host::progress::{Activity, Progress, Session};
use zirbana_deployment::requests::{Kind, Surface};
use zirbana_deployment::{DeploymentError, during};
use zirbana_terminal::process::ignore_closed;
use zirbana_terminal::program::log;
use zirbana_terminal::status_lines::{LineWriter, Status, StatusLines};

use crate::arguments::ProgressFormat;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROGRESS]

#[derive(Debug, Default)]
struct State {
    session: Session,
    writers: BTreeMap<Option<Address>, LineWriter>,
}

#[derive(Debug, Clone, Copy)]
enum Channel {
    Results,
    Notices,
}

#[derive(Debug)]
struct ProgressDisplay {
    lines: StatusLines,
    channel: Channel,
    state: Mutex<State>,
}

impl ProgressDisplay {
    fn show(&self, event: &Progress) -> io::Result<()> {
        let mut state = self.state.lock();
        let State { session, writers } = &mut *state;
        let (program, line) = match event {
            Progress::Output { address, text } => (Some(address), Some(text.clone())),
            event => (None, session.apply(event, Timestamp::now())),
        };
        self.lines.show(session.activities().map(|(subject, Activity { step, transfer, since })| Status { subject, step, amount: transfer, since }));
        let Some(line) = line else { return Ok(()) };
        let writer = match writers.entry(program.cloned()) {
            Entry::Occupied(writer) => writer.into_mut(),
            Entry::Vacant(vacant) => {
                let prefix = program.map_or_default(|address| format!("{address} | "));
                vacant.insert(match self.channel {
                    Channel::Results => self.lines.writer(io::stdout().as_fd(), prefix)?,
                    Channel::Notices => self.lines.writer(io::stderr().as_fd(), prefix)?,
                })
            }
        };
        writeln!(writer, "{line}")
    }
}

// --- [ANSWERS]

pub(crate) struct Printer {
    display: Option<Arc<ProgressDisplay>>,
    is_json: bool,
}

impl Printer {
    pub(crate) fn open(run: Run, kind: Kind, is_json: bool, progress: Option<ProgressFormat>, filter: EnvFilter) -> Result<(Run, Self), DeploymentError> {
        let default = (kind != Kind::Process || io::stderr().is_terminal()).then_some(ProgressFormat::Text);
        let run = match progress.or(default) {
            Some(ProgressFormat::Text) => {
                let lines = StatusLines::open(io::stderr().as_fd())?;
                let writer = lines.writer(io::stderr().as_fd(), "").map_err(during("write standard error"))?;
                log(filter, move || writer.clone());
                let channel = if matches!(kind, Kind::Watch { .. }) && !is_json { Channel::Results } else { Channel::Notices };
                let display = Arc::new(ProgressDisplay { lines, channel, state: Mutex::default() });
                let (shown, paused) = (Arc::clone(&display), Arc::clone(&display));
                let run = run.with_progress(move |event| drop(shown.show(&event))).with_terminal(move || paused.lines.pause());
                return Ok((run, Self { display: Some(display), is_json }));
            }
            Some(ProgressFormat::Json) => run.with_progress(|event| write_event("", &event)),
            Some(ProgressFormat::None) => {
                log(filter, io::stderr);
                run.with_progress(drop)
            }
            None => {
                log(filter, io::stderr);
                run
            }
        };
        Ok((run, Self { display: None, is_json }))
    }
}

impl Surface for Printer {
    fn report(&mut self, report: &(impl Serialize + Display)) -> Result<(), DeploymentError> {
        let _paused = match self.display.as_deref() {
            Some(ProgressDisplay { channel: Channel::Results, .. }) => return Ok(()),
            Some(ProgressDisplay { channel: Channel::Notices, lines, .. }) => Some(lines.pause()?),
            None => None,
        };
        if self.is_json { print_result(format_args!("{}\n", serde_json::to_string(report)?)) } else { print_result(format_args!("{report}")) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn print_result(result: fmt::Arguments<'_>) -> Result<(), DeploymentError> {
    let mut out = io::stdout().lock();
    ignore_closed(out.write_fmt(result).and_then(|()| out.flush())).map_err(during("print the result"))
}

pub(crate) fn write_event(prefix: &str, event: &Progress) { serde_json::to_string(event).into_iter().for_each(|event| drop(writeln!(io::stderr().lock(), "{prefix}{event}"))); }
