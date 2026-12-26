use core::fmt::{Debug, Display};
use core::{num::NonZero, time::Duration};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy, any, prop_oneof};
use proptest::sample::{Index, select};
use serde_json::value::to_raw_value;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana_jobs::{DeadLetterCause, ErrorCode, GroupChange, JobStatus, Lease, NewJob, Operation, OperationKind, Outcome, PositiveDuration, Replay, RetryPolicy, SignalResult, Worker, WorkerConfig};

use crate::{Counts, Failed, Store, work};

// --- [VALUES] --------------------------------------------------------------------------

const TICK: Duration = Duration::from_millis(1);
const TIME_STEP: Duration = Duration::from_secs(30);
const LEASE: Duration = Duration::from_hours(24);
const ATTEMPTS: NonZero<u32> = NonZero::new(2).unwrap();
const BACKOFF: Duration = Duration::from_mins(1);
const PARTITION_SIZE: usize = 4;
const OPERATION_NAMES: &[&str] = &["paid", "packed"];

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
    attempt: u32,
    steps: Vec<Step>,
    state: State,
}

impl Job {
    const fn is_open(&self) -> bool { matches!(self.state, State::Waiting | State::Held { .. }) }

    fn is_suspended(&self) -> bool { self.state == State::Waiting && self.steps.iter().any(|step| step.result.is_none() && step.operation.kind != OperationKind::Step) }

