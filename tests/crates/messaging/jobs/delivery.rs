use core::fmt::{Debug, Display};
use core::mem::{replace, take};
use core::{num::NonZero, time::Duration};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, any, prop_oneof};
use proptest::sample::{Index, select};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_jobs::{
    DeadLetter, DeadLetterCause, Delivery, ErrorCode, GroupChange, JobStatus, JobsError, Lease, NewJob, Occurrence, Operation, Outcome, Pause, PositiveDuration, Replay, RetryPolicy, SignalResult,
    StepError, Worker, WorkerActivity, WorkerConfig,
};

use crate::{Counts, Failed, Store, work};

// --- [VALUES] --------------------------------------------------------------------------

const TICK: Duration = Duration::from_millis(1);
const TIME_STEP: Duration = Duration::from_secs(30);
const LEASE: Duration = Duration::from_hours(24);
const ATTEMPTS: NonZero<u32> = NonZero::new(2).unwrap();
const BACKOFF: Duration = Duration::from_mins(1);
const PARTITION_SIZE: usize = 4;
const LIMIT: Duration = Duration::from_secs(20);
const OPERATION_NAMES: &[&str] = &["paid", "packed"];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COMMANDS]

#[derive(Debug, Clone)]
pub enum Command {
    Send { key: Option<&'static str>, delay: u32, deadline: Option<u32> },
    Take { worker: usize },
    Settle { lease: Leased, outcome: Outcome },
    Drop { lease: Leased },
    Operate { lease: Leased, operation: Operation, is_replaying: bool, has_result: bool },
    Signal { name: &'static str },
    Replay { letter: Index },
    Cancel { job: Index },
    Complete { lease: Leased },
    MoveGroup { to: Option<u64> },
    Pass { steps: u32 },
    Lapse,
    Stop { worker: usize },
    Maintain,
}

#[derive(Debug, Clone, Copy)]
pub enum Leased {
    InHand(Index),
    Ever(Index),
}

// --- [STATE]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Waiting,
    Held {
        delivery: Uuid,
    },
    Done {
        delivery: Uuid,
    },
    Cancelled,
    Dead(DeadLetterCause),
}

#[derive(Debug, Clone)]
struct Step {
    operation: Operation,
    number: u32,
    delivery: Uuid,
    deadline: Option<Duration>,
    result: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct Job {
    number: u32,
    id: Option<Uuid>,
    key: Option<&'static str>,
    position: Option<usize>,
    due: Duration,
    lifetime: Option<Duration>,
    deadline: Option<Duration>,
    attempt: u32,
    steps: Vec<Step>,
    state: State,
    was_suspended: bool,
}

impl Job {
    const fn is_open(&self) -> bool { matches!(self.state, State::Waiting | State::Held { .. }) }

    fn is_suspended(&self) -> bool { self.state == State::Waiting && self.was_suspended }

    fn is_suspended_for(&self, signal: &str, now: Duration) -> bool {
        let is_awaited = |step: &Step| step.result.is_none() && matches!(&step.operation, Operation::Wait { name, .. } if name == signal) && step.deadline >= Some(now);
        self.state == State::Waiting && self.due > now && self.steps.iter().any(is_awaited)
    }

    fn has_unread_steps(&self, delivery: Uuid) -> bool { self.steps.iter().any(|step| step.delivery != delivery || step.result.is_none()) }

    fn settle(&mut self, outcome: &Outcome, now: Duration) -> Result<(), ErrorCode> {
        let State::Held { delivery } = self.state else { return Err(ErrorCode::LeaseExpired) };
        match outcome {
            Outcome::Completed if self.has_unread_steps(delivery) => {
                self.state = State::Dead(DeadLetterCause::Diverged);
                return Err(ErrorCode::NonDeterministic);
            }
            Outcome::Completed => self.state = State::Done { delivery },
            Outcome::Failed { .. } => self.state = State::Dead(DeadLetterCause::Failed),
            Outcome::Diverged => self.state = State::Dead(DeadLetterCause::Diverged),
            Outcome::Retry { .. } if self.is_past(now) => self.state = State::Dead(DeadLetterCause::Expired),
            Outcome::Retry { .. } if self.attempt >= ATTEMPTS.get() => self.state = State::Dead(DeadLetterCause::Attempts),
            Outcome::Retry { delay, .. } => self.requeue(now + delay.unwrap_or(BACKOFF)),
        }
        Ok(())
    }

