use core::fmt::{Debug, Display};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, any, prop_oneof};
use proptest::sample::{Index, select};
use serde::Deserialize;
use serde_json::value::to_raw_value;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana_jobs::{DeadLetterCause, ErrorCode, GroupChange, JobStatus, Lease, NewJob, Operation, OperationKind, Outcome, PositiveDuration, Replay, RetryPolicy, SignalResult, Worker, WorkerConfig};

use crate::{Failed, Store, work};

// --- [VALUES] --------------------------------------------------------------------------

const TICK: Duration = Duration::from_millis(1);
const STEP: Duration = Duration::from_secs(30);
const LEASE: Duration = Duration::from_hours(24);
const ATTEMPTS: NonZero<u32> = NonZero::new(2).unwrap();
const BACKOFF: Duration = Duration::from_mins(1);
const PARTITION: usize = 4;
const NAMES: [&str; 2] = ["paid", "packed"];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COMMANDS]

#[derive(Debug, Clone)]
pub enum Command {
    Send { key: Option<&'static str>, delay: u32 },
    Take { worker: usize },
    Settle { lease: Leased, outcome: Outcome },
    Operate { lease: Leased, operation: Operation, delay: u32, is_replaying: bool, has_result: bool },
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

// --- [STATE]

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Waiting,
    Held { delivery: Uuid },
    Done { delivery: Uuid },
    Cancelled,
    Dead(DeadLetterCause),
}

#[derive(Debug, Clone)]
struct Step {
    operation: Operation,
    number: u32,
    delivery: Uuid,
    is_concurrent: bool,
    deadline: Option<Duration>,
    result: Option<String>,
}

#[derive(Debug, Clone)]
struct Job {
    number: u32,
    id: Option<Uuid>,
    key: Option<&'static str>,
    position: Option<usize>,
    due: Duration,
    attempt: u32,
    steps: Vec<Step>,
    state: State,
}

impl Job {
    fn new(number: u32, key: Option<&'static str>, due: Duration) -> Self { Self { number, id: None, key, position: None, due, attempt: 0, steps: Vec::new(), state: State::Waiting } }

    const fn is_open(&self) -> bool { matches!(self.state, State::Waiting | State::Held { .. }) }

    fn is_suspended(&self) -> bool { self.state == State::Waiting && self.steps.iter().any(|step| step.result.is_none() && step.operation.kind != OperationKind::Step) }

    fn is_unread_by(&self, delivery: Uuid) -> bool { self.steps.iter().any(|step| !step.is_concurrent && step.delivery != delivery) }

    fn returned(&mut self, due: Duration) { (self.state, self.due) = (State::Waiting, due); }

    fn released(&mut self, due: Duration) {
        self.attempt -= 1;
        self.returned(due);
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MODEL]

impl Model {
    fn open(&self) -> impl Iterator<Item = &Job> { self.jobs.iter().filter(|job| job.is_open()) }

    fn blocks(&self, job: &Job) -> bool { job.position.is_some() && job.key.is_some() && self.open().any(|earlier| earlier.key == job.key && earlier.position < job.position) }

    fn due(&self) -> Vec<(Duration, u32)> {
        let mut due = self.open().filter(|job| job.due <= self.now && !self.blocks(job)).map(|job| (job.due, job.number)).collect::<Vec<_>>();
        due.sort_unstable();
        due
    }

    fn job(&mut self, number: u32) -> Option<&mut Job> { self.jobs.iter_mut().find(|job| job.number == number) }

    fn holder(&mut self, delivery: Uuid) -> Option<&mut Job> { self.jobs.iter_mut().find(|job| matches!(&job.state, State::Held { delivery: held } if *held == delivery)) }

    fn finished_through(&self) -> usize { self.open().filter_map(|job| job.position).min().or(self.group).unwrap_or_default() }

    fn feed(&mut self) -> bool {
        let start = *self.group.get_or_insert_default();
        let end = self.log.len().min(self.finished_through() + PARTITION);
        let read = self.log.iter().copied().enumerate().take(end).skip(start).collect::<Vec<_>>();
        for (position, (number, key)) in read {
            let is_behind = key.is_some() && self.open().any(|job| job.key == key);
            let due = if is_behind { Duration::MAX } else { self.now };
            self.jobs.push(Job { position: Some(position), ..Job::new(number, key, due) });
        }
        self.group = Some(end.max(start));
        end > start
    }

    fn unblock(&mut self) {
        let now = self.now;
        let freed = self.jobs.iter().filter(|job| job.is_open() && job.due == Duration::MAX && !self.blocks(job)).map(|job| job.number).collect::<Vec<_>>();
        self.jobs.iter_mut().filter(|job| freed.contains(&job.number)).for_each(|job| job.due = now);
    }

    fn lease(&mut self, is_stream: bool) -> Vec<u32> {
        loop {
            let due = self.due();
            let Some(&(first, number)) = due.first() else {
                if is_stream && self.feed() {
                    continue;
                }
                break Vec::new();
            };
            match self.job(number).filter(|job| job.attempt >= ATTEMPTS.get()) {
                Some(spent) => {
                    spent.state = State::Dead(DeadLetterCause::Attempts);
                    self.unblock();
                }
                None => break due.into_iter().filter(|(at, _)| *at == first).map(|(_, tied)| tied).collect(),
            }
        }
    }

    fn settle(job: &mut Job, outcome: &Outcome, now: Duration) -> Result<(), ErrorCode> {
        let State::Held { delivery } = job.state else { return Err(ErrorCode::LeaseExpired) };
        match outcome {
            Outcome::Completed if job.is_unread_by(delivery) => {
                job.state = State::Dead(DeadLetterCause::Diverged);
                return Err(ErrorCode::NonDeterministic);
            }
            Outcome::Completed => job.state = State::Done { delivery },
            Outcome::Failed { .. } => job.state = State::Dead(DeadLetterCause::Failed),
            Outcome::Diverged => job.state = State::Dead(DeadLetterCause::Diverged),
            Outcome::Retry { .. } if job.attempt >= ATTEMPTS.get() => job.state = State::Dead(DeadLetterCause::Attempts),
            Outcome::Retry { delay, .. } => job.returned(now + delay.unwrap_or(BACKOFF)),
        }
        Ok(())
    }

    fn operate(&mut self, delivery: Uuid, (operation, number): (&Operation, u32), is_concurrent: bool, delay: Duration, result: Option<String>) -> Result<Option<String>, ErrorCode> {
        let (now, signal) = (self.now, NAMES.into_iter().find(|name| *name == operation.name).and_then(|name| self.signals.get(name)).copied());
        let job = self.holder(delivery).ok_or(ErrorCode::LeaseExpired)?;
        let place = job.steps.iter().position(|step| (&step.operation, step.number) == (operation, number));
        if place.is_none() && operation.kind == OperationKind::Step && result.is_none() {
            return Ok(None);
        }
        let mut step = match place {
            Some(place) => job.steps.swap_remove(place),
            None => Step { operation: operation.clone(), number, delivery, is_concurrent, deadline: (operation.kind != OperationKind::Step).then_some(now + delay), result: None },
        };
        step.delivery = delivery;
        let is_past = step.deadline.is_some_and(|deadline| deadline <= now);
        let read = step.result.take().or_else(|| match operation.kind {
            OperationKind::Step => result,
            OperationKind::Sleep => is_past.then(|| "true".to_owned()),
            OperationKind::Wait => signal.filter(|(sent, _)| step.deadline >= Some(*sent)).map(|(_, payload)| payload.to_string()).or_else(|| is_past.then(|| "timeout".to_owned())),
        });
        step.result.clone_from(&read);
        let resumes = step.deadline.map(|deadline| deadline.max(now));
        job.steps.insert(place.unwrap_or(job.steps.len()), step);
        resumes.filter(|_| read.is_none()).into_iter().for_each(|due| job.released(due));
        Ok(read)
    }

    fn signal(&mut self, name: &'static str, payload: u32) -> usize {
        let now = self.now;
        if self.signals.contains_key(name) {
            return 0;
        }
        self.signals.insert(name, (now, payload));
        let is_waiting = |job: &&mut Job| job.is_suspended_for(name, now);
        self.jobs.iter_mut().filter(is_waiting).map(|job| job.due = now).count()
    }

    fn move_group(&mut self, to: Option<u64>) -> GroupChange {
        let now = self.now;
        if self.group.is_none() {
            return GroupChange::Absent;
        }
        if self.open().any(|job| matches!(job.state, State::Held { .. }) && job.due > now) {
            return GroupChange::Busy;
        }
        let target = to.map(|position| if position == u64::MAX { self.log.len() } else { usize::try_from(position).unwrap_or(usize::MAX) });
        self.jobs.retain(|job| !job.is_open() && job.position < target);
        self.group = target;
        GroupChange::Applied
    }

    fn counts(&self, is_stream: bool) -> Counts {
        let (ready, later) = self.open().partition::<Vec<_>, _>(|job| job.due <= self.now);
        let count = |of: fn(&Job) -> bool| later.iter().filter(|job| of(job)).count();
        let held = count(|job| matches!(job.state, State::Held { .. }));
        if is_stream {
            let lag = self.group.map_or(0, |group| self.log.len().saturating_sub(group) + ready.len() + later.len());
            return Counts { leased: held, position: self.finished_through(), lag, ..Counts::default() };
        }
        let dead = self.jobs.iter().filter(|job| matches!(job.state, State::Dead(_))).count();
        Counts { ready: ready.len(), delayed: count(|job| job.state == State::Waiting && !job.is_suspended()), leased: held, suspended: count(Job::is_suspended), dead, ..Counts::default() }
    }
}

impl Job {
    fn is_suspended_for(&self, name: &str, now: Duration) -> bool {
        let is_awaited = |step: &Step| step.result.is_none() && step.operation.kind == OperationKind::Wait && step.operation.name == name && step.deadline >= Some(now);
        self.state == State::Waiting && self.due > now && self.steps.iter().any(is_awaited)
    }
}

// --- [RUN]

struct Run<'store, S> {
    store: &'store S,
    model: Model,
    workers: [Worker; 2],
    leases: Vec<(usize, Lease)>,
    in_hand: BTreeSet<Uuid>,
    unfinished: BTreeMap<Uuid, BTreeSet<String>>,
    sent: u32,
}

fn config() -> WorkerConfig {
    let retry = RetryPolicy { attempts: ATTEMPTS, initial: positive(BACKOFF), ..RetryPolicy::default() };
    WorkerConfig { lease: positive(LEASE), poll_interval: positive(TICK), grace_period: positive(TICK), retry, ..WorkerConfig::default() }
}

fn agreed<T: PartialEq + Debug>(answer: &T, expected: &T, subject: impl Display) -> Result<(), Failed> {
    if answer == expected { Ok(()) } else { Err(Failed::Unlike(format!("{subject}: {answer:?} where the model has {expected:?}"))) }
}

fn positive(length: Duration) -> PositiveDuration { PositiveDuration::new(length).unwrap_or(PositiveDuration::MAX) }

impl<S: Store> Run<'_, S> {
    fn leased(&self, chosen: Leased) -> Option<(usize, Lease)> {
        let held = self.leases.iter().filter(|(_, lease)| self.in_hand.contains(&lease.delivery)).collect::<Vec<_>>();
        match chosen {
            Leased::InHand(index) => (!held.is_empty()).then(|| **index.get(&held)),
            Leased::Ever(index) => (!self.leases.is_empty()).then(|| *index.get(&self.leases)),
        }
    }

