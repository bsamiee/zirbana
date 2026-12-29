use core::{future::ready, iter, mem, ops::ControlFlow};
use std::collections::BTreeMap;

use bollard::{container::LogOutput, errors::Error, query_parameters::LogsOptions};
use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::client::Docker;
use crate::client::subscription::{Interruption, Subscription, subscribe};
use crate::containers::is_active;
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LINES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub at: Timestamp,
    pub stream: Stream,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Default)]
pub(crate) struct LineBuffer(Vec<u8>);

impl LineBuffer {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let parts = bytes.split_inclusive(|&byte| byte == b'\n').filter_map(|part| {
            self.0.extend_from_slice(part);
            self.0.ends_with(b"\n").then(|| mem::take(&mut self.0))
        });
        parts.collect()
    }

    pub(crate) fn finish(&mut self) -> Option<Vec<u8>> { Some(mem::take(&mut self.0)).filter(|rest| !rest.is_empty()) }
}

// --- [LOGS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    pub since: Option<Timestamp> = None,
    pub until: Option<Timestamp> = None,
    pub tail: Option<usize> = None,
    pub follow: bool = false,
}

impl Selection {
    fn options(self, latest: Option<Timestamp>) -> LogsOptions {
        let seconds = |at: Timestamp| i32::try_from(at.as_second().max(0)).unwrap_or(i32::MAX);
        LogsOptions {
            stdout: true,
            stderr: true,
            timestamps: true,
            follow: self.follow,
            since: latest.or(self.since).map_or_default(seconds),
            until: self.until.map_or_default(|until| seconds(until).saturating_add(1)),
            tail: self.tail.filter(|_| latest.is_none()).map_or_else(|| LogsOptions::default().tail, |lines| lines.to_string()),
        }
    }
}

struct Record {
    at: Timestamp,
    stream: Stream,
    bytes: Vec<u8>,
}

impl Record {
    fn read(container: &str, stream: Stream, record: &[u8]) -> Result<Self, DockerError> {
        let (stamp, bytes) = record.split_at(record.iter().position(|&byte| byte == b' ').map_or(record.len(), |space| space + 1));
        let text = String::from_utf8_lossy(stamp);
        let at = text.trim_end().parse().map_err(|source| DockerError::malformed(format!("time `{text}` in the log of container {container}"), source))?;
        Ok(Self { at, stream, bytes: bytes.to_vec() })
    }

    fn of_terminal(container: &str, line: &[u8]) -> Result<Self, DockerError> {
        let record = Self::read(container, Stream::Stdout, line)?;
        let (stamp, _) = line.split_at(line.len() - record.bytes.len());
        let pieces = line.windows(stamp.len()).positions(|part| part == stamp).map(|start| start + stamp.len()).collect::<Vec<_>>();
        let ends = pieces.iter().skip(1).map(|next| next - stamp.len()).chain([line.len()]);
        let bytes = iter::zip(&pieces, ends).filter_map(|(&start, end)| line.get(start..end)).flatten().copied().collect();
        Ok(Self { bytes, ..record })
    }
}

#[derive(Debug, Clone, Copy)]
struct Position {
    first: Timestamp,
    latest: Timestamp,
    received: usize,
}

struct Logs {
    container: String,
    selection: Selection,
    position: Option<Position>,
    repeated: Option<usize>,
    partial: BTreeMap<Stream, Line>,
}

impl Logs {
    fn is_repeated(&mut self, at: Timestamp) -> bool {
        let first = self.position.map(|position| position.first).or(self.selection.since);
        let begun = self.repeated.or_else(|| first.is_none_or(|first| at >= first).then(|| self.position.map_or_default(|position| position.received)));
        let Some(left) = begun else { return true };
        let is_repeated = left > 0 && self.position.is_some_and(|position| at <= position.latest);
        self.repeated = is_repeated.then(|| left - 1).or(Some(0));
        is_repeated
    }