    fn is_past(&self, now: Duration) -> bool { self.deadline.is_some_and(|deadline| deadline <= now) }

    fn requeue(&mut self, due: Duration) { (self.state, self.due, self.was_suspended) = (State::Waiting, self.deadline.map_or(due, |deadline| deadline.min(due)), false); }

    fn release(&mut self, due: Duration) {
        self.attempt -= 1;
        self.requeue(due);
    }
}

#[derive(Debug, Clone, Default)]
struct Model {
    now: Duration,
    jobs: Vec<Job>,
    signals: BTreeMap<&'static str, (Duration, u32)>,
    log: Vec<(u32, Option<&'static str>)>,
    group: Option<usize>,
}

impl Model {
    fn open(&self) -> impl Iterator<Item = &Job> { self.jobs.iter().filter(|job| job.is_open()) }

    fn is_blocked(&self, job: &Job) -> bool {
        let is_ahead = |other: &Job| matches!(other.state, State::Held { .. }) || other.position < job.position;
        let is_held = matches!(job.state, State::Held { .. });
        !is_held && job.position.is_some() && job.key.is_some() && self.open().any(|other| other.key == job.key && other.position != job.position && is_ahead(other))
    }

    fn job(&mut self, number: u32) -> Option<&mut Job> { self.jobs.iter_mut().find(|job| job.number == number) }

    fn select_job(&self, index: Index) -> Option<(u32, Uuid)> {
        let known = self.jobs.iter().filter_map(|job| Some((job.number, job.id?))).collect::<Vec<_>>();
        (!known.is_empty()).then(|| *index.get(&known))
    }

    fn holder(&mut self, delivery: Uuid) -> Option<&mut Job> { self.jobs.iter_mut().find(|job| job.state == State::Held { delivery }) }

    fn finished_through(&self) -> usize { self.open().filter_map(|job| job.position).min().or(self.group).unwrap_or_default() }

    fn feed(&mut self) -> bool {
        let start = *self.group.get_or_insert_default();
        let end = self.log.len().min(self.finished_through() + PARTITION_SIZE);
        for (position, (number, key)) in self.log.iter().copied().enumerate().take(end).skip(start) {
            let is_behind = key.is_some() && self.jobs.iter().any(|job| job.is_open() && job.key == key);
            let due = if is_behind { Duration::MAX } else { self.now };
            self.jobs.push(Job { number, key, position: Some(position), due, ..Job::default() });
        }
        self.group = Some(end.max(start));
        end > start
    }

    fn expire(&mut self, is_renewed: bool) {
        let now = self.now;
        let is_over = |job: &Job| match job.state {
            State::Held { .. } if is_renewed => job.is_past(now.saturating_sub(TICK)),
            State::Held { .. } => job.is_past(now) && job.due <= now,
            State::Waiting => job.is_past(now),
            State::Done { .. } | State::Cancelled | State::Dead(_) => false,
        };
        self.jobs.iter_mut().filter(|job| is_over(job)).for_each(|job| job.state = State::Dead(DeadLetterCause::Expired));
    }

    fn unblock(&mut self) {
        let now = self.now;
        let freed = self.open().filter(|job| job.due == Duration::MAX && !self.is_blocked(job)).map(|job| job.number).collect::<BTreeSet<_>>();
        self.jobs.iter_mut().filter(|job| freed.contains(&job.number)).for_each(|job| job.due = now);
    }

    fn lease(&mut self, is_stream: bool) -> Vec<u32> {
        loop {
            let mut due = self.open().filter(|job| job.due <= self.now && !self.is_blocked(job)).map(|job| (job.due, job.number)).collect::<Vec<_>>();
            due.sort_unstable();
            match due.first().copied() {
                Some((_, number)) if let Some(spent) = self.job(number).filter(|job| job.attempt >= ATTEMPTS.get()) => {
                    spent.state = State::Dead(DeadLetterCause::Attempts);
                    self.unblock();
                }
                Some((first, _)) => break due.into_iter().take_while(|(at, _)| *at == first).map(|(_, number)| number).collect(),
                None if is_stream && self.feed() => {}
                None => break Vec::new(),
            }
        }
    }

