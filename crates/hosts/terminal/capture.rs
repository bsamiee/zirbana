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
    omitted: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Contents {
    Whole(Vec<u8>),
    Ends { first: String, last: String, omitted: usize },
}

impl Capture {
    #[must_use]
    pub const fn new(limit: NonZero<usize>) -> Self { Self { limit, first: Vec::new(), last: VecDeque::new(), omitted: 0 } }

    pub fn push(&mut self, bytes: &[u8]) {
        let limit = self.limit.get();
        let (prefix, rest) = bytes.split_at(bytes.len().min(limit - self.first.len()));
        self.first.extend_from_slice(prefix);
        let discard = (self.last.len() + rest.len()).saturating_sub(limit);
        let dropped = discard.min(self.last.len());
        self.omitted = self.omitted.saturating_add(discard);
        drop(self.last.drain(..dropped));
        self.last.extend(rest.iter().skip(discard - dropped));
    }

    #[must_use]
    pub fn finish(mut self) -> Contents {
        match self.omitted {
            0 => {
                self.first.extend(self.last);
                Contents::Whole(self.first)
            }
            omitted => {
                let clipped = self.first.utf8_chunks().last().map_or(0, |chunk| match str::from_utf8(chunk.invalid()) {
                    Err(incomplete) if incomplete.error_len().is_none() => chunk.invalid().len(),
                    _ => 0,
                });
                let first = self.first.get(..self.first.len() - clipped).unwrap_or_default();
                let last = self.last.make_contiguous();
                let start = last.iter().take(3).take_while(|&&byte| byte & 0xC0 == 0x80).count();
                Contents::Ends {
                    first: String::from_utf8_lossy(first).into_owned(),
                    last: String::from_utf8_lossy(last.get(start..).unwrap_or_default()).into_owned(),
                    omitted: omitted.saturating_add(clipped).saturating_add(start),
                }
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