    async fn send(&mut self, key: Option<&'static str>, delay: u32) -> Result<(), Failed> {
        self.sent += 1;
        let number = self.sent;
        let sending = NewJob { key: key.map(str::to_owned), delay: PositiveDuration::new(STEP * delay).filter(|_| !S::IS_STREAM), ..NewJob::new(&number)? };
        let id = self.store.send(&sending).await?;
        if S::IS_STREAM {
            self.model.log.push((number, key));
            return Ok(());
        }
        let holder = self.model.open().find(|job| key.is_some() && job.key == key).and_then(|job| job.id);
        match holder {
            Some(held) => agreed(&(id == held), &S::ANSWERS_SENDERS, format_args!("a send of {number} under the key of an open job answers its ID"))?,
            None => self.model.jobs.push(Job { id: Some(id), ..Job::new(number, key, self.model.now + STEP * delay) }),
        }
        Ok(())
    }

    async fn take(&mut self, worker: usize) -> Result<(), Failed> {
        let mut leased = self.model.clone();
        let expected = leased.lease(S::IS_STREAM);
        let (Some(client), false) = (self.workers.get(worker), expected.is_empty()) else { return Ok(()) };
        let envelope = work(client).await?;
        let number = envelope.decode::<u32>()?;
        agreed(&expected.contains(&number), &true, format_args!("{number} is handed over where {expected:?} is next"))?;
        self.model = leased;
        let now = self.model.now;
        if let Some(job) = self.model.job(number) {
            (job.attempt, job.due, job.state) = (job.attempt + 1, now + LEASE, State::Held { delivery: envelope.lease.delivery });
            let id = job.id.get_or_insert(envelope.lease.id);
            let known = (*id, job.attempt, job.position.and_then(|at| i64::try_from(at).ok()));
            agreed(&(envelope.lease.id, envelope.lease.attempt.get(), envelope.position), &known, format_args!("the delivery of {number}"))?;
        }
        agreed(&self.leases.iter().any(|(_, earlier)| earlier.delivery == envelope.lease.delivery), &false, format_args!("the attempt of {number} reuses a delivery"))?;
        self.in_hand.insert(envelope.lease.delivery);
        self.leases.push((worker, envelope.lease));
        Ok(())
    }