    fn operate(&mut self, delivery: Uuid, operation: &Operation, result: Option<String>) -> Result<Option<String>, ErrorCode> {
        let (now, signal) = (self.now, self.signals.get(operation.name()).copied());
        let job = self.holder(delivery).ok_or(ErrorCode::LeaseExpired)?;
        let passed = job.steps.iter().filter(|step| step.operation.to_string() == operation.to_string() && step.delivery == delivery && step.result.is_some());
        let number = passed.fold(1, |number, _| number + 1);
        let step = match job.steps.iter_mut().find(|step| step.operation.to_string() == operation.to_string() && step.number == number) {
            Some(step) => step,
            None => {
                let deadline = match operation {
                    Operation::Sleep { duration: delay } | Operation::Wait { timeout: delay, .. } => Some(now + *delay),
                    Operation::Step { .. } | Operation::Effect { .. } | Operation::Completion => None,
                };
                job.steps.push_mut(Step { operation: operation.clone(), number, delivery, deadline, result: None })
            }
        };
        step.delivery = delivery;
        let is_past = step.deadline.is_some_and(|deadline| deadline <= now);
        let read = step.result.take().or_else(|| match operation {
            Operation::Step { .. } | Operation::Effect { .. } | Operation::Completion => result,
            Operation::Sleep { .. } => is_past.then(|| "true".to_owned()),
            Operation::Wait { .. } => signal.filter(|(sent, _)| step.deadline >= Some(*sent)).map(|(_, payload)| payload.to_string()).or_else(|| is_past.then(|| "timeout".to_owned())),
        });
        step.result.clone_from(&read);
        let resumes = step.deadline.map(|deadline| deadline.max(now));
        resumes.filter(|_| read.is_none()).into_iter().for_each(|due| {
            job.release(due);
            job.was_suspended = true;
        });
        Ok(read)
    }

    fn signal(&mut self, name: &'static str, payload: u32) -> usize {
        let now = self.now;
        let Entry::Vacant(signal) = self.signals.entry(name) else { return 0 };
        signal.insert((now, payload));
        self.jobs.iter_mut().filter(|job| job.is_suspended_for(name, now)).map(|job| job.due = now).count()
    }

    fn move_group(&mut self, to: Option<u64>) -> GroupChange {
        let target = match to {
            Some(u64::MAX) => Some(self.log.len()),
            position => position.map(|value| usize::try_from(value).unwrap_or(usize::MAX)),
        };
        match self.group {
            None => GroupChange::Absent,
            Some(_) if self.open().any(|job| matches!(job.state, State::Held { .. }) && job.due > self.now) => GroupChange::Busy,
            Some(_) if self.jobs.iter().any(|job| matches!(job.state, State::Dead(_)) && job.position >= target) => GroupChange::HeldDeadLetters,
            Some(_) => {
                self.jobs.retain(|job| !job.is_open() && job.position < target);
                self.group = target;
                GroupChange::Applied
            }
        }
    }

    fn counts(&self, is_stream: bool) -> Counts {
        let count = |of: fn(&Job) -> bool| self.open().filter(|job| job.due > self.now && of(job)).count();
        let held = count(|job| matches!(job.state, State::Held { .. }));
        if is_stream {
            let lag = self.group.map_or(0, |group| self.log.len().saturating_sub(group) + self.open().count());
            return Counts { leased: held, finished_through: self.finished_through(), lag, ..Counts::default() };
        }
        let ready = self.open().filter(|job| job.due <= self.now).count();
        let dead = self.jobs.iter().filter(|job| matches!(job.state, State::Dead(_))).count();
        Counts { ready, delayed: count(|job| job.state == State::Waiting && !job.is_suspended()), leased: held, suspended: count(Job::is_suspended), dead, ..Counts::default() }
    }
}

// --- [DELIVERIES]

#[derive(Debug)]
struct Interrupted;

#[derive(Debug)]
struct Held {
    worker: usize,
    lease: Lease,
    delivery: Option<Delivery<'static>>,
    is_active: bool,
    is_unfinished: bool,
}

impl Held {
    fn resume(&mut self, resumed: Result<(Delivery<'static>, String), Pause>) -> Result<Option<String>, JobsError> {
        match resumed {
            Ok((delivery, result)) => {
                self.delivery = Some(delivery);
                Ok(Some(result))
            }
            Err(Pause::Suspended) => Ok(None),
            Err(Pause::Failed(error)) => Err(error),
        }
    }
}

struct Run<'store, S> {
    store: &'store S,
    model: Model,
    workers: [Worker; 2],
    held: Vec<Held>,
    sent: u32,
}

impl<S: Store> Run<'_, S> {
    fn held(&mut self, chosen: Leased) -> Option<&mut Held> {
        let (index, mut held) = match chosen {
            Leased::InHand(index) => (index, self.held.iter_mut().filter(|held| held.is_active).collect::<Vec<_>>()),
            Leased::Ever(index) => (index, self.held.iter_mut().collect()),
        };
        (!held.is_empty()).then(|| held.swap_remove(index.index(held.len())))
    }

