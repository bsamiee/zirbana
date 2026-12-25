use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::Deserialize;
use zirbana_jobs::{DeadLetterCause, ErrorCode, Operation, OperationKind, Outcome, PositiveDuration, Replay};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ATTEMPTS: NonZero<u32> = NonZero::new(2).unwrap();
pub(crate) const BACKOFF: Duration = Duration::from_mins(1);
const PARTITION: usize = 4;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub struct Counts {
    pub ready: usize,
    pub delayed: usize,
    pub leased: usize,
    pub suspended: usize,
    pub dead: usize,
    pub position: usize,
    pub lag: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum State {
    Waiting,
    Held { delivery: String, replayed: usize },
    Done { delivery: String },
    Cancelled,
    Dead(DeadLetterCause),
}

#[derive(Debug, Clone)]
pub(crate) struct Step {
    pub(crate) operation: Operation,
    deadline: Option<Duration>,
    result: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Job {
    pub(crate) number: u32,
    pub(crate) id: Option<String>,
    pub(crate) enqueued: Option<Timestamp>,
    pub(crate) key: Option<&'static str>,
    pub(crate) position: Option<usize>,
    pub(crate) due: Duration,
    pub(crate) attempt: u32,
    pub(crate) steps: Vec<Step>,
    pub(crate) state: State,
}

impl Job {
    pub(crate) const fn new(number: u32, key: Option<&'static str>, due: Duration) -> Self {
        Self { number, id: None, enqueued: None, key, position: None, due, attempt: 0, steps: Vec::new(), state: State::Waiting }
    }

    pub(crate) const fn is_open(&self) -> bool { matches!(self.state, State::Waiting | State::Held { .. }) }

    pub(crate) const fn has_unread_steps(&self) -> bool { matches!(self.state, State::Held { replayed, .. } if self.steps.len() > replayed) }

    fn suspends_on(&self, is_awaited: impl Fn(&Step) -> bool) -> bool {
        self.state == State::Waiting && self.steps.iter().any(|step| step.result.is_none() && step.operation.kind != OperationKind::Step && is_awaited(step))
    }

    pub(crate) fn origin(&self) -> Option<i64> { self.position.and_then(|position| i64::try_from(position).ok()) }

    fn returned(&mut self, due: Duration) { (self.state, self.due) = (State::Waiting, due); }

    pub(crate) fn released(&mut self, due: Duration) {
        self.attempt -= 1;
        self.returned(due);
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Model {
    pub(crate) now: Duration,
    pub(crate) jobs: Vec<Job>,
    signals: BTreeMap<&'static str, (Duration, u32)>,
    pub(crate) log: Vec<(u32, Option<&'static str>)>,
    group: Option<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Model {
    pub(crate) fn open(&self) -> impl Iterator<Item = &Job> { self.jobs.iter().filter(|job| job.is_open()) }

    pub(crate) fn job(&mut self, number: u32) -> Option<&mut Job> { self.jobs.iter_mut().find(|job| job.number == number) }

    pub(crate) fn holder(&mut self, delivery: &str) -> Option<&mut Job> { self.jobs.iter_mut().find(|job| matches!(&job.state, State::Held { delivery: held, .. } if held == delivery)) }

    pub(crate) fn is_done(&self, delivery: &str) -> bool { self.jobs.iter().any(|job| matches!(&job.state, State::Done { delivery: done } if done == delivery)) }

    fn is_blocked(&self, job: &Job) -> bool { job.position.is_some() && job.key.is_some() && self.open().any(|earlier| earlier.key == job.key && earlier.position < job.position) }

    fn finished_through(&self) -> usize { self.open().filter_map(|job| job.position).min().or(self.group).unwrap_or_default() }

    fn feed(&mut self) -> bool {
        let position = *self.group.get_or_insert_default();
        let Some(&(number, key)) = self.log.get(position).filter(|_| position - self.finished_through().min(position) < PARTITION) else { return false };
        let fed = Job { position: Some(position), ..Job::new(number, key, self.now) };
        match self.job(number) {
            Some(former) if former.is_open() => {}
            Some(former) => *former = Job { id: former.id.clone(), enqueued: former.enqueued, ..fed },
            None => self.jobs.push(fed),
        }
        self.group = Some(position + 1);
        true
    }

    pub(crate) fn lease(&mut self, is_stream: bool, scan: usize) -> Vec<u32> {
        loop {
            let mut ready = self.open().filter(|job| job.due <= self.now && !self.is_blocked(job)).map(|job| (job.due, job.number, job.attempt >= ATTEMPTS.get())).collect::<Vec<_>>();
            ready.sort_unstable();
            ready.truncate(scan);
            let (spent, live) = ready.into_iter().partition::<Vec<_>, _>(|(.., is_spent)| *is_spent);
            for (_, number, _) in &spent {
                self.job(*number).into_iter().for_each(|job| job.state = State::Dead(DeadLetterCause::Attempts));
            }
            let first = live.first().map(|(due, ..)| *due);
            if first.is_some() || !(is_stream && self.feed()) && spent.is_empty() {
                break live.into_iter().filter(|(due, ..)| is_stream || Some(*due) == first).map(|(_, number, _)| number).collect();
            }
        }
    }

    pub(crate) fn settle(&mut self, delivery: &str, outcome: Outcome) -> Result<(), ErrorCode> {
        let now = self.now;
        if outcome == Outcome::Completed && self.is_done(delivery) {
            return Ok(());
        }
        let job = self.holder(delivery).ok_or(ErrorCode::LeaseExpired)?;
        let is_refused = outcome == Outcome::Completed && job.has_unread_steps();
        match outcome {
            Outcome::Completed if is_refused => job.state = State::Dead(DeadLetterCause::Diverged),
            Outcome::Completed => job.state = State::Done { delivery: delivery.to_owned() },
            Outcome::Failed => job.state = State::Dead(DeadLetterCause::Failed),
            Outcome::Diverged => job.state = State::Dead(DeadLetterCause::Diverged),
            Outcome::Retry { .. } if job.attempt >= ATTEMPTS.get() => job.state = State::Dead(DeadLetterCause::Attempts),
            Outcome::Retry { delay } => job.returned(now + delay.map_or(BACKOFF, PositiveDuration::get)),
        }
        (!is_refused).then_some(()).ok_or(ErrorCode::NonDeterministic)
    }

    pub(crate) fn operate(&mut self, delivery: &str, operation: &Operation, delay: Duration, result: Option<String>) -> Result<Option<String>, ErrorCode> {
        let (now, signal) = (self.now, self.signals.get(operation.name.as_str()).copied());
        let job = self.holder(delivery).ok_or(ErrorCode::LeaseExpired)?;
        let State::Held { replayed, .. } = &mut job.state else { return Err(ErrorCode::LeaseExpired) };
        let place = *replayed;
        if job.steps.get(place).is_some_and(|met| met.operation != *operation) {
            job.state = State::Dead(DeadLetterCause::Diverged);
            return Err(ErrorCode::NonDeterministic);
        }
        if job.steps.len() == place {
            job.steps.push(Step { operation: operation.clone(), deadline: (operation.kind != OperationKind::Step).then_some(now + delay), result: None });
        }
        let Some(step) = job.steps.get_mut(place) else { return Err(ErrorCode::NonDeterministic) };
        let is_past = step.deadline.is_some_and(|deadline| deadline <= now);
        let read = step.result.take().or_else(|| match operation.kind {
            OperationKind::Step => result,
            OperationKind::Sleep => is_past.then(|| "true".to_owned()),
            OperationKind::Wait => signal.filter(|(sent, _)| step.deadline >= Some(*sent)).map(|(_, payload)| payload.to_string()).or_else(|| is_past.then(|| "timeout".to_owned())),
        });
        step.result.clone_from(&read);
        match (&read, step.deadline) {
            (Some(_), _) => *replayed = place + 1,
            (None, Some(deadline)) => job.released(deadline.max(now)),
            (None, None) => {}
        }
        Ok(read)
    }

    pub(crate) fn signal(&mut self, name: &'static str, payload: u32) -> usize {
        let now = self.now;
        if self.signals.contains_key(name) {
            return 0;
        }
        self.signals.insert(name, (now, payload));
        let is_awaited = |step: &Step| step.operation.kind == OperationKind::Wait && step.operation.name == name && step.deadline >= Some(now);
        self.jobs.iter_mut().filter(|job| job.due > now && job.suspends_on(is_awaited)).map(|job| job.due = now).count()
    }

    pub(crate) fn replay(&mut self, number: u32) -> Replay {
        let now = self.now;
        let Some((key, position)) = self.job(number).filter(|job| matches!(job.state, State::Dead(_))).map(|job| (job.key, job.position)) else { return Replay::Unavailable };
        if position.is_none() && key.is_some() && self.open().any(|job| job.key == key) {
            return Replay::KeyInUse;
        }
        self.job(number).into_iter().for_each(|job| {
            job.attempt = 0;
            job.returned(now);
        });
        Replay::Queued
    }

    pub(crate) fn move_group(&mut self, to: Option<u64>) -> bool {
        let now = self.now;
        if self.group.is_none() || self.open().any(|job| matches!(job.state, State::Held { .. }) && job.due > now) {
            return false;
        }
        self.jobs.retain(|job| to.is_some() && !job.is_open());
        self.group = to.map(|position| if position == u64::MAX { self.log.len() } else { usize::try_from(position).unwrap_or(usize::MAX) });
        true
    }

    pub(crate) fn counts(&self, is_stream: bool) -> Counts {
        let (ready, later) = self.open().partition::<Vec<_>, _>(|job| job.due <= self.now);
        let leased = later.iter().filter(|job| matches!(job.state, State::Held { .. })).count();
        if is_stream {
            let lag = self.group.map_or(0, |group| self.log.len().saturating_sub(group) + ready.len() + later.len());
            return Counts { leased, position: self.finished_through(), lag, ..Counts::default() };
        }
        let suspended = later.iter().filter(|job| job.suspends_on(|_| true)).count();
        let dead = self.jobs.iter().filter(|job| matches!(job.state, State::Dead(_))).count();
        Counts { ready: ready.len(), delayed: later.len() - leased - suspended, leased, suspended, dead, ..Counts::default() }
    }
}
