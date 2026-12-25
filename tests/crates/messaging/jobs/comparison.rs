use core::mem;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::value::to_raw_value;
use tokio::time::{sleep, timeout};
use zirbana_jobs::{ErrorCode, JobStatus, Lease, NewJob, Operation, OperationKind, Outcome, PositiveDuration, RetryPolicy, SignalResult, Worker, WorkerConfig};

use crate::commands::{Chosen, Command, STEP, positive};
use crate::model::{ATTEMPTS, BACKOFF, Job, Model, State};
use crate::{Failed, Store, work};

// --- [VALUES] --------------------------------------------------------------------------

const TICK: Duration = Duration::from_millis(1);
const LEASE: Duration = Duration::from_hours(6);
const NUMBER: &str = "number";

// --- [TYPES] ---------------------------------------------------------------------------

struct Run<'store, S> {
    store: &'store S,
    model: Model,
    workers: [Worker; 2],
    leases: Vec<(usize, Lease)>,
    in_hand: BTreeSet<String>,
    sent: u32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn config() -> WorkerConfig {
    let retry = RetryPolicy { attempts: ATTEMPTS, initial: positive(BACKOFF), cap: positive(BACKOFF), ..RetryPolicy::default() };
    WorkerConfig { lease: positive(LEASE), poll_interval: positive(TICK), grace_period: positive(TICK), retry, ..WorkerConfig::default() }
}