    async fn send(&mut self, key: Option<&'static str>, delay: u32, deadline: Option<u32>) -> Result<(), Failed> {
        self.sent += 1;
        let number = self.sent;
        let length = |steps: u32| PositiveDuration::new(TIME_STEP * steps).filter(|_| !S::IS_STREAM);
        let sending = key.into_iter().fold(NewJob::new(&number)?, |job, key| job.with_key(key.to_owned()));
        let sending = length(delay).into_iter().fold(sending, NewJob::with_delay);
        let lifetime = deadline.and_then(length);
        let id = self.store.send(&lifetime.into_iter().fold(sending, NewJob::with_deadline)).await?;
        if S::IS_STREAM {
            self.model.log.push((number, key));
            return Ok(());
        }
        let (now, holder) = (self.model.now, self.model.open().find(|job| key.is_some() && job.key == key).and_then(|job| job.id));
        let lifetime = lifetime.map(PositiveDuration::get);
        match holder {
            Some(held) => compare(&(id == held), &S::ANSWERS_SENDERS, format_args!("a send of {number} under the key of an open job answers its ID"))?,
            None => {
                let sent = self.model.jobs.push_mut(Job { number, id: Some(id), key, lifetime, deadline: lifetime.map(|length| now + length), ..Job::default() });
                sent.requeue(now + TIME_STEP * delay);
            }
        }
        Ok(())
    }

    async fn take(&mut self, worker: usize) -> Result<(), Failed> {
        let mut leased = self.model.clone();
        let expected = leased.lease(S::IS_STREAM);
        let (Some(client), false) = (self.workers.get(worker), expected.is_empty()) else { return Ok(()) };
        let delivery = timeout(LIMIT, work(client)).await.map_err(|_late| Failed::Unlike(format!("{expected:?} is due, and no worker gets it")))??;
        let envelope = delivery.envelope();
        let number = envelope.decode::<u32>()?;
        compare(&expected.contains(&number), &true, format_args!("{number} is handed over where {expected:?} is next"))?;
        self.model = leased;
        let now = self.model.now;
        if let Some(job) = self.model.job(number) {
            (job.attempt, job.due, job.state) = (job.attempt + 1, now + LEASE, State::Held { delivery: envelope.lease.delivery });
            let id = job.id.get_or_insert(envelope.lease.id);
            let known = (*id, job.attempt, job.position.and_then(|at| i64::try_from(at).ok()));
            compare(&(envelope.lease.id, envelope.lease.attempt.get(), envelope.position), &known, format_args!("the delivery of {number}"))?;
        }
        compare(&self.held.iter().any(|earlier| earlier.lease.delivery == envelope.lease.delivery), &false, format_args!("the attempt of {number} reuses a delivery"))?;
        self.held.push(Held { worker, lease: envelope.lease, delivery: Some(delivery), is_active: true, is_unfinished: false });
        Ok(())
    }

