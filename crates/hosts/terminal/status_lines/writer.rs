use core::mem;
use core::pin::Pin;
use core::task::{Context, Poll};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::Arc;

use tokio::io::AsyncWrite;
use vte::{Params, Parser, Perform};

use super::delivery::{Queue, Stream};
use super::screen::Screen;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) enum Format {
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
    pub(super) fn new(screen: Option<&'static Screen>, queue: Queue, stream: Stream, format: Format, prefix: String) -> Self {
        Self { screen, queue, stream: Arc::new(stream), format, prefix, pending: Vec::new() }
    }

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