impl<S: Store> Run<'_, S> {
    fn next(&self) -> Vec<u32> { self.model.clone().lease(S::IS_STREAM, S::LEASE_SCAN) }

    const fn numbered(&mut self) -> u32 {
        self.sent += 1;
        self.sent
    }

    async fn pass(&mut self, time: Duration) -> Result<(), Failed> {
        self.model.now += time;
        Ok(self.store.pass(time).await?)
    }

    async fn leased(&mut self, chosen: Chosen) -> Result<Option<(usize, Lease)>, Failed> {
        if self.in_hand.is_empty() && !matches!(chosen, Chosen::Any(_)) {
            self.take(self.leases.len() % 2).await?;
        }
        Ok(chosen.of(&self.leases, |(_, lease)| self.in_hand.contains(&lease.delivery)).cloned())
    }

    fn named(&self, chosen: Chosen, fits: impl Fn(&Job) -> bool) -> Option<(u32, String)> {
        let job = chosen.of(&self.model.jobs, |known| known.id.is_some() && fits(known))?;
        Some((job.number, job.id.clone()?))
    }

    async fn send(&mut self, key: Option<&'static str>, delay: u32) -> Result<(), Failed> {
        let number = self.numbered();
        let numbered = NewJob::new(&number)?.with_header(NUMBER.to_owned(), number.to_string());
        let sending = NewJob { key: key.map(str::to_owned), delay: PositiveDuration::new(STEP * delay).filter(|_| !S::IS_STREAM), ..numbered };
        let id = self.store.send(&sending).await?;
        if S::IS_STREAM {
            self.model.log.push((number, key));
            return Ok(());
        }
        let holder = self.model.open().find(|job| key.is_some() && job.key == key).and_then(|job| job.id.clone());
        match holder {
            Some(held) if S::ANSWERS_SENDERS => assert_eq!(id, held, "a key names the job that holds it"),
            Some(held) => assert_ne!(id, held, "another database accepts a send before it knows who holds its key"),
            None => self.model.jobs.push(Job { id: Some(id), ..Job::new(number, key, self.model.now + STEP * delay) }),
        }
        Ok(())
    }

    async fn take(&mut self, worker: usize) -> Result<(), Failed> {
        while self.next().is_empty() && self.model.open().any(|job| job.state == State::Waiting && job.due > self.model.now) {
            self.pass(STEP).await?;
        }
        let mut leased = self.model.clone();
        let expected = leased.lease(S::IS_STREAM, S::LEASE_SCAN);
        let (Some(client), false) = (self.workers.get(worker), expected.is_empty()) else { return Ok(()) };
        let envelope = work(client).await?;
        let number = envelope.decode::<u32>()?;
        assert!(expected.contains(&number), "{number} was handed over where {expected:?} is next: {:#?}", self.model);
        self.model = leased;
        let now = self.model.now;
        if let Some(job) = self.model.job(number) {
            (job.attempt, job.due, job.state) = (job.attempt + 1, now + LEASE, State::Held { delivery: envelope.lease.delivery.clone(), replayed: 0 });
            let known = (job.id.get_or_insert_with(|| envelope.lease.id.clone()).clone(), *job.enqueued.get_or_insert(envelope.enqueued), job.attempt, job.origin(), Some(number.to_string()));
            let handed = (envelope.lease.id.clone(), envelope.enqueued, envelope.lease.attempt.get(), envelope.position, envelope.headers.get(NUMBER).cloned());
            assert_eq!(handed, known, "the delivery of {number}");
        }
        assert!(self.leases.iter().all(|(_, earlier)| earlier.delivery != envelope.lease.delivery), "every attempt has a delivery of its own");
        self.in_hand.insert(envelope.lease.delivery.clone());
        self.leases.push((worker, envelope.lease));
        Ok(())
    }

    async fn complete_in_transaction(&mut self, lease: &Lease) {
        let Some(answer) = self.store.complete(lease).await else { return };
        let (is_repeated, is_refused) = (self.model.is_done(&lease.delivery), self.model.holder(&lease.delivery).is_some_and(|job| job.has_unread_steps()));
        let expected = if is_refused { Err(ErrorCode::NonDeterministic) } else { self.model.settle(&lease.delivery, Outcome::Completed).map(|()| !is_repeated) };
        assert_eq!(answer.map_err(|error| error.code()), expected.map_err(Some), "completing {lease:?} in a transaction");
    }

    async fn settle(&mut self, chosen: Chosen, outcome: Outcome, is_in_transaction: bool) -> Result<(), Failed> {
        let Some((worker, lease)) = self.leased(chosen).await? else { return Ok(()) };
        if is_in_transaction && outcome == Outcome::Completed {
            self.complete_in_transaction(&lease).await;
        }
        let Some(client) = self.workers.get(worker) else { return Ok(()) };
        let answer = client.complete(lease.completion(outcome)).await.map_err(|error| error.code());
        let expected = if self.in_hand.remove(&lease.delivery) { self.model.settle(&lease.delivery, outcome) } else { Err(ErrorCode::LeaseExpired) };
        assert!(expected == Err(ErrorCode::NonDeterministic) || answer == expected.map_err(Some), "{answer:?} to {outcome:?} of {lease:?}, where {expected:?} is due");
        Ok(())
    }

    async fn operate(&mut self, chosen: Chosen, stated: (Operation, u32), is_replaying: bool, result: Option<String>) -> Result<(), Failed> {
        let Some((worker, lease)) = self.leased(chosen).await? else { return Ok(()) };
        let recorded = self.model.holder(&lease.delivery).and_then(|job| match job.state {
            State::Held { replayed, .. } => job.steps.get(replayed).map(|step| step.operation.clone()),
            _ => None,
        });
        let (operation, delay) = (recorded.filter(|_| is_replaying).unwrap_or(stated.0), STEP * stated.1);
        let Some(client) = self.workers.get(worker) else { return Ok(()) };
        let recording = result.as_deref().map(to_raw_value).transpose()?;
        let answer = match operation.kind {
            OperationKind::Step => client.step(&lease, &operation.name, recording).await.map(|held| held.map(|text| text.get().trim_matches('"').to_owned())),
            OperationKind::Sleep => client.sleep(&lease, positive(delay)).await.map(|woke| woke.then(|| "true".to_owned())),
            OperationKind::Wait => client.wait(&lease, &operation.name, positive(delay)).await.map(|received| {
                received.map(|received| match received {
                    SignalResult::Signal(payload) => payload.get().to_owned(),
                    SignalResult::Timeout => "timeout".to_owned(),
                })
            }),
        };
        let expected = if self.in_hand.contains(&lease.delivery) { self.model.operate(&lease.delivery, &operation, delay, result) } else { Err(ErrorCode::LeaseExpired) };
        if self.model.holder(&lease.delivery).is_none() {
            self.in_hand.remove(&lease.delivery);
        }
        assert_eq!(answer.map_err(|error| error.code()), expected.clone().map_err(Some), "{operation} of {lease:?}: {:#?}", self.model);
        if expected == Err(ErrorCode::NonDeterministic) {
            timeout(Duration::from_secs(30), async {
                while self.store.dead_letters().await?.iter().all(|letter| letter.id != lease.id) {
                    sleep(TICK).await;
                }
                Ok::<_, Failed>(())
            })
            .await??;
        }
        Ok(())
    }

    async fn end(&mut self, worker: usize, is_killed: bool) -> Result<(), Failed> {
        let next = self.store.worker(config());
        let Some(former) = self.workers.get_mut(worker).map(|held| mem::replace(held, next)) else { return Ok(()) };
        let now = self.model.now;
        if is_killed {
            drop(former)
        } else {
            former.close().await?
        }
        for (_, lease) in self.leases.iter().filter(|(holder, _)| *holder == worker) {
            if self.in_hand.remove(&lease.delivery) && !is_killed {
                self.model.holder(&lease.delivery).into_iter().for_each(|job| job.released(now));
            }
        }
        Ok(())
    }

    async fn apply(&mut self, command: &Command) -> Result<(), Failed> {
        self.pass(TICK).await?;
        match command {
            Command::Send { key, delay } => self.send(*key, *delay).await?,
            Command::Take { worker } => self.take(*worker).await?,
            Command::Settle { lease, outcome, is_in_transaction } => self.settle(*lease, *outcome, *is_in_transaction).await?,
            Command::Operate { lease, operation, delay, is_replaying, has_result } if !S::IS_STREAM => {
                let result = has_result.then_some(self.numbered().to_string());
                self.operate(*lease, (operation.clone(), *delay), *is_replaying, result).await?;
            }
            Command::Signal { name } if !S::IS_STREAM => {
                let payload = self.numbered();
                let woken = self.model.signal(name, payload);
                assert_eq!(self.store.signal(name, payload).await?, if S::ANSWERS_SENDERS { woken } else { 0 }, "jobs woken by {name}");
            }
            Command::Replay { job } => {
                let Some((number, id)) = self.named(*job, |letter| matches!(letter.state, State::Dead(_))) else { return Ok(()) };
                assert_eq!(self.store.replay(&id).await?, self.model.replay(number), "replay of {number}");
            }
            Command::Cancel { job } => {
                let Some((number, id)) = self.named(*job, Job::is_open) else { return Ok(()) };
                if let Some(answer) = self.store.cancel(&id).await? {
                    let open = self.model.job(number).filter(|held| held.is_open());
                    assert_eq!(answer, open.map(|held| held.state = State::Cancelled).is_some(), "cancelling {number}");
                }
            }
            Command::MoveGroup { to } if S::IS_STREAM => assert_eq!(self.store.move_group(*to).await?, self.model.move_group(*to), "moving the group to {to:?}"),
            Command::Pass { steps } => self.pass(STEP * *steps).await?,
            Command::Lapse => {
                self.pass(LEASE).await?;
                self.in_hand.retain(|_| S::LAPSED_LEASES_HOLD);
            }
            Command::End { worker, is_killed } => self.end(*worker, *is_killed).await?,
            Command::Maintain => self.store.maintain().await?,
            Command::Operate { .. } | Command::Signal { .. } | Command::MoveGroup { .. } => {}
        }
        self.agrees(command).await
    }

    async fn agrees(&self, command: &Command) -> Result<(), Failed> {
        let letters = self.store.dead_letters().await?;
        let dead = letters.iter().map(|letter| {
            let origin = letter.stream.as_ref().map(|read| read.position);
            Ok::<_, Failed>((letter.decode::<u32>()?, (letter.attempt.get(), letter.cause, Some(letter.id.clone()), Some(letter.enqueued), origin, letter.headers.get(NUMBER).cloned())))
        });
        let expected = self.model.jobs.iter().filter_map(|job| {
            let State::Dead(cause) = job.state else { return None };
            Some((job.number, (job.attempt, cause, job.id.clone(), job.enqueued, job.origin(), Some(job.number.to_string()))))
        });
        assert_eq!(dead.collect::<Result<BTreeMap<_, _>, _>>()?, expected.collect::<BTreeMap<_, _>>(), "dead letters after {command:?}: {:#?}", self.model);
        if let Some(counts) = self.store.counts().await? {
            assert_eq!(counts, self.model.counts(S::IS_STREAM), "counts after {command:?}: {:#?}", self.model);
        }
        Ok(())
    }

    async fn drained(&mut self) -> Result<(), Failed> {
        self.apply(&Command::Send { key: None, delay: 0 }).await?;
        let last = self.sent;
        while !matches!(self.model.job(last), Some(Job { state: State::Held { .. }, .. })) && !self.next().is_empty() {
            self.apply(&Command::Take { worker: 0 }).await?;
        }
        for job in &self.model.jobs {
            let Some(status) = self.store.status(job.id.as_deref().unwrap_or_default()).await? else { continue };
            let is_agreed = match (&job.state, status) {
                (State::Waiting, JobStatus::Pending { leased: false }) | (State::Done { .. }, JobStatus::Completed { .. }) | (State::Cancelled, JobStatus::Cancelled { .. }) => true,
                (State::Held { .. }, JobStatus::Pending { leased }) => leased == (job.due > self.model.now),
                (State::Dead(cause), JobStatus::Failed { cause: reported, .. }) => *cause == reported,
                _ => false,
            };
            assert!(is_agreed, "{status:?} of {job:?}");
        }
        if self.next().is_empty() {
            let [idle, _] = &self.workers;
            let unexpected = timeout(Duration::from_millis(20), work(idle)).await;
            assert!(unexpected.is_err(), "{unexpected:?} was handed over with nothing due: {:#?}", self.model);
        }
        Ok(())
    }
}

pub async fn follows<S: Store>(store: &S, commands: &[Command]) -> Result<(), Failed> {
    let workers = [store.worker(config()), store.worker(config())];
    let mut run = Run { store, model: Model::default(), workers, leases: Vec::new(), in_hand: BTreeSet::new(), sent: 0 };
    for command in commands {
        run.apply(command).await?;
    }
    run.drained().await
}
