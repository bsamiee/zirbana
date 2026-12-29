use core::ffi::c_int;
use core::fmt::{self, Display};
use core::num::NonZero;
use core::pin::Pin;
use core::sync::atomic::{AtomicI32, Ordering};
use core::task::{Context, Poll};
use core::{mem, time::Duration};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::env;
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::sync::mpsc::{Sender, channel};
use std::sync::nonpoison::{Condvar, Mutex};
use std::sync::{Arc, LazyLock, Once, OnceLock};
use std::{panic::update_hook, thread};

use bytesize::ByteSize;
use jiff::{SignedDuration, Timestamp};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::{Errno, retry_on_intr, write};
use rustix::termios::{Winsize, isatty};
use tokio::io::AsyncWrite;
use tokio::signal::unix::SignalKind;
use unicode_truncate::{Alignment, UnicodeTruncateStr};
use unicode_width::UnicodeWidthStr;
use vte::{Params, Parser, Perform};

use crate::capture::Capture;
use crate::raw_mode::{Terminal, TerminalError, during};
use crate::signals::StopHandler;

// --- [VALUES] --------------------------------------------------------------------------

static SCREEN: LazyLock<Screen> = LazyLock::new(Screen::default);

static DRAWN: AtomicI32 = AtomicI32::new(-1);

const ERASE_BELOW: &[u8] = b"\r\x1b[J";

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

// --- [FRAMES]

#[derive(Debug, Default, PartialEq, Eq)]
struct Frame {
    size: (usize, usize),
    rows: Vec<String>,
}

impl Frame {
    fn new(lines: &[Status<String, String>], window: Option<Winsize>, now: Timestamp) -> Self {
        const GAP: usize = 2;
        let known = |cells: Option<u16>, usual: u16| usize::from(cells.and_then(NonZero::new).map_or(usual, NonZero::get));
        let size @ (height, width) = (known(window.map(|window| window.ws_row), 24), known(window.map(|window| window.ws_col), 80));
        let limit = height.saturating_sub(1).max(1);
        let (shown, hidden) = lines.split_at(match lines.len() {
            count if count > limit => limit - 1,
            count => count,
        });
        let column = shown.iter().map(|line| line.subject.width()).max().unwrap_or_default().min(width / 2);
        let rows = shown.iter().map(|Status { subject, step, amount, since }| {
            let elapsed = SignedDuration::from_secs(now.duration_since(*since).as_secs().max(0));
            let extent = match amount {
                Some(amount) => format!("{amount}{:GAP$}{elapsed:#}", ""),
                None => format!("{elapsed:#}"),
            };
            let subject = fitted(subject, column);
            let step = fitted(step, width.saturating_sub(column + extent.width() + 2 * GAP));
            fitted(&format!("{}{:GAP$}{step}{:GAP$}{extent}", subject.unicode_pad(column, Alignment::Left, false), "", ""), width).into_owned()
        });
        let rest = (!hidden.is_empty()).then(|| fitted(&format!("… {} more", hidden.len()), width).into_owned());
        Self { size: lines.first().map_or_default(|_| size), rows: rows.chain(rest).collect() }
    }

    fn drawing(&self) -> String {
        let above = match self.rows.len() {
            0 => return String::new(),
            1 => String::new(),
            count => format!("\x1b[{}A", count - 1),
        };
        format!("\x1b[?7l{}\r{above}\x1b[?7h", self.rows.join("\n"))
    }
}

// --- [SCREEN]

#[derive(Debug, Default)]
struct State {
    lines: Option<Vec<Status<String, String>>>,
    output: Capture,
    pauses: usize,
    is_stale: bool,
}

impl State {
    const fn is_urgent(&self) -> bool { self.lines.is_none() || (self.pauses == 0 && !self.output.is_empty()) }

    fn is_idle(&self) -> bool { !self.is_urgent() && !self.is_stale && (self.pauses > 0 || self.lines.as_ref().is_some_and(Vec::is_empty)) }
}

#[derive(Debug)]
struct Canvas {
    terminal: Terminal,
    frame: Frame,
}

