use core::ffi::c_int;
use core::sync::atomic::{AtomicI32, Ordering};
use core::time::Duration;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::sync::nonpoison::{Condvar, Mutex};
use std::sync::{Arc, Once, Weak};
use std::{panic::update_hook, thread};

use jiff::Timestamp;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::{Errno, retry_on_intr, write};
use tokio::signal::unix::SignalKind;

use super::Status;
use super::frame::Frame;
use crate::{capture::Capture, raw_mode::Terminal, signals::disposition};

// --- [VALUES] --------------------------------------------------------------------------

static SCREENS: Mutex<BTreeMap<[u64; 2], Weak<Screen>>> = Mutex::new(BTreeMap::new());

static SHOWN: Mutex<Option<Arc<Screen>>> = Mutex::new(None);

static DRAWN: AtomicI32 = AtomicI32::new(-1);

const ERASE_BELOW: &[u8] = b"\r\x1b[J";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct State {
    owners: usize,
    lines: Vec<Status<String, String>>,
    output: Capture,
    pauses: usize,
    is_stale: bool,
    is_running: bool,
    failure: Option<ErrorKind>,
}

impl State {
    const fn is_urgent(&self) -> bool { self.owners == 0 || (self.pauses == 0 && !self.output.is_empty()) }

    const fn is_idle(&self) -> bool { !self.is_urgent() && !self.is_stale && (self.pauses > 0 || self.lines.is_empty()) }
}

#[derive(Debug)]
pub(super) struct Screen {
    file: File,
    canvas: Mutex<(Option<Terminal>, Frame)>,
    state: Mutex<State>,
    changed: Condvar,
}

impl Screen {
    // --- [LIFECYCLE]

    pub(super) fn open(stream: BorrowedFd<'_>, output: Capture) -> io::Result<Arc<Self>> {
        let file = File::from(stream.try_clone_to_owned()?);
        let metadata = file.metadata()?;
        let key = if metadata.rdev() == 0 { [metadata.dev(), metadata.ino()] } else { [0, metadata.rdev()] };
        let mut screens = SCREENS.lock();
        let screen = screens.get(&key).and_then(Weak::upgrade).unwrap_or_else(|| Arc::new(Self { file, canvas: Mutex::default(), state: Mutex::default(), changed: Condvar::new() }));
        screens.insert(key, Arc::downgrade(&screen));
        let mut state = screen.state.lock();
        if !state.is_running {
            let painter = screen.clone();
            let paint = move || {
                while painter.wait() {
                    drop(painter.paint());
                }
            };
            drop(thread::Builder::new().name("status-lines".to_owned()).spawn(paint)?);
            (state.is_running, state.output, state.failure) = (true, output, None);
        }
        state.owners += 1;
        drop(state);
        Ok(screen)
    }

    pub(super) fn open_with_lines(stream: BorrowedFd<'_>, terminal: Terminal) -> io::Result<Arc<Self>> {
        static HOOK: Once = Once::new();
        let mut shown = SHOWN.lock();
        shown.is_none().ok_or_else(|| io::Error::new(ErrorKind::ResourceBusy, "the status lines of this process are open"))?;
        erase_before_stops()?;
        HOOK.call_once(|| {
            update_hook(|print, panic| {
                let shown = SHOWN.try_lock();
                let _exclusive = shown.iter().flat_map(|shown| shown.iter()).map(|screen| screen.canvas.try_lock()).next();
                erase();
                print(panic);
            });
        });
        let screen = Self::open(stream, Capture::default())?;
        *screen.canvas.lock() = (Some(terminal), Frame::default());
        Ok(shown.insert(screen).clone())
    }

    pub(super) fn close(&self) {
        let mut state = self.state.lock();
        state.owners -= 1;
        self.changed.notify_all();
        self.changed.wait_while(&mut state, |state| state.owners == 0 && state.is_running);
    }

    pub(super) fn close_with_lines(&self) {
        self.show(Vec::new());
        drop(self.paint());
        self.close();
        *self.canvas.lock() = (None, Frame::default());
        *SHOWN.lock() = None;
    }

    // --- [CONTENTS]