    async fn settle(&mut self, chosen: Leased, outcome: &Outcome) -> Result<(), Failed> {
        let Some(held) = self.held(chosen) else { return Ok(()) };
        let Some(delivery) = held.delivery.take() else { return Ok(()) };
        let (lease, is_active) = (held.lease, take(&mut held.is_active));
        let is_unfinished = held.is_unfinished && *outcome == Outcome::Completed;
        let answer = delivery.complete(outcome.clone()).await;
        let now = self.model.now;
        let is_repeated = is_active && *outcome == Outcome::Completed && self.model.jobs.iter().any(|job| job.state == State::Done { delivery: lease.delivery });
        let expected = match self.model.holder(lease.delivery).filter(|_| is_active) {
            Some(job) if is_unfinished => job.settle(&Outcome::Retry { delay: None, reason: None }, now).and(Err(ErrorCode::InvalidArgument)),
            Some(job) => job.settle(outcome, now),
            None => is_repeated.ok_or(ErrorCode::LeaseExpired),
        };
        compare(&answer.map_err(|error| error.code()), &expected.map_err(Some), format_args!("{outcome:?} of {lease:?}"))
    }

    async fn abandon(&mut self, chosen: Leased) -> Result<(), Failed> {
        let Some(&mut Held { worker, lease, .. }) = self.held(chosen) else { return Ok(()) };
        self.abandon_job(worker, lease.id).await
    }

    async fn abandon_job(&mut self, worker: usize, id: Uuid) -> Result<(), Failed> {
        let held = self.held.iter_mut().filter(|held| (held.worker, held.lease.id) == (worker, id));
        let dropped = held.filter_map(|held| {
            drop(held.delivery.take());
            take(&mut held.is_active).then_some(held.lease.delivery)
        });
        let dropped = dropped.collect::<Vec<_>>();
        let (Some(client), [_, ..]) = (self.workers.get(worker), dropped.as_slice()) else { return Ok(()) };
        let is_gone = |activity: &WorkerActivity| !activity.handling.contains_key(&id) && !activity.settling.contains(&id);
        let ended = timeout(LIMIT, client.activity().wait_for(is_gone)).await.map(|activity| activity.map(drop));
        ended.map_err(|_late| Failed::Unlike(format!("job {id} stays with a worker that has no delivery of it")))?.map_err(|_stopped| Failed::Stopped)?;
        let now = self.model.now;
        dropped.into_iter().try_for_each(|delivery| {
            let settled = self.model.holder(delivery).map(|job| job.settle(&Outcome::Retry { delay: None, reason: None }, now));
            compare(&settled.unwrap_or(Ok(())), &Ok(()), format_args!("the end of {delivery} without an outcome"))
        })
    }

    async fn operate(&mut self, chosen: Leased, declared: &Operation, is_replaying: bool, result: Option<String>) -> Result<(), Failed> {
        let Some(&mut Held { worker, lease, is_active, is_unfinished, .. }) = self.held(chosen) else { return Ok(()) };
        let steps = self.model.holder(lease.delivery).map_or_default(|job| job.steps.as_slice());
        let operation = steps.iter().find(|step| is_replaying && step.delivery != lease.delivery).map_or(declared, |step| &step.operation).clone();
        let Some(held) = self.held.iter_mut().find(|held| held.lease == lease) else { return Ok(()) };
        let Some(mut delivery) = held.delivery.take() else { return Ok(()) };
        let answer = match &operation {
            Operation::Step { name } | Operation::Effect { name } => {
                let recorded = delivery.step(name, async |_| result.clone().ok_or(Interrupted)).await;
                held.delivery = Some(delivery);
                match recorded {
                    Ok(recorded) => Ok(Some(recorded)),
                    Err(StepError::Handler(Interrupted)) => Ok(None),
                    Err(StepError::Worker(error)) => Err(error),
                    Err(other) => return Err(Failed::Unlike(format!("{operation} of {lease:?}: {other}"))),
                }
            }
            Operation::Sleep { duration } => held.resume(delivery.sleep(*duration).await.map(|delivery| (delivery, "true".to_owned()))),
            Operation::Wait { name, timeout } => held.resume(delivery.wait(name, positive(*timeout)).await.map(|(delivery, received)| match received {
                SignalResult::Signal(payload) => (delivery, payload.get().to_owned()),
                SignalResult::Timeout => (delivery, "timeout".to_owned()),
            })),
            Operation::Completion => Err(JobsError::UnsupportedOperation { operation: "complete outside a transaction" }),
        };
        let expected = match (is_active, is_unfinished) {
            (false, _) => Err(ErrorCode::LeaseExpired),
            (true, true) => Err(ErrorCode::InvalidArgument),
            (true, false) => self.model.operate(lease.delivery, &operation, result),
        };
        held.is_unfinished |= expected == Ok(None);
        held.is_active &= self.model.holder(lease.delivery).is_some() || expected == Err(ErrorCode::InvalidArgument);
        let is_dropped = held.delivery.is_none() && expected.is_err();
        compare(&answer.map_err(|error| error.code()), &expected.map_err(Some), format_args!("{operation} of {lease:?}"))?;
        if is_dropped { self.abandon_job(worker, lease.id).await } else { Ok(()) }
    }

