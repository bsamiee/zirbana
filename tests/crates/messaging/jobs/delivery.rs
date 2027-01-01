use core::{cell::RefCell, mem::replace, num::NonZero, time::Duration};
use std::collections::{BTreeMap, btree_map::Entry};

use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy, any, prop_assert, prop_assert_eq, prop_oneof};
use proptest::property_test;
use proptest::sample::{Index, select};
use proptest::test_runner::{TestCaseError, TestCaseResult};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_faults::block_on_paused;
use zirbana_jobs::{
    CancellationReason, DeadLetterCause, Delivery, EffectOutcome, ErrorCode, JobStatus, JobsError, MemoryQueue, NewJob, Outcome, PendingEffect, PositiveDuration, Replay, RetryPolicy, SignalResult,
    Worker, WorkerConfig,
};

use crate::store::{LEASE, RETENTION, Store};

// --- [VALUES] --------------------------------------------------------------------------

const TICK: Duration = Duration::from_millis(1);
const TIME_STEP: Duration = Duration::from_secs(30);
const LONGEST_WAIT: u32 = 5;
const ATTEMPTS: NonZero<u32> = NonZero::new(2).unwrap();
const BACKOFF: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COMMANDS]

#[derive(Debug, Clone)]
pub(crate) struct History(Vec<Command>);

impl History {
    pub(crate) fn drawn() -> impl Strategy<Value = Self> { select(vec![1_u32, 12, 24]).prop_flat_map(|workflow| vec(command(workflow), 1..100)).prop_map(Self) }

    pub(crate) async fn ends_each_job_once(&self, store: &impl Store) -> TestCaseResult {
        let workers = [(); 2].map(|()| store.worker(worker_config()));
        let mut run = Run { store, workers, now: Duration::ZERO, turn: 0, jobs: Vec::new(), held: Vec::new(), signals: BTreeMap::new(), charges: RefCell::default() };
        for command in &self.0 {
            run.apply(command).await?;
        }
        run.finish().await
    }
}

