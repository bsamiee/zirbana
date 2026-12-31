use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};
use std::error::Report;
use std::sync::{Arc, nonpoison::Mutex};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana_terminal::console::OutputStream;

use crate::output::LineBuffer;

// --- [TYPES] ---------------------------------------------------------------------------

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
}