    async fn replay(&mut self, letter: Index) -> Result<(), Failed> {
        let Some((number, id)) = self.model.select_job(letter) else { return Ok(()) };
        let now = self.model.now;
        let key = self.model.job(number).and_then(|job| job.key.filter(|_| job.position.is_none()));
        let is_taken = self.model.open().any(|job| key.is_some() && job.key == key);
        let expected = match self.model.job(number).filter(|job| matches!(job.state, State::Dead(_))) {
            None => Replay::Unavailable,
            Some(_) if is_taken => Replay::KeyInUse,
            Some(job) => {
                (job.attempt, job.deadline) = (0, job.lifetime.map(|length| now + length));
                job.requeue(now);
                let (ordering_key, position) = (job.key, job.position);
                let behind = self.model.jobs.iter_mut().filter(|job| job.is_open() && ordering_key.is_some() && job.key == ordering_key && job.position > position);
                behind.min_by_key(|job| job.position).into_iter().filter(|job| job.state == State::Waiting).for_each(|job| job.due = Duration::MAX);
                Replay::Queued
            }
        };
        let occurrence = self.store.dead_letters().await?.iter().find(|dead| dead.id == id).map(DeadLetter::occurrence);
        let absent = format!("{}/{id}", Timestamp::UNIX_EPOCH).parse::<Occurrence>().map_err(|error| Failed::Unlike(error.to_string()))?;
        compare(&self.store.replay(occurrence.unwrap_or(absent)).await?, &expected, format_args!("replay of {number}"))
    }

    async fn cancel(&mut self, chosen: Index) -> Result<(), Failed> {
        let Some((number, id)) = self.model.select_job(chosen) else { return Ok(()) };
        let Some(answer) = self.store.cancel(id).await? else { return Ok(()) };
        let open = self.model.job(number).filter(|job| job.is_open());
        compare(&answer, &open.map(|job| job.state = State::Cancelled).is_some(), format_args!("cancelling {number}"))
    }

    async fn complete(&mut self, chosen: Leased) -> Result<(), Failed> {
        let Some(&mut Held { lease, .. }) = self.held(chosen) else { return Ok(()) };
        let Some(answer) = self.store.complete(&lease).await else { return Ok(()) };
        let now = self.model.now;
        let is_repeated = self.model.jobs.iter().any(|job| job.state == State::Done { delivery: lease.delivery });
        let expected = match self.model.holder(lease.delivery) {
            Some(job) if job.has_unread_steps(lease.delivery) => Err(ErrorCode::NonDeterministic),
            Some(job) => job.settle(&Outcome::Completed, now).map(|()| true),
            None => is_repeated.then_some(false).ok_or(ErrorCode::LeaseExpired),
        };
        compare(&answer.map_err(|error| error.code()), &expected.map_err(Some), format_args!("completing {lease:?} outside its worker"))
    }

    async fn restart(&mut self, worker: usize) -> Result<(), Failed> {
        let Some(current) = self.workers.get_mut(worker) else { return Ok(()) };
        replace(current, self.store.worker(worker_config())).close().await?;
        let now = self.model.now;
        for held in self.held.iter_mut().filter(|held| held.worker == worker) {
            held.delivery = None;
            let is_active = take(&mut held.is_active);
            self.model.holder(held.lease.delivery).filter(|_| is_active).into_iter().for_each(|job| job.release(now));
        }
        Ok(())
    }

    async fn pass(&mut self, time: Duration) -> Result<(), Failed> {
        self.model.now += time;
        self.store.pass(time).await?;
        let renewed = self.model.now + LEASE;
        self.model.jobs.iter_mut().filter(|job| S::IS_RENEWED && matches!(job.state, State::Held { .. })).for_each(|job| job.due = renewed);
        self.model.expire(S::IS_RENEWED);
        let handles = |held: &Held| self.workers.get(held.worker).is_some_and(|worker| worker.activity().borrow().handling.contains_key(&held.lease.id));
        self.held.iter_mut().filter(|_| S::IS_RENEWED).for_each(|held| held.is_active &= self.model.holder(held.lease.delivery).is_some() || handles(held));
        Ok(())
    }