    async fn settle(&mut self, lease: Leased, outcome: Outcome) -> Result<(), Failed> {
        let Some((worker, lease)) = self.leased(lease) else { return Ok(()) };
        let Some(client) = self.workers.get(worker) else { return Ok(()) };
        let answer = client.complete(lease.completion(outcome.clone())).await;
        let (now, was_in_hand) = (self.model.now, self.in_hand.remove(&lease.delivery));
        let is_repeated = outcome == Outcome::Completed && self.model.jobs.iter().any(|job| job.state == State::Done { delivery: lease.delivery });
        let holder = self.model.holder(lease.delivery).filter(|_| was_in_hand);
        let named = format!("{outcome:?} of {lease:?}");
        let is_unfinished = self.unfinished.remove(&lease.delivery).is_some_and(|steps| !steps.is_empty()) && was_in_hand && outcome == Outcome::Completed;
        let is_returned = is_unfinished && holder.is_some();
        let expected = match holder {
            Some(job) if is_unfinished => Model::settle(job, &Outcome::Retry { delay: None, reason: None }, now).and(Err(ErrorCode::InvalidArgument)),
            Some(job) => Model::settle(job, &outcome, now),
            None if is_unfinished => Err(ErrorCode::InvalidArgument),
            None => (was_in_hand && is_repeated).ok_or(ErrorCode::LeaseExpired),
        };
        agreed(&answer.map_err(|error| error.code()), &expected.map_err(Some), named)?;
        if is_returned { self.stored(lease.id).await } else { Ok(()) }
    }