#[derive(Debug, Default)]
struct Screen {
    canvas: Mutex<Option<Canvas>>,
    state: Mutex<State>,
    changed: Condvar,
}

impl Screen {
    fn print(&self, text: &[u8]) -> bool {
        let State { lines, output, .. } = &mut *self.state.lock();
        let queued = lines.as_ref().map(|_| output.push(text));
        self.changed.notify_one();
        queued.is_some()
    }

    fn run(&self) {
        while self.wait() {
            drop(self.canvas.lock().as_mut().map(|canvas| self.paint(canvas)));
        }
        drop(self.canvas.lock().take().map(|mut canvas| self.paint(&mut canvas)));
    }

    fn wait(&self) -> bool {
        let mut state = self.state.lock();
        self.changed.wait_while(&mut state, |state| state.is_idle());
        _ = self.changed.wait_timeout_while(&mut state, Duration::from_secs(1), |state| !state.is_urgent() && !state.is_stale);
        _ = self.changed.wait_timeout_while(&mut state, Duration::from_millis(100), |state| !state.is_urgent() && state.is_stale);
        state.lines.is_some()
    }

    fn paint(&self, Canvas { terminal, frame }: &mut Canvas) -> io::Result<()> {
        let (window, is_foreground) = (terminal.size().ok(), terminal.foreground().is_some());
        let (above, next) = {
            let State { lines, output, pauses, is_stale } = &mut *self.state.lock();
            *is_stale = false;
            let (above, visible): (Vec<u8>, &[Status<String, String>]) = match (lines, pauses) {
                (Some(_), 1..) => (Vec::new(), &[]),
                (lines, _) => (mem::take(output).finish().into(), lines.as_deref().filter(|_| is_foreground).unwrap_or_default()),
            };
            (above, Frame::new(visible, window, Timestamp::now()))
        };
        let drawn = next.rows.first().map_or(-1, |_| terminal.as_fd().as_raw_fd());
        if above.is_empty() && next == *frame && DRAWN.load(Ordering::Acquire) == drawn {
            return Ok(());
        }
        let erasing: &[u8] = match DRAWN.swap(drawn, Ordering::AcqRel) {
            ..0 => b"",
            0.. => ERASE_BELOW,
        };
        let drawing = next.drawing();
        *frame = next;
        write_all(terminal.as_fd(), &[b"\x1b[?2026h".as_slice(), erasing, &above, drawing.as_bytes(), b"\x1b[?2026l"].concat())
    }
}

#[derive(Debug)]
struct Painter {
    thread: thread::JoinHandle<()>,
    device: u64,
    _stopping: Option<StopHandler>,
}

impl Painter {
    fn start(terminal: Terminal) -> io::Result<Self> {
        static HOOK: Once = Once::new();
        let (_, device) = duplicate(terminal.as_fd())?;
        let mut canvas = SCREEN.canvas.lock();
        canvas.is_none().ok_or_else(|| io::Error::new(ErrorKind::ResourceBusy, "the status lines of this process are open"))?;
        let stopping = StopHandler::install(stop)?;
        HOOK.call_once(|| {
            update_hook(|print, panic| {
                let _exclusive = SCREEN.canvas.try_lock();
                erase();
                print(panic);
            });
        });
        SCREEN.state.lock().lines = Some(Vec::new());
        let thread = thread::Builder::new().name("status-lines".to_owned()).spawn(|| SCREEN.run()).inspect_err(|_| SCREEN.state.lock().lines = None)?;
        *canvas = Some(Canvas { terminal, frame: Frame::default() });
        Ok(Self { thread, device, _stopping: stopping })
    }
}

#[derive(Debug)]
struct Stream {
    file: File,
    failure: OnceLock<ErrorKind>,
}

#[derive(Debug, Clone)]
struct Queue(Arc<Mutex<Option<Sender<(Arc<Stream>, Vec<u8>)>>>>);

