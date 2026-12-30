use core::fmt::Display;
use std::collections::btree_map::{BTreeMap, Entry};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::sync::{Arc, nonpoison::Mutex};

use jiff::Timestamp;
use serde::Serialize;
use tracing_subscriber::filter::{EnvFilter, LevelFilter};
use zirbana::reference::Address;
use zirbana_deployment::host::Run;
use zirbana_deployment::host::progress::{Activity, Progress, Session};
use zirbana_deployment::requests::{Kind, Surface};
use zirbana_deployment::{Cancel, DeploymentError};
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::program::log;
use zirbana_terminal::status_lines::{Amount, LineWriter, Status, StatusLines, Unit};

use crate::arguments::{OutputFormat, ProgressFormat};
use crate::errors::CliError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STREAMS]

#[derive(Debug, Clone, Copy)]
pub(crate) enum Channel {
    Results,
    Notices,
}

impl Channel {
    pub(crate) const fn of(kind: Kind, format: OutputFormat) -> Self {
        match (kind, format.json) {
            (Kind::Watch { .. }, false) => Self::Results,
            (Kind::Watch { .. }, true) | (Kind::Single | Kind::List | Kind::Process, _) => Self::Notices,
        }
    }

    fn writer(self, lines: &StatusLines, prefix: &str) -> io::Result<LineWriter> {
        match self {
            Self::Results => lines.writer(io::stdout().as_fd(), prefix),
            Self::Notices => lines.writer(io::stderr().as_fd(), prefix),
        }
    }
}

// --- [PROGRESS]

#[derive(Debug, Default)]
struct State {
    session: Session,
    writers: BTreeMap<Option<Address>, LineWriter>,
}

#[derive(Debug)]
pub(crate) struct ProgressDisplay {
    lines: StatusLines,
    state: Mutex<State>,
}

impl ProgressDisplay {
    fn show(&self, event: &Progress, channel: Channel) -> io::Result<()> {
        let mut state = self.state.lock();
        let State { session, writers } = &mut *state;
        let (program, line) = match event {
            Progress::Output { address, text } => (Some(address), Some(text.clone())),
            event => (None, session.apply(event, Timestamp::now())),
        };
        self.lines.show(session.activities().map(|(subject, Activity { step, transfer, since })| {
            let amount = transfer.map(|transfer| Amount { done: transfer.done_bytes, total: transfer.total_bytes.map(Into::into), unit: Unit::Bytes });
            Status { subject, step, amount, since }
        }));
        let Some(line) = line else { return Ok(()) };
        let writer = match writers.entry(program.cloned()) {
            Entry::Occupied(writer) => writer.into_mut(),
            Entry::Vacant(vacant) => vacant.insert(channel.writer(&self.lines, &program.map_or_default(|address| format!("{address} | ")))?),
        };
        writeln!(writer, "{line}")
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Output {
    Text(Arc<ProgressDisplay>),
    Events,
    Quiet,
}

impl Output {
    pub(crate) fn open(format: ProgressFormat, level: LevelFilter, directives: Option<String>) -> Result<Self, CliError> {
        let (default, filter) = (level.min(LevelFilter::WARN), directives.unwrap_or_else(|| format!("{}={level}", env!("CARGO_BIN_NAME"))));
        match format {
            ProgressFormat::Text => {
                let lines = StatusLines::open(io::stderr().as_fd())?;
                let writer = Channel::Notices.writer(&lines, "").map_err(CliError::during("write standard error"))?;
                log(default, Some(&filter), move || writer.clone())?;
                Ok(Self::Text(Arc::new(ProgressDisplay { lines, state: Mutex::default() })))
            }
            ProgressFormat::Json => Ok(EnvFilter::try_new(filter).map(|_| Self::Events)?),
            ProgressFormat::None => Ok(log(default, Some(&filter), io::stderr).map(|()| Self::Quiet)?),
        }
    }

    pub(crate) fn follow(&self, run: Run, channel: Channel) -> Run {
        match self {
            Self::Text(display) => {
                let (shown, paused) = (Arc::clone(display), Arc::clone(display));
                run.with_progress(move |event| drop(shown.show(&event, channel))).with_terminal(move || paused.lines.pause())
            }
            Self::Events => run.with_progress(|event| write_event("", &event)),
            Self::Quiet => run.with_progress(drop),
        }
    }
}

// --- [ANSWERS]

pub(crate) struct Printer<'command> {
    pub(crate) output: &'command Output,
    pub(crate) channel: Channel,
    pub(crate) format: OutputFormat,
    pub(crate) ended: Option<Result<ExitStatus, Cancel>>,
}

impl Surface for Printer<'_> {
    fn report(&mut self, report: &(impl Serialize + Display)) -> Result<(), DeploymentError> {
        match (self.output, self.channel) {
            (Output::Text(_), Channel::Results) => Ok(()),
            (Output::Text(display), Channel::Notices) => {
                let _paused = display.lines.pause()?;
                self.format.report(report)
            }
            (Output::Events | Output::Quiet, _) => self.format.report(report),
        }
    }

    fn ended(&mut self, ended: Result<ExitStatus, Cancel>) { self.ended = Some(ended); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn write_event(prefix: &str, event: &Progress) { serde_json::to_string(event).into_iter().for_each(|event| drop(writeln!(io::stderr().lock(), "{prefix}{event}"))); }