    async fn apply(&mut self, command: &Command) -> Result<(), Failed> {
        self.pass(TICK).await?;
        match command {
            Command::Send { key, delay, deadline } => self.send(*key, *delay, *deadline).await?,
            Command::Take { worker } => self.take(*worker).await?,
            Command::Settle { lease, outcome } => self.settle(*lease, outcome).await?,
            Command::Drop { lease } => self.abandon(*lease).await?,
            Command::Operate { lease, operation, is_replaying, has_result } if !S::IS_STREAM => {
                self.sent += 1;
                self.operate(*lease, operation, *is_replaying, has_result.then(|| self.sent.to_string())).await?;
            }
            Command::Signal { name } if !S::IS_STREAM => {
                self.sent += 1;
                let woken = self.model.signal(name, self.sent);
                compare(&self.store.signal(name, self.sent).await?, &if S::ANSWERS_SENDERS { woken } else { 0 }, format_args!("jobs woken by {name}"))?;
            }
            Command::Replay { letter } => self.replay(*letter).await?,
            Command::Cancel { job } => self.cancel(*job).await?,
            Command::Complete { lease } => self.complete(*lease).await?,
            Command::MoveGroup { to } if S::IS_STREAM => compare(&self.store.move_group(*to).await?, &self.model.move_group(*to), format_args!("moving the group to {to:?}"))?,
            Command::Pass { steps } => self.pass(TIME_STEP * *steps).await?,
            Command::Lapse => self.pass(LEASE).await?,
            Command::Stop { worker } => self.restart(*worker).await?,
            Command::Maintain => self.store.maintain().await?,
            Command::Operate { .. } | Command::Signal { .. } | Command::MoveGroup { .. } => {}
        }
        self.model.expire(S::IS_RENEWED);
        self.model.unblock();
        self.compare_state(command).await
    }

    async fn compare_state(&self, command: &Command) -> Result<(), Failed> {
        let letters = self.store.dead_letters().await?;
        let dead = letters.iter().map(|letter| letter.decode::<u32>().map(|number| (number, (letter.attempt, letter.cause)))).collect::<Result<BTreeMap<_, _>, _>>()?;
        let expected = self.model.jobs.iter().filter_map(|job| if let State::Dead(cause) = job.state { Some((job.number, (job.attempt, cause))) } else { None }).collect();
        compare(&dead, &expected, format_args!("dead letters after {command:?}"))?;
        self.store.counts().await?.map_or(Ok(()), |counts| compare(&counts, &self.model.counts(S::IS_STREAM), format_args!("counts after {command:?}")))
    }

