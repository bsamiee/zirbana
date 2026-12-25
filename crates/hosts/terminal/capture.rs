use core::num::NonZero;
use core::pin::Pin;
use core::task::{Context, Poll};
use std::collections::VecDeque;
use std::io;

use tokio::io::AsyncWrite;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Capture {
    limit: NonZero<usize>,
    first: Vec<u8>,
    last: VecDeque<u8>,
    written: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Contents {
    Whole(Vec<u8>),
    Ends { first: String, last: String, omitted: usize },
}

impl Capture {
    #[must_use]
    pub const fn new(limit: NonZero<usize>) -> Self { Self { limit, first: Vec::new(), last: VecDeque::new(), written: 0 } }

    pub fn push(&mut self, bytes: &[u8]) {
        let limit = self.limit.get();
        let (start, rest) = bytes.split_at(bytes.len().min(limit - self.first.len()));
        let (_, end) = rest.split_at(rest.len().saturating_sub(limit));
        self.first.extend_from_slice(start);
        self.last.retain_back(limit - end.len());
        self.last.extend(end);
        self.written = self.written.saturating_add(bytes.len());
    }

    #[must_use]
    pub fn finish(self) -> Contents {
        let Self { mut first, mut last, written, .. } = self;
        match written - first.len() - last.len() {
            0 => {
                first.append(&mut last.into());
                Contents::Whole(first)
            }
            _ => {
                let begun = first.utf8_chunks().last().map_or(0, |chunk| chunk.invalid().len());
                let ended = last.iter().take(char::MAX_LEN_UTF8 - 1).take_while(|byte| matches!(byte, 0x80..=0xBF)).count();
                first.truncate(first.len() - begun);
                last.retain_back(last.len() - ended);
                let omitted = written - first.len() - last.len();
                Contents::Ends { first: String::from_utf8_lossy_owned(first), last: String::from_utf8_lossy_owned(last.into()), omitted }
            }
        }
    }
}

impl Default for Capture {
    fn default() -> Self { Self::new(const { NonZero::new(1 << 19).unwrap() }) }
}

impl From<Contents> for Vec<u8> {
    fn from(contents: Contents) -> Self {
        match contents {
            Contents::Whole(bytes) => bytes,
            Contents::Ends { first, last, omitted } => format!("{first}\n[{omitted} bytes omitted]\n{last}").into_bytes(),
        }
    }
}

impl AsyncWrite for Capture {
    fn poll_write(mut self: Pin<&mut Self>, _: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        self.push(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> { Poll::Ready(Ok(())) }
}