#[derive(Debug, Clone)]
enum Command {
    Send { key: Option<Key>, delay: u32, deadline: Option<u32> },
    Take { worker: usize },
    Settle { held: Index, outcome: Outcome },
    Operate { held: Index, operation: Operation, steps: u32 },
    Signal { name: &'static str },
    Replay { letter: Index },
    Cancel { job: Index },
    Pass { time: Duration },
    Stop { worker: usize },
}

#[derive(Debug, Clone, Copy)]
struct Key {
    name: &'static str,
    retention: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Operation {
    Step(&'static str),
    Charge,
    Sleep,
    Wait(&'static str),
}

// --- [JOBS]

#[derive(Debug)]
struct Job {
    id: Uuid,
    key: Option<&'static str>,
    key_retention: Duration,
    lifetime: Option<PositiveDuration>,
    deadline: Option<Duration> = None,
    due: Duration = Duration::ZERO,
    attempt: u32 = 0,
    holder: Option<Uuid> = None,
    steps: BTreeMap<(usize, Operation), Step> = BTreeMap::new(),
    end: Option<Result<(), DeadLetterCause>> = None,
    ended_at: Duration = Duration::ZERO,
}

impl Job {
    fn holds(&self, delivery: Uuid) -> bool { self.end.is_none() && self.holder == Some(delivery) }
    fn is_leased(&self, now: Duration) -> bool { self.holder.is_some() && self.due > now }
    fn is_late(&self, now: Duration) -> bool { self.deadline.is_some_and(|deadline| deadline <= now) }
    fn is_spent(&self, now: Duration) -> bool { self.attempt == ATTEMPTS.get() && !self.is_leased(now) }
    fn claims(&self, key: Option<&str>, now: Duration) -> bool { key.is_some() && self.key == key && (self.end.is_none() || self.ended_at + self.key_retention > now) }
    fn open_charges(&self) -> impl Iterator<Item = u32> { self.steps.iter().filter(|((_, operation), step)| *operation == Operation::Charge && step.answer.is_none()).map(|(_, step)| step.turn) }
    fn is_letter(&self) -> bool { self.open_charges().next().is_some() || self.end.is_some_and(|end| end.is_err_and(|cause| cause != DeadLetterCause::Cancelled)) }

    fn finish(&mut self, end: Result<(), DeadLetterCause>, now: Duration) { (self.end, self.ended_at) = (Some(end), now); }

    fn enqueue(&mut self, now: Duration, delay: Duration) {
        (self.attempt, self.end, self.deadline) = (0, None, self.lifetime.map(|length| now + length.get()));
        self.requeue(now + delay);
    }

    fn requeue(&mut self, due: Duration) { (self.holder, self.due) = (None, self.deadline.map_or(due, |deadline| deadline.min(due))); }

    fn retry(&mut self, due: Duration, now: Duration) {
        let exhausted = if self.is_late(now) { DeadLetterCause::Expired } else { DeadLetterCause::Attempts };
        if self.attempt < ATTEMPTS.get() { self.requeue(due) } else { self.finish(Err(exhausted), now) }
    }

    fn release(&mut self, due: Duration) {
        self.attempt -= 1;
        self.requeue(due);
    }

    fn read(&mut self, place: (usize, Operation), until: Duration, now: Duration, turn: u32, signals: &BTreeMap<&'static str, (Duration, u32)>) -> Option<Answer> {
        let is_known = self.steps.contains_key(&place);
        let step = self.steps.entry(place).or_insert(Step { turn, until, answer: None });
        let (turn, until, elapsed) = (step.turn, step.until, (step.until <= now).then_some(Answer::Elapsed));
        step.answer = step.answer.or_else(|| match place.1 {
            Operation::Step(_) => Some(Answer::Value(turn)),
            Operation::Charge => is_known.then_some(Answer::Value(turn)),
            Operation::Sleep => elapsed,
            Operation::Wait(name) => signals.get(name).filter(|(sent, _)| *sent <= until).map(|(_, payload)| Answer::Value(*payload)).or(elapsed),
        });
        let answer = step.answer;
        match (answer, place.1) {
            (Some(_), _) => {}
            (None, Operation::Charge) => self.retry(now + BACKOFF, now),
            (None, Operation::Step(_) | Operation::Sleep | Operation::Wait(_)) => self.release(until),
        }
        answer
    }
}

#[derive(Debug)]
struct Step {
    turn: u32,
    until: Duration,
    answer: Option<Answer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Elapsed,
    Value(u32),
}

// --- [RUNS]

struct Held {
    worker: usize,
    delivery: Delivery<'static>,
    read: Vec<(usize, Operation)>,
}

struct Run<'store, S> {
    store: &'store S,
    workers: [Worker; 2],
    now: Duration,
    turn: u32,
    jobs: Vec<Job>,
    held: Vec<Held>,
    signals: BTreeMap<&'static str, (Duration, u32)>,
    charges: RefCell<BTreeMap<Uuid, u32>>,
}

impl<S: Store> Run<'_, S> {
    const CHARGE: &str = "charge";

    async fn apply(&mut self, command: &Command) -> TestCaseResult {
        self.turn += 1;
        match command {
            Command::Send { key, delay, deadline } => self.send(*key, *delay, *deadline).await?,
            Command::Take { worker } => self.take(*worker).await?,
            Command::Settle { held, outcome } => self.settle(pick(*held, self.held.len()), outcome).await?,
            Command::Operate { .. } | Command::Signal { .. } if self.store.window().is_some() => {}
            Command::Operate { held, operation, steps } => self.operate(pick(*held, self.held.len()), *operation, TIME_STEP * *steps).await?,
            Command::Signal { name } => self.signal(name).await?,
            Command::Replay { letter } => self.replay(*letter).await?,
            Command::Cancel { job } => self.cancel(*job).await?,
            Command::Pass { time } => self.pass(*time).await?,
            Command::Stop { worker } => self.stop(*worker).await?,
        }
        self.observe().await
    }

    async fn send(&mut self, key: Option<Key>, delay: u32, deadline: Option<u32>) -> TestCaseResult {
        let (now, number, is_stream) = (self.now, self.jobs.len(), self.store.window().is_some());
        let length = |steps: u32| PositiveDuration::new(TIME_STEP * steps).filter(|_| !is_stream);
        let (delay, lifetime, retention) = (length(delay), deadline.and_then(length), key.and_then(|key| length(key.retention)));
        let job = NewJob::new(&number)?;
        let job = match (key, retention) {
            (Some(key), Some(retention)) => job.with_retained_key(key.name.to_owned(), retention),
            (Some(key), None) => job.with_key(key.name.to_owned()),
            (None, _) => job,
        };
        let job = delay.into_iter().fold(job, NewJob::with_delay);
        let id = self.store.send(&lifetime.into_iter().fold(job, NewJob::with_deadline)).await?;
        let key = key.map(|key| key.name);
        let twin = self.jobs.iter().position(|job| !is_stream && job.claims(key, now));
        prop_assert_eq!(self.jobs.iter().position(|job| job.id == id), twin, "the job that answers send {} under the key {:?}", number, key);
        self.jobs.extend(twin.is_none().then(|| {
            let mut job = Job { id, key, key_retention: retention.map_or(Duration::ZERO, PositiveDuration::get), lifetime, .. };
            job.enqueue(now, delay.map_or(Duration::ZERO, PositiveDuration::get));
            job
        }));
        Ok(())
    }

    fn open(&self) -> impl Iterator<Item = (usize, &Job)> { self.jobs.iter().enumerate().filter(move |(_, job)| job.end.is_none() && !job.is_spent(self.now)) }

    fn due(&self) -> Vec<usize> {
        let is_stream = self.store.window().is_some();
        let is_behind = |number: usize, job: &Job| {
            let mut others = self.open().filter(|&(other, ahead)| other != number && ahead.key == job.key);
            is_stream && job.key.is_some() && job.holder.is_none() && others.any(|(other, ahead)| other < number || ahead.holder.is_some())
        };
        let ready = self.open().filter(|&(number, job)| job.due <= self.now && !job.is_late(self.now) && !is_behind(number, job)).collect::<Vec<_>>();
        let first = ready.iter().map(|(_, job)| job.due).min();
        ready.into_iter().filter(|(_, job)| is_stream || Some(job.due) == first).map(|(number, _)| number).collect()
    }

    async fn take(&mut self, worker: usize) -> TestCaseResult {
        let (due, window) = (self.due(), self.store.window());
        let limit = self.open().next().zip(window).map(|((first, _), window)| first + window);
        let is_reached = due.iter().any(|&number| limit.is_none_or(|limit| number < limit));
        let Some(client) = self.workers.get(worker).filter(|_| is_reached) else { return Ok(()) };
        let polled = timeout(Duration::from_secs(20), client.poll(1)).await.map_err(|_late| TestCaseError::fail(format!("no worker gets any of {due:?}")))?;
        let delivery = polled?.ok_or(JobsError::UnsupportedOperation { operation: "hand a job over once its worker ended" })?;
        let envelope = delivery.envelope();
        let (number, lease, position) = (envelope.decode::<usize>()?, envelope.lease, envelope.position);
        prop_assert!(due.contains(&number), "job {} is handed over where {:?} come first", number, due);
        let Some(job) = self.jobs.get_mut(number) else { return Ok(()) };
        job.id = position.map_or(job.id, |_| lease.id);
        job.attempt += 1;
        let handed = (lease.id, lease.attempt.get(), position.and_then(|position| usize::try_from(position).ok()));
        prop_assert_eq!(handed, (job.id, job.attempt, window.map(|_| number)), "the ID, attempt and position of job {}", number);
        (job.holder, job.due) = (Some(lease.delivery), self.now.saturating_add(S::HOLDS));
        self.held.push(Held { worker, delivery, read: Vec::new() });
        Ok(())
    }

    async fn cancel(&mut self, job: Index) -> TestCaseResult {
        let mut taken = self.jobs.iter_mut().filter(|job| job.attempt > 0).collect::<Vec<_>>();
        let Some(job) = pick(job, taken.len()).and_then(|at| taken.get_mut(at)) else { return Ok(()) };
        let is_cancelled = self.store.cancel(job.id).await?;
        prop_assert_eq!(is_cancelled, job.end.is_none(), "cancelling {:?}", job);
        if is_cancelled {
            job.finish(Err(DeadLetterCause::Cancelled), self.now);
        }
        Ok(())
    }

    async fn replay(&mut self, letter: Index) -> TestCaseResult {
        let (now, letters) = (self.now, self.store.dead_letters().await?);
        let Some(letter) = pick(letter, letters.len()).and_then(|at| letters.get(at)) else { return Ok(()) };
        let dead = self.jobs.iter().find(|job| job.id == letter.id);
        prop_assert_eq!(dead.and_then(|job| job.end), Some(Err(letter.cause)), "how {:?} ended", letter);
        let key = dead.and_then(|job| job.key).filter(|_| self.store.window().is_none());
        let is_in_use = self.jobs.iter().any(|job| job.id != letter.id && job.claims(key, now));
        let expected = match (letter.cause == DeadLetterCause::Cancelled, is_in_use) {
            (true, _) => Replay::Unavailable,
            (false, true) => Replay::KeyInUse,
            (false, false) => Replay::Queued,
        };
        prop_assert_eq!(self.store.replay(letter.occurrence()).await?, expected, "replaying {:?}", letter);
        self.jobs.iter_mut().filter(|job| job.id == letter.id && expected == Replay::Queued).for_each(|job| job.enqueue(now, Duration::ZERO));
        Ok(())
    }

    async fn settle(&mut self, held: Option<usize>, outcome: &Outcome) -> TestCaseResult {
        let Some(Held { delivery, read, .. }) = held.map(|at| self.held.swap_remove(at)) else { return Ok(()) };
        let (now, lease) = (self.now, delivery.envelope().lease);
        let answer = delivery.complete(outcome.clone()).await.map_err(|error| error.code());
        let Some(job) = self.jobs.iter_mut().find(|job| job.holds(lease.delivery)) else {
            prop_assert_eq!(answer, Err(Some(ErrorCode::LeaseExpired)), "{:?} of {:?}, which lost its job", outcome, lease);
            return Ok(());
        };
        let has_skipped = *outcome == Outcome::Completed && job.steps.keys().any(|place| !read.contains(place));
        prop_assert_eq!(answer, if has_skipped { Err(Some(ErrorCode::NonDeterministic)) } else { Ok(()) }, "{:?} of {:?}", outcome, job);
        match outcome {
            Outcome::Retry { delay, .. } => job.retry(now + delay.unwrap_or(BACKOFF), now),
            Outcome::Failed { .. } => job.finish(Err(DeadLetterCause::Failed), now),
            Outcome::Completed if !has_skipped => job.finish(Ok(()), now),
            Outcome::Completed | Outcome::Diverged => job.finish(Err(DeadLetterCause::Diverged), now),
        }
        Ok(())
    }

    async fn operate(&mut self, held: Option<usize>, declared: Operation, length: Duration) -> TestCaseResult {
        let Some(Held { worker, mut delivery, mut read }) = held.map(|at| self.held.swap_remove(at)) else { return Ok(()) };
        let (now, turn, lease) = (self.now, self.turn, delivery.envelope().lease);
        let job = self.jobs.iter_mut().find(|job| job.holds(lease.delivery));
        let unread = job.as_ref().and_then(|job| job.steps.keys().find(|place| !read.contains(place)));
        let operation = unread.map_or(declared, |&(_, operation)| operation);
        let place = (read.iter().filter(|(_, earlier)| *earlier == operation).count(), operation);
        let charges = &self.charges;
        let answer = match operation {
            Operation::Charge => {
                let lookup = async |key: Uuid, receipt: Option<&str>| {
                    let charge = charges.borrow().get(&key).copied().filter(|charge| receipt == Some(charge.to_string().as_str()));
                    Ok::<_, JobsError>(charge.map(|result| EffectOutcome::Applied { result, receipt: None }))
                };
                let dispatch = async |key: Uuid| {
                    charges.borrow_mut().insert(key, turn);
                    Ok(EffectOutcome::Unknown { receipt: Some(turn.to_string()) })
                };
                let charged = delivery.step_external(Self::CHARGE, lookup, dispatch).await;
                match charged.map_err(JobsError::from) {
                    Ok(value) => Ok(Some((delivery, Answer::Value(value)))),
                    Err(unknown @ JobsError::ExternalUnknown { .. }) => delivery.complete(unknown.into()).await.map(|()| None),
                    Err(refused) => Err(refused),
                }
            }
            Operation::Step(name) => {
                let recorded = delivery.step(name, async |_| Ok::<_, JobsError>(turn)).await;
                recorded.map(|value| Some((delivery, Answer::Value(value)))).map_err(JobsError::from)
            }
            Operation::Sleep => delivery.sleep(length).await.map(|resumed| Some((resumed, Answer::Elapsed))),
            Operation::Wait(name) => delivery.wait(name, positive(length)).await.map(|(resumed, received)| match received {
                SignalResult::Signal(payload) => Some((resumed, payload.get().parse().map_or(Answer::Elapsed, Answer::Value))),
                SignalResult::Timeout => Some((resumed, Answer::Elapsed)),
            }),
        };
        let (answer, resumed) = match answer {
            Ok(resumed) => {
                let (delivery, answer) = resumed.unzip();
                (Ok(answer), delivery)
            }
            Err(JobsError::Revoked { reason: CancellationReason::Suspended, .. }) => (Ok(None), None),
            Err(error) => (Err(error.code()), None),
        };
        let expected = job.map(|job| job.read(place, now + length, now, turn, &self.signals)).ok_or(Some(ErrorCode::LeaseExpired));
        prop_assert_eq!(answer, expected, "{:?} of {:?}", place, lease);
        read.push(place);
        self.held.extend(resumed.map(|delivery| Held { worker, delivery, read }));
        Ok(())
    }

    async fn signal(&mut self, name: &'static str) -> TestCaseResult {
        let (now, turn) = (self.now, self.turn);
        self.store.signal(name, turn).await?;
        let Entry::Vacant(first) = self.signals.entry(name) else { return Ok(()) };
        first.insert((now, turn));
        let awaits = |job: &Job| job.steps.iter().any(|((_, operation), step)| *operation == Operation::Wait(name) && step.answer.is_none() && step.until >= now);
        self.jobs.iter_mut().filter(|job| job.end.is_none() && job.holder.is_none() && awaits(job)).for_each(|job| job.due = job.due.min(now));
        Ok(())
    }

    async fn stop(&mut self, worker: usize) -> TestCaseResult {
        let (now, Some(current)) = (self.now, self.workers.get_mut(worker)) else { return Ok(()) };
        replace(current, self.store.worker(worker_config())).close().await?;
        for Held { delivery, .. } in self.held.extract_if(.., |held| held.worker == worker) {
            self.jobs.iter_mut().filter(|job| job.holds(delivery.envelope().lease.delivery)).for_each(|job| job.release(now));
        }
        Ok(())
    }

    async fn pass(&mut self, time: Duration) -> TestCaseResult {
        self.now += time + TICK;
        Ok(self.store.pass(time).await?)
    }

    async fn observe(&mut self) -> TestCaseResult {
        let now = self.now;
        for job in self.jobs.iter_mut().filter(|job| job.end.is_none() && (job.is_late(now) || job.is_spent(now))) {
            let Some(end) = ended(self.store.status(job.id).await?.as_ref()) else { continue };
            let is_right = end == Err(DeadLetterCause::Expired) && job.is_late(now) || end == Err(DeadLetterCause::Attempts) && job.is_spent(now);
            prop_assert!(is_right, "the store gave {:?} to {:?} at {:?}", end, job, now);
            job.finish(end, now);
        }
        let Some(counted) = self.store.statistics().await? else { return Ok(()) };
        let count = |is_counted: fn(&Job, Duration) -> bool| self.jobs.iter().map(|job| u64::from(is_counted(job, now))).sum::<u64>();
        let ready = count(|job, now| job.end.is_none() && !job.is_leased(now) && job.due <= now);
        let waiting = count(|job, now| job.end.is_none() && !job.is_leased(now) && job.due > now);
        let leased = count(|job, now| job.end.is_none() && job.is_leased(now));
        prop_assert_eq!([counted.ready, counted.delayed + counted.suspended, counted.leased], [ready, waiting, leased], "ready, waiting and leased jobs of {:?}", &self.jobs);
        Ok(())
    }

    async fn finish(mut self) -> TestCaseResult {
        while !self.held.is_empty() {
            self.settle(Some(0), &Outcome::Completed).await?;
        }
        self.pass(TIME_STEP * LONGEST_WAIT).await?;
        self.send(None, 0, None).await?;
        self.observe().await?;
        while !self.due().is_empty() {
            self.take(0).await?;
            self.settle(self.held.len().checked_sub(1), &Outcome::Completed).await?;
            self.observe().await?;
        }
        let kept = self.store.window().map_or(RETENTION.get(), |_| Duration::from_mins(1));
        for time in [Duration::ZERO, RETENTION.get()] {
            self.pass(time).await?;
            for job in &self.jobs {
                prop_assert!(job.end.is_some(), "{:?} is open and nothing is due", job);
                let end = job.end.filter(|_| job.is_letter() || job.ended_at + kept > self.now);
                prop_assert_eq!(ended(self.store.status(job.id).await?.as_ref()), end, "how {:?} ended, unless its store forgot it", job);
            }
        }
        let letters = self.store.dead_letters().await?.into_iter().map(|letter| (letter.id, (Some(letter.cause), letter.attempt, letter.pending_effects)));
        let charges = self.charges.borrow();
        let expected = self.jobs.iter().filter(|job| job.is_letter()).map(|job| {
            let open = charges.iter().filter(|(_, charge)| job.open_charges().any(|sent| sent == **charge));
            let open = open.map(|(&key, charge)| PendingEffect { key, name: Self::CHARGE.to_owned(), parent: None, receipt: Some(charge.to_string()) });
            (job.id, (job.end.and_then(Result::err), job.attempt, open.collect::<Vec<_>>()))
        });
        prop_assert_eq!(letters.collect::<BTreeMap<_, _>>(), expected.collect::<BTreeMap<_, _>>(), "the cause, the attempts and the open charges of each dead letter");
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn ended(status: Option<&JobStatus>) -> Option<Result<(), DeadLetterCause>> {
    match status {
        Some(JobStatus::Completed { .. }) => Some(Ok(())),
        Some(JobStatus::Cancelled { .. }) => Some(Err(DeadLetterCause::Cancelled)),
        Some(JobStatus::Failed { cause, .. }) => Some(Err(*cause)),
        Some(JobStatus::Pending { .. }) | None => None,
    }
}

fn pick(index: Index, count: usize) -> Option<usize> { (count > 0).then(|| index.index(count)) }
fn positive(length: Duration) -> PositiveDuration { PositiveDuration::new(length).unwrap_or(PositiveDuration::MAX) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn worker_config() -> WorkerConfig {
    let retry = RetryPolicy { attempts: ATTEMPTS, initial: positive(BACKOFF), ..RetryPolicy::default() };
    WorkerConfig { lease: positive(LEASE), poll_interval: positive(TICK), grace_period: positive(TICK), retry, ..WorkerConfig::default() }
}

fn outcome() -> impl Strategy<Value = Outcome> {
    prop_oneof![
        4 => Just(Outcome::Completed),
        8 => Just(Outcome::Retry { delay: None, reason: None }),
        1 => (0_u32..4).prop_map(|steps| Outcome::Retry { delay: Some(TIME_STEP * steps), reason: None }),
        1 => Just(Outcome::Failed { reason: None }),
        1 => Just(Outcome::Diverged),
    ]
}

fn command(workflow: u32) -> impl Strategy<Value = Command> {
    let deadline = prop_oneof![2 => Just(None), 1 => select(vec![1_u32, 2, 4]).prop_map(Some)];
    let keys = select(vec![None, None, Some(Key { name: "order", retention: 0 }), Some(Key { name: "refund", retention: 2 })]);
    let sending = (keys, select(vec![0_u32, 0, 0, 1, 3]), deadline);
    let operation = prop_oneof![
        3 => select(vec![Operation::Step("pack"), Operation::Step("ship")]),
        1 => Just(Operation::Sleep),
        2 => select(vec![Operation::Wait("paid"), Operation::Wait("packed")]),
        2 => Just(Operation::Charge),
    ];
    let time = prop_oneof![5 => (1..=LONGEST_WAIT).prop_map(|steps| TIME_STEP * steps), 4 => Just(LEASE)];
    prop_oneof![
        6 => sending.prop_map(|(key, delay, deadline)| Command::Send { key, delay, deadline }),
        14 => (0_usize..2).prop_map(|worker| Command::Take { worker }),
        6 => (any::<Index>(), outcome()).prop_map(|(held, outcome)| Command::Settle { held, outcome }),
        workflow => (any::<Index>(), operation, 1..=LONGEST_WAIT).prop_map(|(held, operation, steps)| Command::Operate { held, operation, steps }),
        workflow.div_ceil(6) => select(vec!["paid", "packed"]).prop_map(|name| Command::Signal { name }),
        4 => any::<Index>().prop_map(|letter| Command::Replay { letter }),
        3 => any::<Index>().prop_map(|job| Command::Cancel { job }),
        8 => time.prop_map(|time| Command::Pass { time }),
        1 => (0_usize..2).prop_map(|worker| Command::Stop { worker }),
    ]
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = ProptestConfig { max_shrink_iters: 1_024, ..ProptestConfig::with_cases(1_024) })]
fn a_queue_in_memory_ends_each_job_once(#[strategy = History::drawn()] history: History) { block_on_paused(history.ends_each_job_once(&MemoryQueue::new(RETENTION)))??; }