    async fn drain(&mut self) -> Result<(), Failed> {
        self.apply(&Command::Send { key: None, delay: 0, deadline: None }).await?;
        let last = self.sent;
        while !matches!(self.model.job(last), Some(Job { state: State::Held { .. }, .. })) && !self.model.clone().lease(S::IS_STREAM).is_empty() {
            self.apply(&Command::Take { worker: 0 }).await?;
        }
        let [idle, _] = &self.workers;
        let unexpected = timeout(Duration::from_millis(20), work(idle)).await;
        compare(&(unexpected.is_ok() && self.model.clone().lease(S::IS_STREAM).is_empty()), &false, format_args!("{unexpected:?} is handed over with nothing due"))?;
        for job in &self.model.jobs {
            let Some(status) = self.store.status(job.id.unwrap_or_default()).await? else { continue };
            let is_agreed = match (&job.state, &status) {
                (State::Waiting, JobStatus::Pending { leased: false }) | (State::Done { .. }, JobStatus::Completed { .. }) | (State::Cancelled, JobStatus::Cancelled { .. }) => true,
                (State::Held { .. }, JobStatus::Pending { leased }) => *leased == (job.due > self.model.now),
                (State::Dead(cause), JobStatus::Failed { cause: reported, .. }) => cause == reported,
                _ => false,
            };
            compare(&is_agreed, &true, format_args!("{status:?} of {job:?}"))?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn worker_config() -> WorkerConfig {
    let retry = RetryPolicy { attempts: ATTEMPTS, initial: positive(BACKOFF), ..RetryPolicy::default() };
    WorkerConfig { lease: positive(LEASE), poll_interval: positive(TICK), grace_period: positive(TICK), retry, ..WorkerConfig::default() }
}

fn compare<T: PartialEq + Debug>(actual: &T, expected: &T, subject: impl Display) -> Result<(), Failed> {
    (actual == expected).ok_or_else(|| Failed::Unlike(format!("{subject}: got {actual:?}, expected {expected:?}")))
}

fn positive(length: Duration) -> PositiveDuration { PositiveDuration::new(length).unwrap_or(PositiveDuration::MAX) }

pub async fn follows<S: Store>(store: &S, commands: &[Command]) -> Result<(), Failed> {
    let workers = [(); 2].map(|()| store.worker(worker_config()));
    let mut run = Run { store, model: Model::default(), workers, held: Vec::new(), sent: 0 };
    for command in commands {
        run.apply(command).await?;
    }
    run.drain().await
}

fn leased() -> impl Strategy<Value = Leased> { prop_oneof![5 => any::<Index>().prop_map(Leased::InHand), 1 => any::<Index>().prop_map(Leased::Ever)] }

fn outcome() -> impl Strategy<Value = Outcome> {
    prop_oneof![
        5 => Just(Outcome::Completed),
        6 => Just(Outcome::Retry { delay: None, reason: None }),
        1 => (0_u32..4).prop_map(|steps| Outcome::Retry { delay: Some(TIME_STEP * steps), reason: None }),
        2 => Just(Outcome::Failed { reason: None }),
        1 => Just(Outcome::Diverged),
    ]
}

fn operation() -> impl Strategy<Value = Operation> {
    let delays = || (1_u32..5).prop_map(|steps| TIME_STEP * steps);
    prop_oneof![
        3 => select(OPERATION_NAMES).prop_map(|name| Operation::Step { name: name.to_owned() }),
        1 => delays().prop_map(|duration| Operation::Sleep { duration }),
        2 => (select(OPERATION_NAMES), delays()).prop_map(|(name, timeout)| Operation::Wait { name: name.to_owned(), timeout }),
    ]
}

pub fn commands() -> impl Strategy<Value = Vec<Command>> { (select(vec![1_u32, 8, 24]), select(vec![1_u32, 4])).prop_flat_map(|(workflow, disruption)| vec(command(workflow, disruption), 1..60)) }

fn command(workflow: u32, disruption: u32) -> impl Strategy<Value = Command> {
    let worker = 0_usize..2;
    prop_oneof![
        8 => (select(vec![None, None, Some("order"), Some("refund")]), select(vec![0_u32, 0, 0, 1, 3]), select(vec![None, None, None, Some(1_u32), Some(2), Some(4)]))
            .prop_map(|(key, delay, deadline)| Command::Send { key, delay, deadline }),
        10 => worker.clone().prop_map(|worker| Command::Take { worker }),
        8 => (leased(), outcome()).prop_map(|(lease, outcome)| Command::Settle { lease, outcome }),
        1 => leased().prop_map(|lease| Command::Drop { lease }),
        workflow => (leased(), operation(), select(vec![true, true, true, true, false]), select(vec![true, true, true, false]))
            .prop_map(|(lease, operation, is_replaying, has_result)| Command::Operate { lease, operation, is_replaying, has_result }),
        workflow.div_ceil(6) => select(OPERATION_NAMES).prop_map(|name| Command::Signal { name }),
        3 => any::<Index>().prop_map(|letter| Command::Replay { letter }),
        6 => (1_u32..5).prop_map(|steps| Command::Pass { steps }),
        disruption => prop_oneof![
            2 => Just(Command::Lapse),
            1 => any::<Index>().prop_map(|job| Command::Cancel { job }),
            2 => leased().prop_map(|lease| Command::Complete { lease }),
            2 => select(vec![None, Some(0), Some(2), Some(7), Some(u64::MAX)]).prop_map(|to| Command::MoveGroup { to }),
            2 => worker.prop_map(|worker| Command::Stop { worker }),
            2 => Just(Command::Maintain),
        ],
    ]
}