    pub(super) fn print(&self, text: &[u8]) -> io::Result<()> {
        let mut state = self.state.lock();
        match state.failure {
            Some(failure) => Err(failure.into()),
            None if state.is_running => {
                state.output.push(text);
                self.changed.notify_all();
                Ok(())
            }
            None => {
                drop(state);
                write_all(self.file.as_fd(), text)
            }
        }
    }

    pub(super) fn show(&self, lines: Vec<Status<String, String>>) {
        let mut state = self.state.lock();
        (state.lines, state.is_stale) = (lines, true);
        self.changed.notify_all();
    }

    pub(super) fn pause(&self) -> io::Result<()> {
        self.paint()?;
        self.state.lock().pauses += 1;
        self.paint().inspect_err(|_| self.resume())
    }

    pub(super) fn resume(&self) {
        self.state.lock().pauses -= 1;
        self.changed.notify_all();
    }

    // --- [PAINTING]

    fn wait(&self) -> bool {
        let mut state = self.state.lock();
        self.changed.wait_while(&mut state, |state| state.is_idle());
        _ = self.changed.wait_timeout_while(&mut state, Duration::from_secs(1), |state| !state.is_urgent() && !state.is_stale);
        _ = self.changed.wait_timeout_while(&mut state, Duration::from_millis(100), |state| !state.is_urgent() && state.is_stale);
        state.is_running = state.owners > 0 || state.is_stale || !state.output.is_empty();
        self.changed.notify_all();
        state.is_running
    }

    fn paint(&self) -> io::Result<()> {
        let (terminal, frame) = &mut *self.canvas.lock();
        let (window, is_foreground) = terminal.as_ref().map_or((None, false), |terminal| (terminal.size().ok(), terminal.foreground().is_some()));
        let (above, next) = {
            let State { owners, lines, output, pauses, is_stale, .. } = &mut *self.state.lock();
            *is_stale = false;
            let (above, visible): (Vec<u8>, &[Status<String, String>]) = match (owners, pauses) {
                (1.., 1..) => (Vec::new(), &[]),
                _ => (output.take().finish().into(), if is_foreground { lines.as_slice() } else { &[] }),
            };
            (above, Frame::new(visible, window, Timestamp::now()))
        };
        let Some(terminal) = terminal else {
            return write_all(self.file.as_fd(), &above).inspect_err(|failure| self.state.lock().failure = Some(failure.kind()));
        };
        let drawn = next.rows.first().map_or(-1, |_| terminal.as_fd().as_raw_fd());
        if above.is_empty() && next == *frame && DRAWN.load(Ordering::Acquire) == drawn {
            return Ok(());
        }
        let erasing = if DRAWN.swap(drawn, Ordering::AcqRel) < 0 { b"".as_slice() } else { ERASE_BELOW };
        let drawing = next.drawing();
        *frame = next;
        write_all(terminal.as_fd(), &[b"\x1b[?2026h".as_slice(), erasing, &above, drawing.as_bytes(), b"\x1b[?2026l"].concat())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn write_all(stream: BorrowedFd<'_>, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        match retry_on_intr(|| write(stream, bytes)) {
            Ok(written) => (_, bytes) = bytes.split_at(written),
            Err(Errno::AGAIN) => _ = retry_on_intr(|| poll(&mut [PollFd::new(&stream, PollFlags::OUT)], None))?,
            Err(source) => return Err(source.into()),
        }
    }
    Ok(())
}

// --- [ERASURE]

fn erase() {
    let drawn = Some(DRAWN.swap(-1, Ordering::AcqRel)).filter(|descriptor| *descriptor >= 0);
    #[expect(unsafe_code, reason = "The terminal stays open while its descriptor is in DRAWN")]
    let terminal = drawn.map(|descriptor| unsafe { BorrowedFd::borrow_raw(descriptor) });
    terminal.into_iter().for_each(|terminal| _ = write(terminal, ERASE_BELOW));
}

fn erase_before_stops() -> io::Result<()> {
    let kind = SignalKind::from_raw(libc::SIGTSTP);
    match disposition(kind, None)? {
        libc::SIG_DFL => disposition(kind, Some(stop)).map(drop),
        _ => Ok(()),
    }
}

extern "C" fn stop(signal: c_int) {
    erase();
    #[expect(unsafe_code, reason = "The default action stops the process here, as the handler was reset when the signal arrived")]
    unsafe {
        libc::raise(signal)
    };
    drop(erase_before_stops());
}