    async fn stored(&self, id: Uuid) -> Result<(), Failed> {
        let is_dead = self.model.jobs.iter().any(|job| job.id == Some(id) && matches!(job.state, State::Dead(_)));
        let storing = async {
            while matches!(self.store.status(id).await?, Some(JobStatus::Pending { leased: true })) || is_dead && self.store.dead_letters().await?.iter().all(|letter| letter.id != id) {
                sleep(TICK).await;
            }
            Ok(())
        };
        timeout(Duration::from_secs(30), storing).await?
    }

    async fn operate(&mut self, lease: Leased, stated: (Operation, u32), is_replaying: bool, result: Option<String>) -> Result<(), Failed> {
        let Some((worker, lease)) = self.leased(lease) else { return Ok(()) };
        let steps = self.model.holder(lease.delivery).map_or_default(|job| job.steps.clone());
        let recorded = steps.iter().find(|step| step.delivery != lease.delivery).map(|step| step.operation.clone());
        let (operation, delay) = (recorded.filter(|_| is_replaying).unwrap_or(stated.0), STEP * (stated.1 + 1));
        let number = steps.iter().filter(|step| step.operation == operation && step.delivery == lease.delivery).fold(NonZero::<u32>::MIN, |number, _| number.saturating_add(1));
        let Some(client) = self.workers.get(worker) else { return Ok(()) };
        let recording = result.as_deref().map(to_raw_value).transpose()?;
        let answer = match operation.kind {
            OperationKind::Step => client.step(&lease, &operation.name, number, recording).await.map(|held| held.map(|text| text.get().trim_matches('"').to_owned())),
            OperationKind::Sleep => client.sleep(&lease, delay).await.map(|woke| woke.then(|| "true".to_owned())),
            OperationKind::Wait => client.wait(&lease, &operation.name, positive(delay)).await.map(|received| {
                received.map(|received| match received {
                    SignalResult::Signal(payload) => payload.get().to_owned(),
                    SignalResult::Timeout => "timeout".to_owned(),
                })
            }),
        };
        let unfinished = self.unfinished.entry(lease.delivery).or_default();
        let is_passing = operation.kind != OperationKind::Step && !unfinished.is_empty();
        let is_concurrent = unfinished.iter().any(|step| *step != operation.name);
        let expected = match self.in_hand.contains(&lease.delivery) {
            false => Err(ErrorCode::LeaseExpired),
            true if is_passing => Err(ErrorCode::InvalidArgument),
            true => self.model.operate(lease.delivery, (&operation, number.get()), is_concurrent, delay, result),
        };
        match &expected {
            Ok(None) if operation.kind == OperationKind::Step => _ = unfinished.insert(operation.name.clone()),
            Ok(Some(_)) if operation.kind == OperationKind::Step => _ = unfinished.remove(&operation.name),
            Ok(_) | Err(_) => {}
        }
        if !is_passing && self.model.holder(lease.delivery).is_none() {
            self.in_hand.remove(&lease.delivery);
        }
        agreed(&answer.map_err(|error| error.code()), &expected.map_err(Some), format_args!("{operation} {number} of {lease:?}"))
    }

