use core::{future::pending, time::Duration};
use std::sync::{Arc, nonpoison::Mutex};

use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use zirbana_accounts::{Guarantees, ObjectReference, Observation, Ownership, ProviderError, Refusal, Supplier};
use zirbana_faults::Failpoint;
use zirbana_provisioning::errors::{self, ChangeError, Failure, Pending};
use zirbana_provisioning::execution::{Finding, Run, Step};
use zirbana_provisioning::graph::{Action, Change, Conflict};
use zirbana_provisioning::outputs::{Outputs, Secret};
use zirbana_provisioning::record::Record;
use zirbana_provisioning::resources::Resources;
use zirbana_provisioning::supplier::Origin;
use zirbana_state::{Partition, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::procedures::{Command, Replacement, Stage};
use crate::run;
use crate::servers::{PROVIDER, Server, Servers, Update};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Machines;

impl Resources for Machines {
    type Address = String;
    type Work = Work;
    type Observed = Server;
    type Receipt = Stage;
    type Outputs = Option<ObjectReference>;
    type Secrets = Option<Secret>;
    type Supplied = String;
    type Error = Failure<String, ProviderError>;

    fn supplied(outputs: &Outputs<Self>) -> Option<String> { outputs.values.as_ref().map(|object| object.identity.id.clone()) }
    fn object(outputs: &Outputs<Self>) -> Option<&ObjectReference> { outputs.values.as_ref() }

    fn conflict(_: &String, _: Action, work: &Work) -> Conflict {
        match work {
            Work::Calls(_) => Conflict::Refuse,
            Work::Replacement(_) => Conflict::Supersede,
        }
    }

    fn within(_: &String) -> Option<Duration> { Some(Duration::from_mins(16)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::From)]
pub(super) enum Work {
    Calls(Vec<Call>),
    Replacement(Replacement),
}

impl<const COUNT: usize> From<[Call; COUNT]> for Work {
    fn from(calls: [Call; COUNT]) -> Self { Self::Calls(calls.into()) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Call {
    Enter(Stage),
    Obtain(Origin),
    AdoptOrCreate(String),
    Create(u32),
    Stop,
    Resize(u32),
    Remove,
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Outcome {
    Completed,
    Stale,
    Open,
    Irreversible,
    Unresolved,
    Underway,
    Pending(Pending),
    Expired { waited: bool },
    Rejected(String),
    Refused(Option<Refusal>),
    Abandoned(Vec<(String, Option<String>)>),
    Invalid(String),
    Unrestored(Box<[Self; 2]>),
}

impl From<Failure<String, ProviderError>> for Outcome {
    fn from(failure: Failure<String, ProviderError>) -> Self {
        match failure {
            Failure::Unrestored { failure, cleanup } => Self::Unrestored(Box::new([*failure, *cleanup].map(Self::from))),
            Failure::Effect(error) => Self::Refused(error.refusal()),
            Failure::Change(ChangeError { fault, .. }) => match fault {
                errors::Fault::Stale => Self::Stale,
                errors::Fault::Open => Self::Open,
                errors::Fault::Irreversible => Self::Irreversible,
                errors::Fault::Unresolved(_) => Self::Unresolved,
                errors::Fault::Unfinished(Pending::Underway { .. }) => Self::Underway,
                errors::Fault::Unfinished(Pending::Expired(wait)) => Self::Expired { waited: wait.is_some() },
                errors::Fault::Unfinished(pending) => Self::Pending(pending),
                errors::Fault::Rejected { reason, .. } => Self::Rejected(reason),
                errors::Fault::Abandoned(objects) => Self::Abandoned(objects.into_iter().map(|object| (object.id, object.failure)).collect()),
                fault @ (errors::Fault::Invalid(_) | errors::Fault::Unrecorded(_) | errors::Fault::Unsupplied { .. } | errors::Fault::Incomparable(_)) => Self::Invalid(fault.to_string()),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Signal {
    Stop,
    Drain,
    TakeOver,
}

#[derive(Clone)]
pub(super) struct Site {
    pub(super) memory: Memory,
    pub(super) servers: Servers,
    pub(super) point: Arc<Failpoint>,
    pub(super) route: Arc<Mutex<Option<String>>>,
    pub(super) commands: Arc<Mutex<Vec<Command>>>,
    pub(super) healthy: Instant,
    pub(super) patience: Option<Duration>,
    pub(super) settles: Option<Finding>,
    pub(super) stop: CancellationToken,
    pub(super) drain: CancellationToken,
}

impl Site {
    pub(super) fn new(guarantees: Guarantees) -> Self {
        Self {
            memory: Memory::default(),
            servers: Servers::new(guarantees),
            point: Failpoint::off(),
            route: Arc::default(),
            commands: Arc::default(),
            healthy: Instant::now(),
            patience: None,
            settles: None,
            stop: CancellationToken::new(),
            drain: CancellationToken::new(),
        }
    }

    pub(super) async fn with(guarantees: Guarantees, earlier: impl IntoIterator<Item = Work>) -> Result<Self, StateFailure> {
        let site = Self::new(guarantees);
        for work in earlier {
            assert_eq!(site.apply(work.clone()).await?, Outcome::Completed, "{work:?}");
        }
        Ok(site)
    }

    pub(super) fn behind(&self, point: &Arc<Failpoint>) -> Self {
        let (stop, drain) = (CancellationToken::new(), CancellationToken::new());
        Self { memory: self.memory.behind(point), servers: self.servers.behind(point), point: Arc::clone(point), stop, drain, ..self.clone() }
    }

    pub(super) fn environment(&self) -> Partition { over(self.memory.clone()) }

    pub(super) async fn record(&self) -> Result<Record<Machines>, StateFailure> {
        Ok(self.environment().inspect::<String, Record<Machines>>().await?.state.get(&address()).cloned().unwrap_or_default())
    }

    pub(super) async fn settled(&self) -> Result<Result<Vec<Server>, Record<Machines>>, StateFailure> {
        let record = self.record().await?;
        let is_settled = record.open().is_none() && record.abandoned.is_empty() && self.unrecorded(&record).is_empty();
        Ok(is_settled.ok_or(record).map(|()| self.servers.observed()))
    }

    pub(super) fn unrecorded(&self, record: &Record<Machines>) -> Vec<Observation<Server>> {
        let stage = record.stage::<Stage>();
        let known = [stage.as_ref().and_then(Stage::server), record.outputs().and_then(Machines::object)];
        let is_known = |found: &Observation<Server>| {
            found.owner.is_none() || known.into_iter().flatten().any(|object| object.identity == found.identity) || record.live().any(|request| request.claims_supplier(PROVIDER, None, found))
        };
        self.servers.objects().into_iter().filter(|found| !is_known(found)).collect()
    }

    pub(super) async fn change(&self, work: impl Into<Work>) -> Result<Change<Machines>, StateFailure> {
        let work = work.into();
        let action = if matches!(&work, Work::Calls(calls) if calls.ends_with(&[Call::Remove])) { Action::Remove } else { Action::Update };
        Ok(Change::over(Some(&self.record().await?), address(), action, work))
    }

    pub(super) async fn apply(&self, work: impl Into<Work>) -> Result<Outcome, StateFailure> { self.perform(&self.change(work).await?).await }
    pub(super) async fn settle(&self, change: &Change<Machines>, finding: Option<Finding>) -> Result<Outcome, StateFailure> { Self { settles: finding, ..self.clone() }.perform(change).await }

    pub(super) async fn perform(&self, change: &Change<Machines>) -> Result<Outcome, StateFailure> {
        let performing = self.run(change, async |step| match &step.change.work {
            Work::Calls(calls) => self.follow(step, calls).await,
            Work::Replacement(replacement) => self.replace(step, *replacement).await,
        });
        performing.await
    }

    pub(super) async fn run(
        &self,
        change: &Change<Machines>,
        program: impl AsyncFn(&mut Step<'_, Machines>) -> Result<Outputs<Machines>, Failure<String, ProviderError>>,
    ) -> Result<Outcome, StateFailure> {
        let (environment, ann) = (self.environment(), holder("ann"));
        let working = environment.claim_until::<String, Record<Machines>>(Scope::everything(), &ann, pending::<()>()).await?.during(async |claim| {
            let run = Run { stop: self.stop.clone(), drain: Some(self.drain.clone()), patience: self.patience, settles: self.settles.clone(), ..run(Some(claim)) };
            Ok::<_, StateFailure>(change.clone().perform(&run, program).await)
        });
        Ok(working.await?.map_or_else(Outcome::from, |_| Outcome::Completed))
    }

    pub(super) async fn follow(&self, step: &mut Step<'_, Machines>, calls: &[Call]) -> Result<Outputs<Machines>, Failure<String, ProviderError>> {
        let servers: &dyn Supplier<Server> = &self.servers;
        let mut held = step.record.outputs().and_then(Machines::object).cloned();
        for call in calls {
            held = match (call, held) {
                (Call::Obtain(origin), held) => {
                    let current = held.filter(|held| match origin {
                        Origin::Create => true,
                        Origin::Adopt { id, .. } => held.identity.has_id(id),
                        Origin::Existing(_) => false,
                    });
                    Some(match step.obtain(servers, origin, current).await? {
                        Some((server, _)) => server,
                        None => step.create(servers, 1).await?.0,
                    })
                }
                (Call::AdoptOrCreate(id), _) => match step.obtain(servers, &Origin::Adopt { id: id.clone(), mark: None }, None).await {
                    Ok(Some((server, _))) => Some(server),
                    Ok(None) | Err(_) => Some(step.create(servers, 1).await?.0),
                },
                (Call::Create(size), _) => Some(step.create(servers, *size).await?.0),
                (Call::Enter(stage), held) => {
                    step.enter(stage).await?;
                    held
                }
                (Call::Clear, held) => {
                    self.clear(step).await?;
                    held
                }
                (Call::Stop, Some(server)) => {
                    step.change(servers, &server, Update::Stop, Some(Update::ForceStop)).await?;
                    Some(server)
                }
                (Call::Resize(size), Some(server)) => {
                    step.change(servers, &server, Update::Stop, Some(Update::ForceStop)).await?;
                    match step.change(servers, &server, Update::Resize(*size), None).await {
                        Err(unanswered) if step.request.is_open() => return Err(unanswered),
                        resized => {
                            let started = step.change(servers, &server, Update::Start, None).await;
                            resized.and(started)?;
                        }
                    }
                    Some(server)
                }
                (Call::Remove, Some(server)) => {
                    step.remove(servers, &server).await?;
                    None
                }
                (Call::Stop | Call::Resize(_) | Call::Remove, None) => return Err(step.refused(errors::Fault::Stale).into()),
            };
        }
        Ok(Outputs::new(held))
    }

    pub(super) async fn clear(&self, step: &mut Step<'_, Machines>) -> Result<(), Failure<String, ProviderError>> {
        let servers: &dyn Supplier<Server> = &self.servers;
        for (left, _) in step.abandoned(servers).await? {
            step.remove(servers, &left).await?;
        }
        Ok(())
    }

    pub(super) async fn interrupted(&self, change: &Change<Machines>, signal: Option<Signal>, point: &Arc<Failpoint>) -> Result<usize, StateFailure> {
        let worker = self.behind(point);
        let signalling = async {
            let sent = self.servers.sent().len();
            match signal {
                None => return Ok(None),
                Some(Signal::Stop) => worker.stop.cancel(),
                Some(Signal::Drain) => worker.drain.cancel(),
                Some(Signal::TakeOver) =>
                    if self.environment().take_over(&Scope::everything()).await?.is_empty() {
                        return Ok(None);
                    },
            }
            Ok::<_, StateFailure>(Some(sent))
        };
        let (_, sent) = point.preempt(worker.perform(change), signalling).await;
        Ok(sent?.map_or(0, |sent| self.servers.sent().len() - sent))
    }

    pub(super) async fn finish(&self, change: &Change<Machines>) -> Result<(Outcome, Option<Finding>), StateFailure> {
        let mut ended = self.perform(change).await?;
        if ended == Outcome::Unresolved {
            sleep(HOUR).await;
            ended = self.perform(change).await?;
        }
        if ended != Outcome::Unresolved {
            return Ok((ended, None));
        }
        let record = self.record().await?;
        let is_ordered = |found: &Observation<Server>| record.open().is_some_and(|open| open.orders.iter().any(|order| order.is_open() && found.is_owned_by(order.id)));
        let ordered = self.servers.objects().into_iter().find(is_ordered);
        assert!(ordered.is_none() || self.servers.guarantees.ownership == Ownership::Unrecorded, "the supplier shows {ordered:?} by its mark");
        let finding = Some(ordered.map_or_else(|| Finding::Nothing("the account shows no server".to_owned()), |found| Finding::Object(found.identity.id)));
        self.settle(change, finding.clone()).await?;
        Ok((self.perform(change).await?, finding))
    }
}

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const CREATE: Call = Call::Obtain(Origin::Create);
pub(super) const HOUR: Duration = Duration::from_hours(1);
pub(super) const MINUTE: Duration = Duration::from_mins(1);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn address() -> String { "server".to_owned() }
pub(super) fn awaiting(reason: &str) -> Outcome { Outcome::Pending(Pending::Awaiting(reason.to_owned())) }