impl Queue {
    fn start() -> io::Result<(Self, thread::JoinHandle<()>)> {
        let (sender, texts) = channel::<(Arc<Stream>, Vec<u8>)>();
        let deliver = move || texts.into_iter().for_each(|(stream, text)| write_all(stream.file.as_fd(), &text).unwrap_or_else(|failure| _ = stream.failure.set(failure.kind())));
        let thread = thread::Builder::new().name("line-writers".to_owned()).spawn(deliver)?;
        Ok((Self(Arc::new(Mutex::new(Some(sender)))), thread))
    }

    fn write(&self, stream: &Arc<Stream>, text: Vec<u8>) -> io::Result<()> {
        let sender = self.0.lock().clone();
        match (stream.failure.get(), sender) {
            (Some(&failure), _) => Err(failure.into()),
            (None, Some(sender)) => sender.send((stream.clone(), text)).map_err(|_| ErrorKind::BrokenPipe.into()),
            (None, None) => write_all(stream.file.as_fd(), &text),
        }
    }
}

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
        let rendered = lines.into_iter().map(Status::rendered).collect();
        let mut state = screen.state.lock();
        state.lines = Some(rendered);
        state.is_stale = true;
        screen.changed.notify_one();
    }

    pub fn writer(&self, stream: BorrowedFd<'_>, prefix: impl Display) -> io::Result<LineWriter> {
        let is_colorless = is_dumb() || env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        let format = match isatty(stream) {
            true if is_colorless => Format::Plain,
            true => Format::Styled(VecDeque::new()),
            false => Format::Raw,
        };
        let (file, device) = duplicate(stream)?;
        let screen = self.screen().filter(|_| self.painter.as_ref().is_some_and(|painter| painter.device == device));
        let stream = Arc::new(Stream { file, failure: OnceLock::new() });
        Ok(LineWriter { screen, queue: self.queue.clone(), stream, format, prefix: prefix.to_string(), pending: Vec::new() })
    }

    pub fn pause(&self) -> io::Result<PauseGuard> {
        let Some(screen) = self.screen() else { return Ok(PauseGuard(None)) };
        let mut canvas = screen.canvas.lock();
        let mut repaint = || canvas.as_mut().map_or(Ok(()), |canvas| screen.paint(canvas));
        repaint()?;
        screen.state.lock().pauses += 1;
        let guard = PauseGuard(Some(screen));
        repaint().map(|()| guard)
    }

    fn screen(&self) -> Option<&'static Screen> { self.painter.as_ref().map(|_| &*SCREEN) }
}

impl Drop for StatusLines {
    fn drop(&mut self) {
        let painting = self.painter.take().inspect(|_| {
            SCREEN.state.lock().lines = None;
            SCREEN.changed.notify_one();
        });
        drop(painting.map(|painter| painter.thread.join()));
        drop(self.queue.0.lock().take());
        drop(self.delivery.take().map(thread::JoinHandle::join));
    }
}

#[derive(Debug)]
#[must_use = "the status lines return when the guard is dropped"]
pub struct PauseGuard(Option<&'static Screen>);

impl Drop for PauseGuard {
    fn drop(&mut self) {
        let Some(screen) = self.0 else { return };
        screen.state.lock().pauses -= 1;
        screen.changed.notify_one();
    }
}

// --- [OUTPUT]

#[derive(Debug, Clone)]
enum Format {
    Raw,
    Plain,
    Styled(VecDeque<String>),
}

impl Format {
    fn apply(&mut self, line: &[u8]) -> Vec<u8> {
        let styles = match self {
            Self::Raw => return line.to_vec(),
            Self::Plain => None,
            Self::Styled(styles) => Some(styles),
        };
        let mut printed = PrintedLine { text: String::new(), styles, is_returned: true };
        Parser::new().advance(&mut printed, line);
        let reset = printed.styles.filter(|active| !active.is_empty()).map(|_| "\x1b[m");
        printed.text.extend(reset);
        printed.text.into_bytes()
    }
}

struct PrintedLine<'styles> {
    text: String,
    styles: Option<&'styles mut VecDeque<String>>,
    is_returned: bool,
}

