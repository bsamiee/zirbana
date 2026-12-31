use core::{mem, result};

use futures_util::stream::{self, BoxStream, StreamExt};
use serde::de::DeserializeOwned;

use super::http::Reply;
use super::{Answer, CallError, Cause, Event, Result};

// --- [TYPES] ---------------------------------------------------------------------------

pub type Items<T> = BoxStream<'static, Result<T>>;

type Decoded<T> = result::Result<T, (Vec<u8>, Cause)>;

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
            let line = piece.strip_suffix(b"\n").or(piece.strip_suffix(b"\r"));
            self.partial.extend_from_slice(line.unwrap_or(piece));
            let is_whole = line.is_some() && !(follows_return && piece == b"\n");
            is_whole.then(|| mem::take(&mut self.partial))
        });
        lines.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<F> Reply<F> {
    pub async fn lines<T: DeserializeOwned + Send + 'static>(
        self,
        media_type: &str,
    ) -> Result<Items<T>, F> {
        let decode = |line: Vec<u8>| {
            let is_blank = line.trim_ascii().is_empty();
            let decoded = (!is_blank).then(|| serde_json::from_slice(&line))?;
            Some(decoded.map_err(|error| (line, error.into())))
        };
        self.items(media_type, decode).await
    }

    pub async fn events<T: Send + 'static>(
        self,
        read: fn(&str, &str) -> serde_json::Result<T>,
    ) -> Result<Items<Event<T>>, F> {
        let mut message = Event { name: String::new(), id: String::new(), data: Vec::new() };
        let decode = move |line: Vec<u8>| {
            let text = String::from_utf8_lossy(&line);
            let Event { name, id, data } = dispatch(&mut message, &text)?;
            Some(match read(&name, &data) {
                Ok(data) => Ok(Event { name, id, data }),
                Err(error) => Err((data.into_bytes(), error.into())),
            })
        };
        self.items("text/event-stream", decode).await
    }

    async fn items<T: Send + 'static>(
        self,
        media_type: &str,
        mut decode: impl FnMut(Vec<u8>) -> Option<Decoded<T>> + Send + 'static,
    ) -> Result<Items<T>, F> {
        let response = self.streamed(media_type).await?;
        let (status, headers) = (response.status(), response.headers().clone());
        let chunks = stream::unfold(Some((response, Lines::default())), |state| async move {
            let (mut response, mut lines) = state?;
            Some(match response.chunk().await {
                Ok(Some(chunk)) => (Ok(lines.split(&chunk)), Some((response, lines))),
                Ok(None) => {
                    let last = Some(lines.partial).filter(|line| !line.is_empty());
                    (Ok(Vec::from_iter(last)), None)
                }
                Err(error) => (Err(CallError::Transport(error)), None),
            })
        });
        let items = chunks.flat_map(move |lines| {
            let unexpected = |(body, source)| {
                let answer = Answer { status, headers: headers.clone(), body };
                CallError::Unexpected { answer: Box::new(answer), source: Some(source) }
            };
            stream::iter(match lines {
                Ok(lines) => {
                    let decoded = lines.into_iter().filter_map(&mut decode);
                    decoded.map(|item| item.map_err(unexpected)).collect::<Vec<_>>()
                }
                Err(error) => vec![Err(error)],
            })
        });
        Ok(items.boxed())
    }
}

fn dispatch(message: &mut Event<Vec<String>>, line: &str) -> Option<Event<String>> {
    let (field, value) = line.split_once(':').unwrap_or((line, ""));
    let value = value.strip_prefix(' ').unwrap_or(value);
    match field.trim_start_matches('\u{feff}') {
        "data" => message.data.push(value.to_owned()),
        "event" => value.clone_into(&mut message.name),
        "id" if !value.contains('\0') => value.clone_into(&mut message.id),
        _ => {}
    }
    if !line.is_empty() {
        return None;
    }
    let (name, data) = (mem::take(&mut message.name), mem::take(&mut message.data));
    let name = if name.is_empty() { "message".to_owned() } else { name };
    let is_complete = !data.is_empty();
    is_complete.then(|| Event { name, id: message.id.clone(), data: data.join("\n") })
}
