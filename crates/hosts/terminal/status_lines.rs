use core::fmt::{self, Display};
use std::collections::VecDeque;
use std::os::fd::BorrowedFd;
use std::{env, io, thread};

use bytesize::ByteSize;
use jiff::Timestamp;
use rustix::termios::isatty;

use self::delivery::{Queue, Stream};
use self::screen::{Painter, SCREEN, Screen};
use self::writer::Format;
use crate::errors::{TerminalError, during};
use crate::raw_mode::Terminal;

// --- [MODULES] -------------------------------------------------------------------------

mod delivery;
mod frame;
mod screen;
mod writer;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Bytes,
    Items,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Amount {
    pub done: u64,
    pub total: Option<u64>,
    pub unit: Unit,
}

impl Display for Amount {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let quantity = |count| {
            fmt::from_fn(move |formatter| match self.unit {
                Unit::Bytes => ByteSize(count).fmt(formatter),
                Unit::Items => count.fmt(formatter),
            })
        };
        quantity(self.done).fmt(out)?;
        self.total.map_or(Ok(()), |total| write!(out, "/{}", quantity(total)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status<Subject, Step> {
    pub subject: Subject,
    pub step: Step,
    pub amount: Option<Amount>,
    pub since: Timestamp,
}

impl<Subject: Display, Step: Display> Status<Subject, Step> {
    fn rendered(self) -> Status<String, String> {
        let printable = |text: String| text.replace(char::is_control, " ");
        Status { subject: printable(self.subject.to_string()), step: printable(self.step.to_string()), amount: self.amount, since: self.since }
    }
}

// --- [LINES]

#[derive(Debug)]
pub struct StatusLines {
    painter: Option<Painter>,
    queue: Queue,
    delivery: Option<thread::JoinHandle<()>>,
}

impl StatusLines {
    pub fn open(stream: BorrowedFd<'_>) -> Result<Self, TerminalError> {
        let terminal = Terminal::open(stream, stream)?.filter(|_| !is_dumb());
        let opening = during("open the status lines");
        let (queue, delivery) = Queue::start().map_err(opening)?;
        Ok(Self { painter: terminal.map(Painter::start).transpose().map_err(opening)?, queue, delivery: Some(delivery) })
    }

    pub fn show<Subject: Display, Step: Display>(&self, lines: impl IntoIterator<Item = Status<Subject, Step>>) {
        let Some(screen) = self.screen() else { return };
        screen.show(lines.into_iter().map(Status::rendered).collect());
    }

    pub fn writer(&self, stream: BorrowedFd<'_>, prefix: impl Display) -> io::Result<LineWriter> {
        let is_colorless = is_dumb() || env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        let format = match isatty(stream) {
            true if is_colorless => Format::Plain,
            true => Format::Styled(VecDeque::new()),
            false => Format::Raw,
        };
        let stream = Stream::duplicate(stream)?;
        let screen = self.painter.as_ref().filter(|painter| painter.device == stream.device).map(|_| &*SCREEN);
        Ok(LineWriter::new(screen, self.queue.clone(), stream, format, prefix.to_string()))
    }

    pub fn pause(&self) -> io::Result<PauseGuard> {
        let screen = self.screen();
        screen.map_or(Ok(()), Screen::pause).map(|()| PauseGuard(screen))
    }

    fn screen(&self) -> Option<&'static Screen> { self.painter.as_ref().map(|_| &*SCREEN) }
}

impl Drop for StatusLines {
    fn drop(&mut self) {
        self.painter.take().into_iter().for_each(Painter::finish);
        self.queue.close();
        drop(self.delivery.take().map(thread::JoinHandle::join));
    }
}

#[derive(Debug)]
#[must_use = "the status lines return when the guard is dropped"]
pub struct PauseGuard(Option<&'static Screen>);

impl Drop for PauseGuard {
    fn drop(&mut self) { self.0.into_iter().for_each(Screen::resume); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_dumb() -> bool { env::var_os("TERM").is_some_and(|name| name == "dumb") }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::writer::LineWriter;
