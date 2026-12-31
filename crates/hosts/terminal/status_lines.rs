use core::{fmt::Display, num::NonZero};
use std::collections::VecDeque;
use std::os::fd::BorrowedFd;
use std::sync::{Arc, nonpoison::Mutex};
use std::{env, io};

use jiff::Timestamp;
use rustix::termios::isatty;

use self::screen::Screen;
use self::writer::Format;
use crate::capture::Capture;
use crate::raw_mode::Terminal;
use crate::{TerminalError, during};

// --- [MODULES] -------------------------------------------------------------------------

mod frame;
mod screen;
mod writer;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status<Subject, Step, Amount = String> {
    pub subject: Subject,
    pub step: Step,
    pub amount: Option<Amount>,
    pub since: Timestamp,
}

impl<Subject: Display, Step: Display, Amount: Display> Status<Subject, Step, Amount> {
    fn rendered(self) -> Status<String, String> {
        let printable = |text: String| text.replace(char::is_control, " ");
        Status { subject: printable(self.subject.to_string()), step: printable(self.step.to_string()), amount: self.amount.map(|amount| printable(amount.to_string())), since: self.since }
    }
}

#[derive(Debug)]
pub struct StatusLines {
    screen: Option<Arc<Screen>>,
    written: Mutex<Vec<Arc<Screen>>>,
}

impl StatusLines {
    pub fn open(stream: BorrowedFd<'_>) -> Result<Self, TerminalError> {
        let terminal = Terminal::open(stream, stream)?.filter(|_| !is_dumb());
        let screen = terminal.map(|terminal| Screen::open_with_lines(stream, terminal)).transpose().map_err(during("open the status lines"))?;
        Ok(Self { screen, written: Mutex::default() })
    }

    pub fn show<Subject: Display, Step: Display, Amount: Display>(&self, lines: impl IntoIterator<Item = Status<Subject, Step, Amount>>) {
        let Some(screen) = &self.screen else { return };
        screen.show(lines.into_iter().map(Status::rendered).collect());
    }

    pub fn writer(&self, stream: BorrowedFd<'_>, prefix: impl Display) -> io::Result<LineWriter> {
        let is_colorless = is_dumb() || env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        let format = match isatty(stream) {
            true if is_colorless => Format::Plain,
            true => Format::Styled(VecDeque::new()),
            false => Format::Raw,
        };
        let screen = Screen::open(stream, Capture::new(NonZero::<usize>::MAX))?;
        self.written.lock().push(screen.clone());
        Ok(LineWriter::new(screen, format, prefix.to_string()))
    }

    pub fn pause(&self) -> io::Result<PauseGuard> { self.screen.as_deref().map_or(Ok(()), Screen::pause).map(|()| PauseGuard(self.screen.clone())) }
}

impl Drop for StatusLines {
    fn drop(&mut self) {
        self.written.get_mut().iter().for_each(|screen| screen.close());
        self.screen.iter().for_each(|screen| screen.close_with_lines());
    }
}

#[derive(Debug)]
#[must_use = "the status lines return when the guard is dropped"]
pub struct PauseGuard(Option<Arc<Screen>>);

impl Drop for PauseGuard {
    fn drop(&mut self) { self.0.iter().for_each(|screen| screen.resume()); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_dumb() -> bool { env::var_os("TERM").is_some_and(|name| name == "dumb") }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::writer::LineWriter;