    async fn replay(&mut self, letter: Index) -> Result<(), Failed> {
        let named = self.model.jobs.iter().filter_map(|job| Some((job.number, job.id?))).collect::<Vec<_>>();
        if named.is_empty() {
            return Ok(());
        }
        let (number, id) = letter.get(&named);
        let now = self.model.now;
        let key = self.model.job(*number).and_then(|job| job.key.filter(|_| job.position.is_none()));
        let is_taken = self.model.open().any(|job| key.is_some() && job.key == key);
        let expected = match self.model.job(*number).filter(|job| matches!(job.state, State::Dead(_))) {
            None => Replay::Unavailable,
            Some(_) if is_taken => Replay::KeyInUse,
            Some(job) => {
                job.attempt = 0;
                job.returned(now);
                Replay::Queued
            }
        };
        agreed(&self.store.replay(*id).await?, &expected, format_args!("replay of {number}"))
    }

    async fn cancel(&mut self, chosen: Index) -> Result<(), Failed> {
        let named = self.model.jobs.iter().filter_map(|job| Some((job.number, job.id?))).collect::<Vec<_>>();
        if named.is_empty() {
            return Ok(());
        }
        let (number, id) = chosen.get(&named);
        let Some(answer) = self.store.cancel(*id).await? else { return Ok(()) };
        let open = self.model.job(*number).filter(|job| job.is_open());
        agreed(&answer, &open.map(|job| job.state = State::Cancelled).is_some(), format_args!("cancelling {number}"))
    }

    async fn complete(&mut self, lease: Leased) -> Result<(), Failed> {
        let Some((_, lease)) = self.leased(lease) else { return Ok(()) };
        let Some(answer) = self.store.complete(&lease).await else { return Ok(()) };
        let now = self.model.now;
        let is_repeated = self.model.jobs.iter().any(|job| job.state == State::Done { delivery: lease.delivery });
        let expected = match self.model.holder(lease.delivery) {
            Some(job) if job.is_unread_by(lease.delivery) => Err(ErrorCode::NonDeterministic),
            Some(job) => Model::settle(job, &Outcome::Completed, now).map(|()| true),
            None => is_repeated.then_some(false).ok_or(ErrorCode::LeaseExpired),
        };
        agreed(&answer.map_err(|error| error.code()), &expected.map_err(Some), format_args!("completing {lease:?} outside its worker"))
    }

