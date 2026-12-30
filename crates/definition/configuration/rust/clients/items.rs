use core::future::{Future, poll_fn};
use core::pin::Pin;
use core::task::{Context, Poll, ready};
use core::{fmt, mem, result};
use std::collections::VecDeque;

use futures_core::Stream;
use reqwest::{Response, StatusCode, header::HeaderMap};
use serde::de::DeserializeOwned;

use super::http::Reply;
use super::{Answer, CallError, Cause, Event, Result};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ITEMS]

type Chunk = Pin<Box<dyn Future<Output = (Response, reqwest::Result<Option<Vec<u8>>>)> + Send>>;

type Decoded<T> = result::Result<T, (Vec<u8>, Cause)>;

type Decode<T> = Box<dyn FnMut(Vec<u8>) -> Option<Decoded<T>> + Send>;

#[must_use = "items arrive while the stream is read"]
pub struct Items<T> {
    status: StatusCode,
    headers: HeaderMap,
    chunk: Option<Chunk>,
    lines: Lines,
    decode: Decode<T>,
    decoded: VecDeque<Result<T>>,
}

impl<T> Items<T> {
    fn new(
        response: Response,
        decode: impl FnMut(Vec<u8>) -> Option<Decoded<T>> + Send + 'static,
    ) -> Self {
        Self {
            status: response.status(),
            headers: response.headers().clone(),
            chunk: Some(chunk(response)),
            lines: Lines::default(),
            decode: Box::new(decode),
            decoded: VecDeque::new(),
        }
    }

    pub async fn next(&mut self) -> Option<Result<T>> {
        poll_fn(|context| Pin::new(&mut *self).poll_next(context)).await
    }

    fn decode(&mut self, lines: impl IntoIterator<Item = Vec<u8>>) {
        let Self { status, headers, decode, decoded, .. } = self;
        decoded.extend(lines.into_iter().filter_map(decode).map(|item| {
            item.map_err(|(body, source)| {
                let answer = Answer { status: *status, headers: headers.clone(), body };
                CallError::Unexpected { answer: Box::new(answer), source: Some(source) }
            })
        }));
    }
}

impl<T> Unpin for Items<T> {}

impl<T> Stream for Items<T> {
    type Item = Result<T>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let items = self.get_mut();
        loop {
            if let Some(item) = items.decoded.pop_front() {
                return Poll::Ready(Some(item));
            }
            let Some(pending) = &mut items.chunk else {
                return Poll::Ready(None);
            };
            let (response, read) = ready!(pending.as_mut().poll(context));
            items.chunk = None;
            match read {
                Ok(Some(bytes)) => {
                    items.chunk = Some(chunk(response));
                    let lines = items.lines.split(&bytes);
                    items.decode(lines);
                }
                Ok(None) => {
                    let line = items.lines.finish();
                    items.decode(line);
                }
                Err(error) => items.decoded.push_back(Err(CallError::Transport(error))),
            }
        }
    }
}

impl<T> fmt::Debug for Items<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Items").field("status", &self.status).finish_non_exhaustive()
    }
}

// --- [LINES]

#[derive(Default)]
struct Lines {
    partial: Vec<u8>,
    follows_return: bool,
}

impl Lines {
    fn split(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        let pieces = chunk.split_inclusive(|byte| matches!(byte, b'\n' | b'\r'));
        let lines = pieces.filter_map(|piece| {
            let follows_return = mem::replace(&mut self.follows_return, piece.ends_with(b"\r"));
            match piece {
                b"\n" if follows_return => None,
                [line @ .., b'\n' | b'\r'] => {
                    self.partial.extend_from_slice(line);
                    Some(mem::take(&mut self.partial))
                }
                rest => {
                    self.partial.extend_from_slice(rest);
                    None
                }
            }
        });
        lines.collect()
    }

    fn finish(&mut self) -> Option<Vec<u8>> {
        Some(mem::take(&mut self.partial)).filter(|line| !line.is_empty())
    }
}

// --- [EVENTS]

#[derive(Default)]
struct Message {
    name: String,
    id: String,
    data: Vec<String>,
}

impl Message {
    fn read(&mut self, line: &str) -> Option<Event<String>> {
        if line.is_empty() {
            return self.finish();
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value).to_owned();
        match field.trim_start_matches('\u{feff}') {
            "data" => self.data.push(value),
            "event" => self.name = value,
            "id" if !value.contains('\0') => self.id = value,
            _ => {}
        }
        None
    }

    fn finish(&mut self) -> Option<Event<String>> {
        let (name, data) = (mem::take(&mut self.name), mem::take(&mut self.data));
        let name = if name.is_empty() { "message".to_owned() } else { name };
        let is_complete = !data.is_empty();
        is_complete.then(|| Event { name, id: self.id.clone(), data: data.join("\n") })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<F> Reply<F> {
    pub async fn lines<T: DeserializeOwned + 'static>(
        self,
        media_type: &str,
    ) -> Result<Items<T>, F> {
        let response = self.streamed(media_type).await?;
        Ok(Items::new(response, |line| {
            let is_blank = line.trim_ascii().is_empty();
            let read = || serde_json::from_slice(&line).map_err(Cause::from);
            let decoded = (!is_blank).then(read)?;
            Some(decoded.map_err(|error| (line, error)))
        }))
    }

    pub async fn events<T: 'static>(
        self,
        read: fn(&str, &str) -> serde_json::Result<T>,
    ) -> Result<Items<Event<T>>, F> {
        let response = self.streamed("text/event-stream").await?;
        let mut message = Message::default();
        Ok(Items::new(response, move |line| {
            let Event { name, id, data } = message.read(&String::from_utf8_lossy(&line))?;
            Some(match read(&name, &data) {
                Ok(data) => Ok(Event { name, id, data }),
                Err(error) => Err((data.into_bytes(), error.into())),
            })
        }))
    }
}

fn chunk(mut response: Response) -> Chunk {
    Box::pin(async move {
        let bytes = response.chunk().await;
        (response, bytes.map(|bytes| bytes.map(Vec::from)))
    })
}
