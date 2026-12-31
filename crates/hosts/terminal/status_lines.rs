use core::{fmt::Display, iter};
use std::collections::VecDeque;
use std::os::fd::BorrowedFd;
use std::sync::{Arc, nonpoison::Mutex};
use std::{env, io};

use jiff::Timestamp;
use rustix::termios::isatty;
use tokio::sync::SemaphorePermit;

use self::screen::{Screen, claim_lines};
use self::writer::Format;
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
    _lines: Option<SemaphorePermit<'static>>,
}

impl StatusLines {
    pub fn open(stream: BorrowedFd<'_>) -> Result<Self, TerminalError> {
        let opening = || {
            let lines = claim_lines()?;
            Screen::open(stream).map(|screen| (screen, lines))
        };
        let (screen, lines) = can_draw(stream).then(opening).transpose().map_err(during("open the status lines"))?.unzip();
        Ok(Self { screen, written: Mutex::default(), _lines: lines })
    }

    pub fn show<Subject: Display, Step: Display, Amount: Display>(&self, lines: impl IntoIterator<Item = Status<Subject, Step, Amount>>) {
        let Some(screen) = &self.screen else { return };
        screen.show(lines.into_iter().map(Status::rendered).collect());
    }

    pub fn writer(&self, stream: BorrowedFd<'_>, prefix: impl Display) -> io::Result<LineWriter> {
        let is_colored = can_draw(stream) && env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
        let format = match isatty(stream) {
            true if is_colored => Format::Styled(VecDeque::new()),
            true => Format::Plain,
            false => Format::Raw,
        };
        let screen = Screen::open(stream)?;
        self.written.lock().push(screen.clone());
        Ok(LineWriter::new(screen, format, prefix.to_string()))
    }

    pub fn pause(&self) -> io::Result<PauseGuard> { self.screen.as_deref().map_or(Ok(()), Screen::pause).map(|()| PauseGuard(self.screen.clone())) }
}

impl Drop for StatusLines {
    fn drop(&mut self) {
        self.show(iter::empty::<Status<&str, &str>>());
        self.screen.iter().for_each(|screen| drop(screen.paint()));
        self.written.get_mut().iter().chain(&self.screen).for_each(|screen| screen.close());
    }
}

#[derive(Debug)]
#[must_use = "the status lines return when the guard is dropped"]
pub struct PauseGuard(Option<Arc<Screen>>);

impl Drop for PauseGuard {
    fn drop(&mut self) { self.0.iter().for_each(|screen| screen.resume()); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn can_draw(stream: BorrowedFd<'_>) -> bool { isatty(stream) && env::var_os("TERM").is_none_or(|name| name != "dumb") }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::writer::LineWriter;