    async fn end(&mut self, worker: usize) -> Result<(), Failed> {
        let next = self.store.worker(config());
        let Some(former) = self.workers.get_mut(worker).map(|held| core::mem::replace(held, next)) else { return Ok(()) };
        let now = self.model.now;
        former.close().await?;
        for (_, lease) in self.leases.iter().filter(|(holder, _)| *holder == worker) {
            if self.in_hand.remove(&lease.delivery) {
                self.model.holder(lease.delivery).into_iter().for_each(|job| job.released(now));
            }
        }
        Ok(())
    }

    async fn apply(&mut self, command: &Command) -> Result<(), Failed> {
        self.model.now += TICK;
        self.store.pass(TICK).await?;
        match command {
            Command::Send { key, delay } => self.send(*key, *delay).await?,
            Command::Take { worker } => self.take(*worker).await?,
            Command::Settle { lease, outcome } => self.settle(*lease, outcome.clone()).await?,
            Command::Operate { lease, operation, delay, is_replaying, has_result } if !S::IS_STREAM => {
                self.sent += 1;
                self.operate(*lease, (operation.clone(), *delay), *is_replaying, has_result.then(|| self.sent.to_string())).await?;
            }
            Command::Signal { name } if !S::IS_STREAM => {
                self.sent += 1;
                let woken = self.model.signal(name, self.sent);
                agreed(&self.store.signal(name, self.sent).await?, &if S::ANSWERS_SENDERS { woken } else { 0 }, format_args!("jobs woken by {name}"))?;
            }
            Command::Replay { letter } => self.replay(*letter).await?,
            Command::Cancel { job } => self.cancel(*job).await?,
            Command::Complete { lease } => self.complete(*lease).await?,
            Command::MoveGroup { to } if S::IS_STREAM => agreed(&self.store.move_group(*to).await?, &self.model.move_group(*to), format_args!("moving the group to {to:?}"))?,
            Command::Pass { steps } => {
                self.model.now += STEP * *steps;
                self.store.pass(STEP * *steps).await?;
            }
            Command::Lapse => {
                self.model.now += LEASE;
                self.store.pass(LEASE).await?;
                let renewed = self.model.now + LEASE;
                self.model.jobs.iter_mut().filter(|job| S::IS_RENEWED && matches!(job.state, State::Held { .. })).for_each(|job| job.due = renewed);
            }
            Command::Stop { worker } => self.end(*worker).await?,
            Command::Maintain => self.store.maintain().await?,
            Command::Operate { .. } | Command::Signal { .. } | Command::MoveGroup { .. } => {}
        }
        self.model.unblock();
        self.agrees(command).await
    }

    async fn agrees(&self, command: &Command) -> Result<(), Failed> {
        let letters = self.store.dead_letters().await?;
        let dead = letters.iter().map(|letter| Ok((letter.decode::<u32>()?, (letter.attempt.get(), letter.cause)))).collect::<Result<BTreeMap<_, _>, Failed>>()?;
        let expected = self.model.jobs.iter().filter_map(|job| if let State::Dead(cause) = job.state { Some((job.number, (job.attempt, cause))) } else { None }).collect();
        agreed(&dead, &expected, format_args!("dead letters after {command:?}"))?;
        if let Some(counts) = self.store.counts().await? {
            agreed(&counts, &self.model.counts(S::IS_STREAM), format_args!("counts after {command:?}"))?;
        }
        Ok(())
    }