impl Perform for PrintedLine<'_> {
    fn print(&mut self, character: char) {
        if mem::take(&mut self.is_returned) {
            self.text = self.styles.iter().flat_map(|styles| styles.iter()).map(String::as_str).collect();
        }
        self.text.push(character);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\t' => self.print('\t'),
            b'\r' => self.is_returned = true,
            _ => (),
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        const REMEMBERED: usize = 16;
        let ('m', [], false, Some(styles)) = (action, intermediates, ignore, &mut self.styles) else { return };
        let parameters = params.iter().map(|group| group.iter().map(ToString::to_string).collect::<Vec<_>>().join(":")).collect::<Vec<_>>().join(";");
        let style = format!("\x1b[{parameters}m");
        self.text.push_str(&style);
        let resets = |group: &[u16]| group == [0];
        styles.retain(|earlier| *earlier != style && !params.iter().next().is_some_and(resets));
        styles.extend((!params.iter().all(resets)).then_some(style));
        styles.retain_back(REMEMBERED);
    }
}

#[derive(Debug)]
pub struct LineWriter {
    screen: Option<&'static Screen>,
    queue: Queue,
    stream: Arc<Stream>,
    format: Format,
    prefix: String,
    pending: Vec<u8>,
}

impl LineWriter {
    fn print(&mut self, length: usize) -> io::Result<()> {
        let Self { screen, queue, stream, format, prefix, pending } = self;
        let complete = pending.drain(..length).collect::<Vec<_>>();
        let lines = complete.split_inclusive(|&byte| byte == b'\n').map(|line| line.strip_suffix(b"\n").unwrap_or(line));
        let text = lines.flat_map(|line| [prefix.as_bytes(), &format.apply(line), b"\n"].concat()).collect::<Vec<_>>();
        match screen.filter(|screen| screen.print(&text)) {
            Some(_) => Ok(()),
            None => queue.write(stream, text),
        }
    }
}

impl Clone for LineWriter {
    fn clone(&self) -> Self { Self { screen: self.screen, queue: self.queue.clone(), stream: self.stream.clone(), format: self.format.clone(), prefix: self.prefix.clone(), pending: Vec::new() } }
}

impl Drop for LineWriter {
    fn drop(&mut self) {
        match self.pending.len() {
            0 => (),
            length => drop(self.print(length)),
        }
    }
}

impl Write for LineWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        const LONGEST: usize = 1 << 16;
        self.pending.extend_from_slice(bytes);
        let complete = self.pending.iter().rposition(|&byte| byte == b'\n').map(|last| last + 1);
        complete.or_else(|| (self.pending.len() > LONGEST).then_some(self.pending.len())).map_or(Ok(()), |length| self.print(length)).map(|()| bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl AsyncWrite for LineWriter {
    fn poll_write(mut self: Pin<&mut Self>, _: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> { Poll::Ready(self.write(bytes)) }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_dumb() -> bool { env::var_os("TERM").is_some_and(|name| name == "dumb") }

fn duplicate(stream: BorrowedFd<'_>) -> io::Result<(File, u64)> {
    let file = File::from(stream.try_clone_to_owned()?);
    let device = file.metadata()?.rdev();
    Ok((file, device))
}

fn fitted(text: &str, width: usize) -> Cow<'_, str> {
    match text.width() {
        whole if whole <= width => text.into(),
        _ => format!("{}{:.width$}", text.unicode_truncate(width.saturating_sub(1)).0, "…").into(),
    }
}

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

fn erase() {
    let drawn = Some(DRAWN.swap(-1, Ordering::AcqRel)).filter(|descriptor| *descriptor >= 0);
    #[expect(unsafe_code, reason = "The terminal stays open while its descriptor is in DRAWN")]
    let terminal = drawn.map(|descriptor| unsafe { BorrowedFd::borrow_raw(descriptor) });
    terminal.into_iter().for_each(|terminal| _ = write(terminal, ERASE_BELOW));
}

extern "C" fn stop(signal: c_int) {
    erase();
    #[expect(unsafe_code, reason = "The default action stops the process here, as the handler was reset when the signal arrived")]
    unsafe {
        libc::raise(signal)
    };
    drop(StopHandler::replace(SignalKind::from_raw(signal), stop));
}
