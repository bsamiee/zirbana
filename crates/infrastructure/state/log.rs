use core::future::ready;
use core::marker::PhantomData;

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{FutureExt, Stream, StreamExt, TryStreamExt, stream};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::environment::{Environment, MAX_CONCURRENT_REQUESTS};
use crate::journal::{Entry, Journal, Writer};
use crate::records::{Address, Value};
use crate::{claim::Claim, encryption::DataKey, errors::StateFailure, store::decode};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Segment {
    id: Uuid,
    first: u64,
    key: DataKey,
}

impl Segment {
    fn open(self, environment: Environment) -> Batches {
        let folder = environment.attachments().join(self.id.to_string());
        Batches { journal: Journal::new(environment, folder), key: self.key }
    }

    async fn batches(self, environment: Environment, until: Option<u64>, after: u64) -> Result<(Batches, Vec<(u64, Option<u64>)>), StateFailure> {
        let from = self.first.max(after.saturating_add(1));
        let batches = self.open(environment);
        let positions = batches.journal.positions().await?;
        let start = match positions.range(..=from).next_back() {
            Some(&start) => start,
            None if until.is_none() && positions.is_empty() => from,
            None => return Err(batches.altered(from)),
        };
        let stored = positions.range(start..until.unwrap_or(u64::MAX)).copied().collect::<Vec<_>>();
        let following = stored.iter().copied().skip(1).map(Some).chain([until]).collect::<Vec<_>>();
        Ok((batches, stored.into_iter().zip(following).collect()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
enum Tail {
    Closed { end: u64 },
    Open(Segment),
}

impl Tail {
    const fn first(&self) -> u64 {
        match self {
            Self::Closed { end } => *end + 1,
            Self::Open(segment) => segment.first,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "", deny_unknown_fields)]
pub struct Log<E> {
    segments: Vec<Segment>,
    tail: Tail,
    #[serde(skip)]
    events: PhantomData<fn() -> E>,
}

impl<E> Default for Log<E> {
    fn default() -> Self { Self { segments: Vec::new(), tail: Tail::Closed { end: 0 }, events: PhantomData } }
}

impl<E> Log<E> {
    #[must_use]
    pub const fn end(&self) -> Option<u64> {
        match &self.tail {
            Tail::Closed { end } => Some(*end),
            Tail::Open(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
struct Batches {
    journal: Journal,
    key: DataKey,
}

impl Batches {
    fn altered(&self, position: u64) -> StateFailure { StateFailure::altered(format_args!("`{}` of {}", self.journal.entry(position), self.journal.environment.store)) }

    fn seal<E: Serialize>(&self, position: u64, events: &[E]) -> Result<Bytes, StateFailure> { Ok(self.key.seal(&position.to_be_bytes(), serde_json::to_vec(events)?)?.into()) }

    fn unsealed<E: DeserializeOwned>(&self, position: u64, contents: &Bytes) -> Result<Vec<E>, StateFailure> {
        let opened = self.key.open(&position.to_be_bytes(), contents).ok_or_else(|| self.altered(position))?;
        decode(&*self.journal.environment.store, &self.journal.entry(position), &opened)
    }

    fn after(&self, position: u64, contents: &Bytes) -> Result<u64, StateFailure> { Ok(following(position, &self.unsealed::<IgnoredAny>(position, contents)?)) }

    async fn read<E: Value>(self, position: u64, next: Option<u64>) -> Result<Vec<(u64, E)>, StateFailure> {
        let contents = self.journal.read(position).await?;
        let events = contents.map(|contents| self.unsealed::<E>(position, &contents)).transpose()?.unwrap_or_default();
        next.is_none_or(|next| following(position, &events) == next).ok_or_else(|| self.altered(position))?;
        Ok((position..).zip(events).collect())
    }
}

#[derive(derive_more::Debug)]
pub struct Appender<'claim, E> {
    #[debug(skip)]
    confirm: Box<dyn Fn() -> BoxFuture<'claim, Result<(), StateFailure>> + Send + Sync + 'claim>,
    batches: Batches,
    writer: Writer<()>,
    events: PhantomData<fn(E)>,
}

impl<E: Value> Appender<'_, E> {
    pub async fn append(&mut self, events: &[E]) -> Result<u64, StateFailure> {
        self.writer.settle().await?;
        if !events.is_empty() {
            let position = self.writer.position();
            self.writer.stage(Entry { contents: self.batches.seal(position, events)?, after: following(position, events), outcome: () });
            self.writer.settle().await?;
        }
        (self.confirm)().await?;
        Ok(self.writer.position() - 1)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<A: Address, V: Value> Claim<A, V> {
    pub async fn extend<E: Value>(&self, log: Log<E>) -> Result<(Log<E>, Appender<'_, E>), StateFailure> {
        let closed = self.close(log).await?;
        let segment = Segment { id: Uuid::new_v4(), first: closed.tail.first(), key: DataKey::generate() };
        let batches = segment.clone().open(self.environment.clone());
        let writer = Writer::new(batches.journal.clone(), segment.first);
        let appender = Appender { confirm: Box::new(move || self.require_current().boxed()), batches, writer, events: PhantomData };
        Ok((Log { tail: Tail::Open(segment), ..closed }, appender))
    }

    pub async fn close<E: Value>(&self, log: Log<E>) -> Result<Log<E>, StateFailure> {
        self.require_current().await?;
        let Log { mut segments, tail, events } = log;
        let end = match tail {
            Tail::Closed { end } => end,
            Tail::Open(segment) => {
                let batches = segment.clone().open(self.environment.clone());
                let next = batches.journal.close(segment.first, |position, contents| batches.after(position, contents)).await?;
                segments.extend((next > segment.first).then_some(segment));
                next - 1
            }
        };
        Ok(Log { segments, tail: Tail::Closed { end }, events })
    }
}

impl Environment {
    pub async fn last<E: Value>(&self, log: &Log<E>) -> Result<u64, StateFailure> {
        match &log.tail {
            Tail::Closed { end } => Ok(*end),
            Tail::Open(segment) => {
                let batches = segment.clone().open(self.clone());
                let position = batches.journal.positions().await?.last().copied().unwrap_or(segment.first);
                let next = batches.journal.read(position).await?.map_or(Ok(position), |contents| batches.after(position, &contents))?;
                Ok(next - 1)
            }
        }
    }

    pub fn events<E: Value>(&self, log: &Log<E>, after: u64) -> impl Stream<Item = Result<(u64, E), StateFailure>> + Send + use<E> {
        let open = match &log.tail {
            Tail::Closed { .. } => None,
            Tail::Open(segment) => Some((segment.clone(), None)),
        };
        let ends = log.segments.iter().skip(1).map(|next| next.first).chain([log.tail.first()]);
        let closed = log.segments.iter().cloned().zip(ends).filter(|(_, until)| *until > after.saturating_add(1)).map(|(segment, until)| (segment, Some(until)));
        let (segments, environment) = (closed.chain(open).collect::<Vec<_>>(), self.clone());
        stream::iter(segments)
            .then(move |(segment, until)| segment.batches(environment.clone(), until, after))
            .map_ok(|(batches, positions)| stream::iter(positions).map(move |(position, next)| batches.clone().read::<E>(position, next)).buffered(MAX_CONCURRENT_REQUESTS))
            .try_flatten()
            .map_ok(|batch| stream::iter(batch).map(Ok::<_, StateFailure>))
            .try_flatten()
            .try_filter(move |(sequence, _)| ready(*sequence > after))
    }
}

const fn following<T>(position: u64, events: &[T]) -> u64 { position + events.len() as u64 }