    async fn drained(&mut self) -> Result<(), Failed> {
        self.apply(&Command::Send { key: None, delay: 0 }).await?;
        let last = self.sent;
        while !matches!(self.model.job(last), Some(Job { state: State::Held { .. }, .. })) && !self.model.clone().lease(S::IS_STREAM).is_empty() {
            self.apply(&Command::Take { worker: 0 }).await?;
        }
        let [idle, _] = &self.workers;
        let unexpected = timeout(Duration::from_millis(20), work(idle)).await;
        agreed(&(unexpected.is_ok() && self.model.clone().lease(S::IS_STREAM).is_empty()), &false, format_args!("{unexpected:?} is handed over with nothing due"))?;
        for job in &self.model.jobs {
            let Some(status) = self.store.status(job.id.unwrap_or_default()).await? else { continue };
            let is_agreed = match (&job.state, &status) {
                (State::Waiting, JobStatus::Pending { leased: false }) | (State::Done { .. }, JobStatus::Completed { .. }) | (State::Cancelled, JobStatus::Cancelled { .. }) => true,
                (State::Held { .. }, JobStatus::Pending { leased }) => *leased == (job.due > self.model.now),
                (State::Dead(cause), JobStatus::Failed { cause: reported, .. }) => cause == reported,
                _ => false,
            };
            agreed(&is_agreed, &true, format_args!("{status:?} of {job:?}"))?;
        }
        Ok(())
    }
}

pub async fn follows<S: Store>(store: &S, commands: &[Command]) -> Result<(), Failed> {
    let workers = [store.worker(config()), store.worker(config())];
    let mut run = Run { store, model: Model::default(), workers, leases: Vec::new(), in_hand: BTreeSet::new(), unfinished: BTreeMap::new(), sent: 0 };
    for command in commands {
        run.apply(command).await?;
    }
    run.drained().await
}

// --- [GENERATION]

fn leased() -> impl Strategy<Value = Leased> { prop_oneof![5 => any::<Index>().prop_map(Leased::InHand), 1 => any::<Index>().prop_map(Leased::Ever)] }

fn outcome() -> impl Strategy<Value = Outcome> {
    prop_oneof![
        5 => Just(Outcome::Completed),
        6 => Just(Outcome::Retry { delay: None, reason: None }),
        1 => (0_u32..4).prop_map(|steps| Outcome::Retry { delay: Some(STEP * steps), reason: None }),
        2 => Just(Outcome::Failed { reason: None }),
        1 => Just(Outcome::Diverged),
    ]
}

fn operation() -> impl Strategy<Value = Operation> {
    let named = |kind| select(NAMES.to_vec()).prop_map(move |name| Operation { kind, name: name.to_owned() });
    prop_oneof![3 => named(OperationKind::Step), 1 => Just(Operation { kind: OperationKind::Sleep, name: "sleep".to_owned() }), 2 => named(OperationKind::Wait)]
}

pub fn commands() -> impl Strategy<Value = Vec<Command>> { (select(vec![1_u32, 8, 24]), select(vec![1_u32, 4])).prop_flat_map(|(workflow, disruption)| vec(command(workflow, disruption), 1..60)) }

fn command(workflow: u32, disruption: u32) -> impl Strategy<Value = Command> {
    let index = any::<Index>;
    let worker = 0_usize..2;
    prop_oneof![
        8 => (select(vec![None, None, Some("order"), Some("refund")]), select(vec![0_u32, 0, 0, 1, 3])).prop_map(|(key, delay)| Command::Send { key, delay }),
        10 => worker.clone().prop_map(|worker| Command::Take { worker }),
        8 => (leased(), outcome()).prop_map(|(lease, outcome)| Command::Settle { lease, outcome }),
        workflow => (leased(), operation(), 0_u32..4, select(vec![true, true, true, true, false]), select(vec![true, true, true, false]))
            .prop_map(|(lease, operation, delay, is_replaying, has_result)| Command::Operate { lease, operation, delay, is_replaying, has_result }),
        workflow.div_ceil(6) => select(NAMES.to_vec()).prop_map(|name| Command::Signal { name }),
        3 => index().prop_map(|letter| Command::Replay { letter }),
        6 => (1_u32..5).prop_map(|steps| Command::Pass { steps }),
        disruption => prop_oneof![
            2 => Just(Command::Lapse),
            1 => index().prop_map(|job| Command::Cancel { job }),
            2 => leased().prop_map(|lease| Command::Complete { lease }),
            2 => select(vec![None, Some(0), Some(2), Some(7), Some(u64::MAX)]).prop_map(|to| Command::MoveGroup { to }),
            2 => worker.prop_map(|worker| Command::Stop { worker }),
            2 => Just(Command::Maintain),
        ],
    ]
}