    fn advance(&mut self, at: Timestamp) {
        self.position = Some(match self.position {
            None => Position { first: at, latest: at, received: 1 },
            Some(Position { first, latest, .. }) if at.as_second() > latest.as_second() => Position { first, latest: at, received: 1 },
            Some(Position { first, latest, received }) => Position { first, latest: latest.max(at), received: received + 1 },
        });
    }

    fn rest(&mut self) -> Vec<Line> { mem::take(&mut self.partial).into_values().collect() }
}

impl Subscription for Logs {
    type Item = Line;
    type Record = Record;

    fn open(&mut self, docker: &Docker) -> BoxStream<'static, Result<Record, DockerError>> {
        self.repeated = None;
        let options = self.selection.options(self.position.map(|position| position.latest));
        records(docker.api().logs(&self.container, Some(options)), self.container.clone())
    }

    fn admit(&mut self, Record { at, stream, bytes }: Record) -> Result<ControlFlow<Vec<Line>, Vec<Line>>, DockerError> {
        if self.selection.until.is_some_and(|until| at > until) {
            return Ok(ControlFlow::Break(self.rest()));
        }
        if self.is_repeated(at) {
            return Ok(ControlFlow::Continue(Vec::new()));
        }
        self.advance(at);
        let mut line = self.partial.remove(&stream).unwrap_or(Line { at, stream, bytes: Vec::new() });
        line.bytes.extend(bytes);
        let (complete, partial) = iter::once(line).partition::<Vec<_>, _>(|line| line.bytes.ends_with(b"\n"));
        self.partial.extend(partial.into_iter().map(|line| (stream, line)));
        Ok(ControlFlow::Continue(complete))
    }

    async fn resume(&mut self, docker: &Docker, interruption: Interruption) -> Result<ControlFlow<Vec<Line>, Vec<Line>>, DockerError> {
        let Selection { until, follow, .. } = self.selection;
        match interruption {
            Interruption::Lost => Ok(ControlFlow::Continue(Vec::new())),
            Interruption::Closed => {
                let goes_on = follow && until.is_none_or(|until| Timestamp::now() < until);
                let running = OptionFuture::from(goes_on.then(|| docker.container(&self.container))).await.transpose()?.flatten().filter(is_active);
                let rest = self.rest();
                Ok(match running {
                    Some(_) => ControlFlow::Continue(rest),
                    None => ControlFlow::Break(rest),
                })
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub fn logs(&self, container: &str, selection: Selection) -> impl futures::Stream<Item = Result<Line, DockerError>> + Send + use<> {
        subscribe(self, Logs { container: container.to_owned(), selection, position: None, repeated: None, partial: BTreeMap::new() })
    }
}

#[must_use]
pub fn text(line: &[u8]) -> String { String::from_utf8_lossy(line).lines().collect() }

fn records(frames: impl futures::Stream<Item = Result<LogOutput, Error>> + Send + 'static, container: String) -> BoxStream<'static, Result<Record, DockerError>> {
    let mut terminal = LineBuffer::default();
    let subject = container.clone();
    let frames = frames.map_err(move |source| DockerError::operation("read the output of container", &subject)(source)).map_ok(Some).chain(stream::once(ready(Ok(None))));
    let read = frames.map_ok(move |frame| {
        let records = match frame {
            Some(LogOutput::StdOut { message }) => vec![Record::read(&container, Stream::Stdout, &message)],
            Some(LogOutput::StdErr { message }) => vec![Record::read(&container, Stream::Stderr, &message)],
            Some(LogOutput::Console { message }) => terminal.push(&message).iter().map(|line| Record::of_terminal(&container, line)).collect(),
            Some(LogOutput::StdIn { .. }) => Vec::new(),
            None => terminal.finish().iter().map(|line| Record::of_terminal(&container, line)).collect(),
        };
        stream::iter(records)
    });
    read.try_flatten().boxed()
}
