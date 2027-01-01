use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};
use std::error::Report;
use std::sync::{Arc, nonpoison::Mutex};

use bytesize::ByteSize;
use jiff::{SignedDuration, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana_terminal::console::OutputStream;

use crate::containers::logs::LineBuffer;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EVENTS]

pub type Observer = Arc<dyn Fn(Progress) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Progress {
    pub step: Step,
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Step {
    pub id: String,
    pub name: String,
    pub parent: Option<String>,
}

impl Step {
    pub fn new(name: &str) -> Self { Self { id: name.to_owned(), name: name.to_owned(), parent: None } }
    pub fn part(&self, id: &str, name: &str) -> Self { Self { id: format!("{}/{id}", self.id), name: name.to_owned(), parent: Some(self.id.clone()) } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Event {
    Started,
    Advanced { done: u64, total: Option<NonZero<u64>> },
    Output { stream: OutputStream, text: String },
    Warning { text: String, url: Option<String> },
    Completed { cached: bool },
    Failed { reason: String },
}

impl Event {
    pub fn advanced(done: i64, total: i64) -> Self { Self::Advanced { done: done.max(0).cast_unsigned(), total: NonZero::new(total.max(0).cast_unsigned()) } }

    const fn is_ending(&self) -> bool { matches!(self, Self::Completed { .. } | Self::Failed { .. }) }

    fn is_news(&self, earlier: Option<&Self>) -> bool {
        match (earlier, self) {
            (None, _) | (_, Self::Output { .. } | Self::Warning { .. }) => true,
            (Some(Self::Started | Self::Advanced { .. }), Self::Started)
            | (Some(Self::Completed { .. } | Self::Failed { .. }), Self::Advanced { .. })
            | (Some(Self::Completed { .. }), Self::Completed { .. }) => false,
            (Some(earlier), event) => earlier != event,
        }
    }
}

impl<T, E: core::error::Error> From<&Result<T, E>> for Event {
    fn from(outcome: &Result<T, E>) -> Self {
        match outcome {
            Ok(_) => Self::Completed { cached: false },
            Err(failure) => Self::Failed { reason: Report::new(failure).to_string() },
        }
    }
}

// --- [ACTIVITIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{step}{}", transfer.map_or_default(|transfer| format!(" {transfer}")))]
pub struct Activity {
    pub step: String,
    pub transfer: Option<Transfer>,
    #[schemars(with = "String")]
    pub since: Timestamp,
}

impl Activity {
    pub fn position(&self, parts: u64) -> (String, Option<u64>) {
        (self.step.clone(), self.transfer.and_then(|transfer| transfer.done_bytes.checked_mul(parts)?.checked_div(transfer.total_bytes?.get())))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{}{}", ByteSize(*done_bytes), total_bytes.map_or_default(|total| format!(" of {}", ByteSize(total.get()))))]
#[expect(clippy::struct_field_names, reason = "Programs read both numbers from JSON, where only the name can hold the unit")]
pub struct Transfer {
    pub done_bytes: u64,
    pub total_bytes: Option<NonZero<u64>>,
}

#[derive(Debug, Default)]
pub struct Steps {
    running: Vec<RunningStep>,
    reported: Option<(Activity, Timestamp)>,
}

impl Steps {
    pub fn activity(&self) -> Option<&Activity> { self.reported.as_ref().map(|(activity, _)| activity) }

    pub fn advance(&mut self, Progress { step, event }: Progress, at: Timestamp) -> bool {
        const INTERVAL: SignedDuration = SignedDuration::from_millis(100);
        let whole = step.parent.as_ref().filter(|parent| step.id == format!("{parent}/{}", step.name));
        let transfers = self.running.iter_mut().find(|running| running.step.id == *whole.unwrap_or(&step.id)).map(|running| &mut running.transfers);
        match event {
            Event::Started if whole.is_none() => self.running.push(RunningStep { step, since: at, transfers: BTreeMap::new() }),
            Event::Completed { .. } | Event::Failed { .. } if whole.is_none() => self.running.retain(|running| running.step.id != step.id && running.step.parent.as_ref() != Some(&step.id)),
            Event::Advanced { done, total } => transfers.into_iter().for_each(|parts| _ = parts.insert(step.id.clone(), Transfer { done_bytes: done, total_bytes: total })),
            Event::Completed { .. } => {
                let part = transfers.and_then(|parts| parts.get_mut(&step.id));
                part.into_iter().for_each(|part| part.done_bytes = part.total_bytes.map_or(part.done_bytes, NonZero::get));
            }
            Event::Started | Event::Failed { .. } | Event::Output { .. } | Event::Warning { .. } => (),
        }
        let part = |whole: &RunningStep| self.running.iter().find(|running| running.step.parent.as_ref() == Some(&whole.step.id));
        let next = self.running.first().map(|whole| part(whole).unwrap_or(whole).activity());
        let is_due = match (&self.reported, &next) {
            (Some((reported, last)), Some(next)) => reported.step != next.step || reported != next && at.duration_since(*last) >= INTERVAL,
            (None, None) => false,
            (Some(_), None) | (None, Some(_)) => true,
        };
        if is_due {
            self.reported = next.map(|activity| (activity, at));
        }
        is_due
    }
}

#[derive(Debug)]
struct RunningStep {
    step: Step,
    since: Timestamp,
    transfers: BTreeMap<String, Transfer>,
}

impl RunningStep {
    fn activity(&self) -> Activity {
        let done_bytes = self.transfers.values().map(|transfer| transfer.done_bytes).sum();
        let total_bytes = self.transfers.values().map(|transfer| transfer.total_bytes.map(NonZero::get)).sum::<Option<u64>>().and_then(NonZero::new);
        Activity { step: self.step.name.clone(), transfer: (!self.transfers.is_empty()).then_some(Transfer { done_bytes, total_bytes }), since: self.since }
    }
}

// --- [REPORTERS]

#[derive(derive_more::Debug)]
pub struct Reporter {
    #[debug(skip)]
    observer: Option<Observer>,
    latest: Mutex<HashMap<String, Event>>,
    unfinished: Mutex<BTreeMap<(String, OutputStream), (Step, LineBuffer)>>,
}

impl Reporter {
    pub fn new(observer: Option<Observer>) -> Self { Self { observer, latest: Mutex::default(), unfinished: Mutex::default() } }

    pub fn print(&self, step: &Step, stream: OutputStream, bytes: &[u8]) {
        let lines = self.unfinished.lock().entry((step.id.clone(), stream)).or_insert_with(|| (step.clone(), LineBuffer::default())).1.push(bytes);
        lines.iter().for_each(|line| self.line(step, stream, line));
    }

    pub fn report(&self, step: &Step, event: Event) {
        event.is_ending().then(|| self.finish(step));
        let Some(observer) = &self.observer else { return };
        let news = {
            let mut latest = self.latest.lock();
            let earlier = latest.get(&step.id);
            let begun = (earlier.is_none() && event != Event::Started).then_some(Event::Started);
            let news = event.is_news(earlier).then_some(event);
            let state = news.clone().filter(|event| !matches!(event, Event::Output { .. } | Event::Warning { .. })).or_else(|| begun.clone());
            latest.extend(state.map(|state| (step.id.clone(), state)));
            [begun, news]
        };
        news.into_iter().flatten().for_each(|event| observer(Progress { step: step.clone(), event }));
    }

    fn line(&self, step: &Step, stream: OutputStream, line: &[u8]) {
        let text = String::from_utf8_lossy(line).lines().collect::<String>();
        tracing::info!(step = step.name, %stream, "{text}");
        self.report(step, Event::Output { stream, text });
    }

    fn finish(&self, step: &Step) {
        let parts = format!("{}/", step.id);
        let unfinished = self.unfinished.lock().extract_if(.., |(id, _), _| *id == step.id || id.starts_with(&parts)).collect::<Vec<_>>();
        for ((_, stream), (printing, mut buffer)) in unfinished {
            buffer.finish().iter().for_each(|line| self.line(&printing, stream, line));
        }
    }
}
