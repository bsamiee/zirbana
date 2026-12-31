use core::error::Error;
use core::future::ready;
use core::ops::ControlFlow;
use core::{mem, time::Duration};
use std::collections::BTreeMap;
use std::error::Report;

use futures::stream::{self, BoxStream, Stream, StreamExt, TryStreamExt};
use jiff::Timestamp;
use tokio::time::{sleep, timeout};

use crate::console::OutputStream;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub at: Timestamp,
    pub stream: OutputStream,
    pub bytes: Vec<u8>,
}

impl Line {
    pub fn text(&self) -> String { String::from_utf8_lossy(&self.bytes).lines().collect() }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    pub since: Option<Timestamp> = None,
    pub until: Option<Timestamp> = None,
    pub tail: Option<usize> = None,
    pub follow: bool = false,
}

impl Selection {
    pub fn read<L: Log>(self, log: L) -> impl Stream<Item = Result<Line, L::Error>> + Send {
        let reading = Reading {
            log,
            selection: Self { follow: self.follow && !self.left().is_zero(), ..self },
            records: None,
            opening: Opening::First,
            position: None,
            parts: BTreeMap::new(),
            pause: Duration::ZERO,
        };
        stream::try_unfold(Some(reading), Reading::next).map_ok(|lines| stream::iter(lines).map(Ok)).try_flatten()
    }

    pub fn left(&self) -> Duration { self.until.filter(|_| self.follow).map_or(Duration::MAX, |until| Duration::try_from(until.duration_since(Timestamp::now())).unwrap_or_default()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opening {
    First,
    Ended,
    Lost,
}

pub trait Log: Send + 'static {
    type Error: Error + Send;

    fn open(&mut self, opening: Opening, unread: Selection) -> impl Future<Output = Result<Option<BoxStream<'static, Result<Line, Self::Error>>>, Self::Error>> + Send;

    fn is_lost(&self, failure: &Self::Error) -> bool;
}

#[derive(Debug, Clone, Copy)]
struct Position {
    at: Timestamp,
    records: usize,
}

struct Reading<L: Log> {
    log: L,
    selection: Selection,
    records: Option<BoxStream<'static, Result<Line, L::Error>>>,
    opening: Opening,
    position: Option<Position>,
    parts: BTreeMap<OutputStream, Line>,
    pause: Duration,
}

impl<L: Log> Reading<L> {
    async fn next(reading: Option<Self>) -> Result<Option<(Vec<Line>, Option<Self>)>, L::Error> {
        const LATENCY: Duration = Duration::from_secs(1);
        let Some(mut reading) = reading else { return Ok(None) };
        loop {
            match timeout(reading.selection.left().saturating_add(LATENCY), reading.receive()).await {
                Ok(Ok(ControlFlow::Continue(record))) => {
                    let lines = reading.join(record);
                    if !lines.is_empty() {
                        break Ok(Some((lines, Some(reading))));
                    }
                }
                Ok(Ok(ControlFlow::Break(()))) | Err(_) => break Ok(Some((reading.join(None), None))),
                Ok(Err(failure)) if reading.log.is_lost(&failure) => {
                    tracing::debug!(error = %Report::new(failure), "lost a log, opening it again");
                    (reading.records, reading.opening) = (None, Opening::Lost);
                }
                Ok(Err(failure)) => break Err(failure),
            }
        }
    }

    async fn receive(&mut self) -> Result<ControlFlow<(), Option<Line>>, L::Error> {
        let Selection { since, until, .. } = self.selection;
        let records = match &mut self.records {
            Some(records) => records,
            closed => {
                let pause = self.pause;
                self.pause = pause.saturating_mul(2).clamp(Duration::from_millis(10), Duration::from_secs(1));
                sleep(pause).await;
                let unread = Selection { since: self.position.map(|position| position.at).or(since), tail: self.selection.tail.filter(|_| self.position.is_none()), ..self.selection };
                let Some(records) = self.log.open(self.opening, unread).await? else { return Ok(ControlFlow::Break(())) };
                closed.insert(match self.position {
                    None => records,
                    Some(Position { at, records: count }) => {
                        let mut received = 0..count;
                        let begun = records.try_skip_while(move |record| ready(Ok(record.at < at)));
                        begun.try_skip_while(move |record| ready(Ok(received.next().is_some() && record.at <= at))).boxed()
                    }
                })
            }
        };
        while let Some(record) = records.try_next().await? {
            self.pause = Duration::ZERO;
            self.position = Some(match self.position {
                Some(Position { at, records }) if record.at <= at => Position { at, records: records + 1 },
                Some(_) | None => Position { at: record.at, records: 1 },
            });
            match (since.is_some_and(|since| record.at < since), until.is_some_and(|until| record.at > until)) {
                (false, false) => return Ok(ControlFlow::Continue(Some(record))),
                (_, true) if self.parts.is_empty() => return Ok(ControlFlow::Break(())),
                (true, _) | (_, true) => (),
            }
        }
        (self.records, self.opening) = (None, Opening::Ended);
        Ok(ControlFlow::Continue(None))
    }

    fn join(&mut self, record: Option<Line>) -> Vec<Line> {
        let Some(record) = record else { return mem::take(&mut self.parts).into_values().collect() };
        let line = self.parts.entry(record.stream).or_insert(Line { bytes: Vec::new(), ..record });
        line.bytes.extend(record.bytes);
        self.parts.extract_if(.., |_, line| line.bytes.ends_with(b"\n")).map(|(_, line)| line).collect()
    }
}