    fn is_suspended_for(&self, name: &str, now: Duration) -> bool {
        let is_awaited = |step: &Step| step.result.is_none() && step.operation.kind == OperationKind::Wait && step.operation.name == name && step.deadline >= Some(now);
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
            Outcome::Retry { .. } if self.attempt >= ATTEMPTS.get() => self.state = State::Dead(DeadLetterCause::Attempts),
            Outcome::Retry { delay, .. } => self.requeue(now + delay.unwrap_or(BACKOFF)),
        }
        Ok(())
    }

    fn requeue(&mut self, due: Duration) { (self.state, self.due) = (State::Waiting, due); }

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

    fn is_blocked(&self, job: &Job) -> bool { job.position.is_some() && job.key.is_some() && self.open().any(|earlier| earlier.key == job.key && earlier.position < job.position) }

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

    fn operate(&mut self, delivery: Uuid, (operation, number): (&Operation, u32), delay: Duration, result: Option<String>) -> Result<Option<String>, ErrorCode> {
        let (now, signal) = (self.now, self.signals.get(operation.name.as_str()).copied());
        let job = self.holder(delivery).ok_or(ErrorCode::LeaseExpired)?;
        let step = match job.steps.iter_mut().find(|step| (&step.operation, step.number) == (operation, number)) {
            Some(step) => step,
            None => job.steps.push_mut(Step { operation: operation.clone(), number, delivery, deadline: (operation.kind != OperationKind::Step).then_some(now + delay), result: None }),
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
        resumes.filter(|_| read.is_none()).into_iter().for_each(|due| job.release(due));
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

struct Run<'store, S> {
    store: &'store S,
    model: Model,
    workers: [Worker; 2],
    leases: Vec<(usize, Lease)>,
    active: BTreeMap<Uuid, BTreeSet<String>>,
    sent: u32,
}

impl<S: Store> Run<'_, S> {
    fn leased(&self, chosen: Leased) -> Option<(usize, Lease)> {
        match chosen {
            Leased::InHand(_) if self.active.is_empty() => None,
            Leased::InHand(index) => self.leases.iter().filter(|(_, lease)| self.active.contains_key(&lease.delivery)).nth(index.index(self.active.len())).copied(),
            Leased::Ever(index) => (!self.leases.is_empty()).then(|| *index.get(&self.leases)),
        }
    }

    async fn send(&mut self, key: Option<&'static str>, delay: u32) -> Result<(), Failed> {
        self.sent += 1;
        let number = self.sent;
        let sending = NewJob { key: key.map(str::to_owned), delay: PositiveDuration::new(TIME_STEP * delay).filter(|_| !S::IS_STREAM), ..NewJob::new(&number)? };
        let id = self.store.send(&sending).await?;
        if S::IS_STREAM {
            self.model.log.push((number, key));
            return Ok(());
        }
        let holder = self.model.open().find(|job| key.is_some() && job.key == key).and_then(|job| job.id);
        match holder {
            Some(held) => compare(&(id == held), &S::ANSWERS_SENDERS, format_args!("a send of {number} under the key of an open job answers its ID"))?,
            None => self.model.jobs.push(Job { number, id: Some(id), key, due: self.model.now + TIME_STEP * delay, ..Job::default() }),
        }
        Ok(())
    }

    async fn take(&mut self, worker: usize) -> Result<(), Failed> {
        let mut leased = self.model.clone();
        let expected = leased.lease(S::IS_STREAM);
        let (Some(client), false) = (self.workers.get(worker), expected.is_empty()) else { return Ok(()) };
        let envelope = work(client).await?;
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
        compare(&self.leases.iter().any(|(_, earlier)| earlier.delivery == envelope.lease.delivery), &false, format_args!("the attempt of {number} reuses a delivery"))?;
        self.active.insert(envelope.lease.delivery, BTreeSet::new());
        self.leases.push((worker, envelope.lease));
        Ok(())
    }

    async fn settle(&mut self, lease: Leased, outcome: &Outcome) -> Result<(), Failed> {
        let Some((worker, lease)) = self.leased(lease) else { return Ok(()) };
        let Some(client) = self.workers.get(worker) else { return Ok(()) };
        let answer = client.complete(lease.completion(outcome.clone())).await;
        let (now, pending) = (self.model.now, self.active.remove(&lease.delivery));
        let is_repeated = pending.is_some() && *outcome == Outcome::Completed && self.model.jobs.iter().any(|job| job.state == State::Done { delivery: lease.delivery });
        let holder = self.model.holder(lease.delivery).filter(|_| pending.is_some());
        let is_unfinished = *outcome == Outcome::Completed && pending.is_some_and(|steps| !steps.is_empty());
        let is_returned = is_unfinished && holder.is_some();
        let expected = match holder {
            Some(job) if is_unfinished => job.settle(&Outcome::Retry { delay: None, reason: None }, now).and(Err(ErrorCode::InvalidArgument)),
            Some(job) => job.settle(outcome, now),
            None if is_unfinished => Err(ErrorCode::InvalidArgument),
            None => is_repeated.ok_or(ErrorCode::LeaseExpired),
        };
        compare(&answer.map_err(|error| error.code()), &expected.map_err(Some), format_args!("{outcome:?} of {lease:?}"))?;
        if is_returned { self.wait_for_release(lease.id).await } else { Ok(()) }
    }

    async fn wait_for_release(&self, id: Uuid) -> Result<(), Failed> {
        let is_dead = self.model.jobs.iter().any(|job| job.id == Some(id) && matches!(job.state, State::Dead(_)));
        let storing = async {
            while matches!(self.store.status(id).await?, Some(JobStatus::Pending { leased: true })) || is_dead && self.store.dead_letters().await?.iter().all(|letter| letter.id != id) {
                sleep(TICK).await;
            }
            Ok(())
        };
        timeout(Duration::from_secs(30), storing).await?
    }

    async fn operate(&mut self, lease: Leased, stated: (&Operation, u32), is_replaying: bool, result: Option<String>) -> Result<(), Failed> {
        let Some((worker, lease)) = self.leased(lease) else { return Ok(()) };
        let steps = self.model.holder(lease.delivery).map_or_default(|job| job.steps.as_slice());
        let operation = steps.iter().find(|step| is_replaying && step.delivery != lease.delivery).map_or(stated.0, |step| &step.operation).clone();
        let delay = TIME_STEP * (stated.1 + 1);
        let active = self.active.get_mut(&lease.delivery);
        if operation.kind != OperationKind::Step && active.as_ref().is_some_and(|unfinished| !unfinished.is_empty()) {
            return Ok(());
        }
        let completed = steps.iter().filter(|step| step.operation == operation && step.delivery == lease.delivery && step.result.is_some());
        let number = completed.fold(NonZero::<u32>::MIN, |number, _| number.saturating_add(1));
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
        let expected = active.ok_or(ErrorCode::LeaseExpired).and_then(|unfinished| {
            let recorded = self.model.operate(lease.delivery, (&operation, number.get()), delay, result)?;
            match (&recorded, operation.kind) {
                (None, OperationKind::Step) => _ = unfinished.insert(operation.name.clone()),
                (Some(_), OperationKind::Step) => _ = unfinished.remove(&operation.name),
                (_, OperationKind::Sleep | OperationKind::Wait) => {}
            }
            Ok(recorded)
        });
        if self.model.holder(lease.delivery).is_none() {
            self.active.remove(&lease.delivery);
        }
        compare(&answer.map_err(|error| error.code()), &expected.map_err(Some), format_args!("{operation} {number} of {lease:?}"))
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
                job.attempt = 0;
                job.requeue(now);
                Replay::Queued
            }
        };
        let finished = self.store.dead_letters().await?.into_iter().find(|dead| dead.id == id).map_or(Timestamp::UNIX_EPOCH, |dead| dead.finished);
        compare(&self.store.replay(id, finished).await?, &expected, format_args!("replay of {number}"))
    }

    async fn cancel(&mut self, chosen: Index) -> Result<(), Failed> {
        let Some((number, id)) = self.model.select_job(chosen) else { return Ok(()) };
        let Some(answer) = self.store.cancel(id).await? else { return Ok(()) };
        let open = self.model.job(number).filter(|job| job.is_open());
        compare(&answer, &open.map(|job| job.state = State::Cancelled).is_some(), format_args!("cancelling {number}"))
    }

    async fn complete(&mut self, lease: Leased) -> Result<(), Failed> {
        let Some((_, lease)) = self.leased(lease) else { return Ok(()) };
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
        core::mem::replace(current, self.store.worker(worker_config())).close().await?;
        let now = self.model.now;
        for (holder, lease) in &self.leases {
            if *holder == worker
                && self.active.remove(&lease.delivery).is_some()
                && let Some(job) = self.model.holder(lease.delivery)
            {
                job.release(now);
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
            Command::Settle { lease, outcome } => self.settle(*lease, outcome).await?,
            Command::Operate { lease, operation, delay, is_replaying, has_result } if !S::IS_STREAM => {
                self.sent += 1;
                self.operate(*lease, (operation, *delay), *is_replaying, has_result.then(|| self.sent.to_string())).await?;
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
            Command::Pass { steps } => {
                self.model.now += TIME_STEP * *steps;
                self.store.pass(TIME_STEP * *steps).await?;
            }
            Command::Lapse => {
                self.model.now += LEASE;
                self.store.pass(LEASE).await?;
                let renewed = self.model.now + LEASE;
                self.model.jobs.iter_mut().filter(|job| S::IS_RENEWED && matches!(job.state, State::Held { .. })).for_each(|job| job.due = renewed);
            }
            Command::Stop { worker } => self.restart(*worker).await?,
            Command::Maintain => self.store.maintain().await?,
            Command::Operate { .. } | Command::Signal { .. } | Command::MoveGroup { .. } => {}
        }
        self.model.unblock();
        self.compare_state(command).await
    }

    async fn compare_state(&self, command: &Command) -> Result<(), Failed> {
        let letters = self.store.dead_letters().await?;
        let dead = letters.iter().map(|letter| letter.decode::<u32>().map(|number| (number, (letter.attempt.get(), letter.cause)))).collect::<Result<BTreeMap<_, _>, _>>()?;
        let expected = self.model.jobs.iter().filter_map(|job| if let State::Dead(cause) = job.state { Some((job.number, (job.attempt, cause))) } else { None }).collect();
        compare(&dead, &expected, format_args!("dead letters after {command:?}"))?;
        self.store.counts().await?.map_or(Ok(()), |counts| compare(&counts, &self.model.counts(S::IS_STREAM), format_args!("counts after {command:?}")))
    }

    async fn drain(&mut self) -> Result<(), Failed> {
        self.apply(&Command::Send { key: None, delay: 0 }).await?;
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
    let mut run = Run { store, model: Model::default(), workers, leases: Vec::new(), active: BTreeMap::new(), sent: 0 };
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
    let named = |kind| select(OPERATION_NAMES).prop_map(move |name| Operation { kind, name: name.to_owned() });
    prop_oneof![3 => named(OperationKind::Step), 1 => Just(Operation { kind: OperationKind::Sleep, name: "sleep".to_owned() }), 2 => named(OperationKind::Wait)]
}

pub fn commands() -> impl Strategy<Value = Vec<Command>> { (select(vec![1_u32, 8, 24]), select(vec![1_u32, 4])).prop_flat_map(|(workflow, disruption)| vec(command(workflow, disruption), 1..60)) }

fn command(workflow: u32, disruption: u32) -> impl Strategy<Value = Command> {
    let worker = 0_usize..2;
    prop_oneof![
        8 => (select(vec![None, None, Some("order"), Some("refund")]), select(vec![0_u32, 0, 0, 1, 3])).prop_map(|(key, delay)| Command::Send { key, delay }),
        10 => worker.clone().prop_map(|worker| Command::Take { worker }),
        8 => (leased(), outcome()).prop_map(|(lease, outcome)| Command::Settle { lease, outcome }),
        workflow => (leased(), operation(), 0_u32..4, select(vec![true, true, true, true, false]), select(vec![true, true, true, false]))
            .prop_map(|(lease, operation, delay, is_replaying, has_result)| Command::Operate { lease, operation, delay, is_replaying, has_result }),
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
