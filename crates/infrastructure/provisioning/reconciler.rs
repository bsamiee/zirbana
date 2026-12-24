use core::error::Error;
use core::fmt::{Debug, Display};
use core::task::Poll;
use std::error::Report;

use backon::{BackoffBuilder, ExponentialBuilder};
use jiff::{SignedDuration, Timestamp};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, Observation, Operation, Progress, ProviderError, Submission};

use crate::change::{Action, Basis, Key};
use crate::execution::Status;
use crate::journal::{Fault, Intent, Journal, Outcome, Policy, Provisioning, Refusal, Request, Step, since_removal};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPETITION]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repetition {
    Token { valid: SignedDuration },
    Conditional,
    Owner,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    pub request: Uuid,
    pub owner: Uuid,
}

pub trait Rejection: Error {
    fn rejected(&self) -> bool;
}

impl Rejection for ProviderError {
    fn rejected(&self) -> bool { Self::rejected(self) }
}

// --- [RECEIPTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Dispatch {
    #[display("it is recorded and has no confirmed submission")]
    Prepared,
    #[display("the supplier may have received it at {_0} and gave no answer")]
    Sending(Timestamp),
    #[display("the supplier accepted it")]
    Submitted(Submission),
    #[display("the supplier accepted it and no longer reports its operation")]
    Expired(Submission),
}

impl Dispatch {
    fn object(&self) -> Option<&str> {
        match self {
            Self::Submitted(submission) | Self::Expired(submission) => submission.id.as_deref(),
            Self::Prepared | Self::Sending(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub request: Uuid,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub origin: Origin,
    pub dispatch: Dispatch,
    pub observed: Option<Observation<Value>>,
}

impl Receipt {
    pub fn of<Address>(request: &Request<Address>) -> Result<Option<Self>, serde_path_to_error::Error<serde_json::Error>> { request.receipt.as_ref().map(serde_path_to_error::deserialize).transpose() }

    fn read<Address: Clone>(address: &Address, request: &Request<Address>, history: &History) -> Result<Self, Refusal<Address>> {
        let recorded = Self::of(request).map_err(|error| Refusal { address: address.clone(), fault: Fault::Receipt(error) })?;
        let origin = history.origin().unwrap_or(Origin { request: request.id, action: request.action });
        Ok(recorded.unwrap_or_else(|| Self { origin, dispatch: Dispatch::Prepared, observed: history.observed().cloned() }))
    }

    fn lookup<'held>(&'held self, action: Action, history: &'held History) -> Lookup<'held> {
        let submitted = self.dispatch.object().map(Lookup::Id);
        let known = history.lookup().filter(|lookup| matches!(lookup, Lookup::Id(_)));
        let [first, second] = if action == Action::Replace { [submitted, known] } else { [known, submitted] };
        first.or(second).unwrap_or(Lookup::Owner(self.origin.request))
    }
}

#[derive(Debug, Clone, Default)]
pub struct History(Vec<(Origin, Option<Receipt>)>);

impl History {
    pub fn read<Address>(requests: &[Request<Address>]) -> Result<Self, serde_path_to_error::Error<serde_json::Error>> {
        let recorded = since_removal(requests).iter().map(|request| {
            let receipt = Receipt::of(request)?;
            let stands = match &request.outcome {
                Some(Outcome::Rejected { .. }) => receipt.as_ref().is_some_and(|receipt| receipt.observed.is_some()),
                Some(Outcome::Absent) => false,
                Some(Outcome::Applied | Outcome::Found) | None => true,
            };
            Ok(stands.then_some((Origin { request: request.id, action: request.action }, receipt)))
        });
        recorded.filter_map(Result::transpose).collect::<Result<_, _>>().map(Self)
    }

    #[must_use]
    pub fn origin(&self) -> Option<Origin> { self.0.first().map(|(first, receipt)| receipt.as_ref().map_or(*first, |receipt| receipt.origin)) }

    #[must_use]
    pub fn observed(&self) -> Option<&Observation<Value>> { self.0.iter().rev().find_map(|(_, receipt)| receipt.as_ref()?.observed.as_ref()) }

    #[must_use]
    pub fn identity(&self) -> Option<&Identity> { self.observed().map(|observed| &observed.identity) }

    pub fn resource<T: DeserializeOwned>(&self) -> Result<Option<T>, serde_path_to_error::Error<serde_json::Error>> {
        self.observed().map(|held| serde_path_to_error::deserialize(&held.observed)).transpose()
    }

    #[must_use]
    pub fn lookup(&self) -> Option<Lookup<'_>> {
        let object = || self.0.iter().rev().find_map(|(_, receipt)| receipt.as_ref()?.dispatch.object());
        self.identity().map(|identity| identity.id.as_str()).or_else(object).map(Lookup::Id).or_else(|| self.origin().map(|origin| Lookup::Owner(origin.request)))
    }

    pub fn check<T: Serialize>(&self, found: Option<&Observation<T>>) -> Result<(), Fault> {
        let changed = self.observed().zip(found).filter(|(recorded, live)| recorded.identity != live.identity);
        changed.map_or(Ok(()), |(recorded, live)| Err(drifted(Some(recorded), Some(&erased(live)?))?))
    }

    pub fn required<T: Serialize>(&self, requested: Action, found: Option<&Observation<T>>, reached: bool, replaces: bool) -> Result<Option<Action>, Fault> {
        self.check(found)?;
        match (self.origin(), found) {
            (Some(origin), _) if origin.action != requested => Err(Fault::Unsupported { capability: format!("{requested} after {}", origin.action) }),
            (Some(_), _) if reached => Ok(None),
            (Some(_), _) if replaces => Ok(Some(Action::Replace)),
            (Some(_), found) => Err(drifted(self.observed(), found.map(erased).transpose()?.as_ref())?),
            (None, Some(found)) if requested == Action::Create => Err(Fault::Unowned { owner: found.owner }),
            (None, None) if requested == Action::Adopt => Err(Fault::Absent),
            (None, _) => Ok(Some(requested)),
        }
    }
}

// --- [RECONCILER]

#[derive(Debug, Clone, Copy)]
pub struct Reconciler<Read, Reached, Submit, Status> {
    pub repetition: Repetition,
    pub read: Read,
    pub reached: Reached,
    pub submit: Submit,
    pub status: Status,
    pub advances: bool,
    pub replaces: bool,
    pub within: Option<SignedDuration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    Wait,
    Submit,
    Recover,
}

impl Repetition {
    fn next(self, dispatch: &Dispatch, (creates, found, advanced): (bool, bool, bool), now: Timestamp) -> Next {
        match (dispatch, self) {
            (Dispatch::Submitted(_), _) if advanced => Next::Submit,
            (Dispatch::Prepared | Dispatch::Sending(_) | Dispatch::Expired(_), Self::Conditional) => Next::Submit,
            (Dispatch::Prepared | Dispatch::Sending(_) | Dispatch::Expired(_), _) if creates && found => Next::Wait,
            (Dispatch::Prepared, _) => Next::Submit,
            (Dispatch::Sending(at), Self::Token { valid }) if now.duration_since(*at) < valid => Next::Submit,
            (Dispatch::Sending(_), _) if creates => Next::Recover,
            (Dispatch::Expired(_), _) => Next::Recover,
            (Dispatch::Sending(_) | Dispatch::Submitted(_), _) => Next::Wait,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<J> Provisioning<J> {
    pub async fn decide<Address, E>(&self, address: &Address, request: Uuid, object: Option<&str>) -> Result<(), E>
    where
        Address: Clone,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let refused = |fault| Refusal { address: address.clone(), fault };
        let requests = self.journal.requests(address).await?;
        let history = History::read(&requests).map_err(|error| refused(error.into()))?;
        let open = requests.into_iter().find(|recorded| recorded.id == request && recorded.outcome.is_none()).ok_or_else(|| refused(Fault::Unrequested))?;
        let recorded = Receipt::read(address, &open, &history)?;
        let (receipt, outcome) = match object {
            Some(object) => {
                let named = Receipt { dispatch: Dispatch::Submitted(Submission::new(object, None)), ..recorded };
                (Some(serde_json::to_value(named).map_err(|error| refused(error.into()))?), Outcome::Found)
            }
            None => (open.receipt.clone(), Outcome::Absent),
        };
        Ok(self.journal.record(address, &Request { receipt, outcome: Some(outcome), ..open }).await?)
    }
}

struct Work<'run, J, Address> {
    run: &'run Provisioning<J>,
    key: Key<Address>,
    request: Request<Address>,
    history: History,
    step: Option<&'run Step<'run, J, Address>>,
}

impl<J, Address: Clone> Work<'_, J, Address> {
    fn refused(&self, fault: impl Into<Fault>) -> Refusal<Address> { Refusal { address: self.key.address.clone(), fault: fault.into() } }

    async fn record<E>(&self, receipt: &Receipt, outcome: Option<Outcome>) -> Result<(), E>
    where
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let receipt = serde_json::to_value(receipt).map_err(|error| self.refused(error))?;
        Ok(self.run.journal.record(&self.key.address, &Request { receipt: Some(receipt), outcome, ..self.request.clone() }).await?)
    }
}

impl<T, E, Read, Reached, Submit, Poller> Reconciler<Read, Reached, Submit, Poller>
where
    T: Serialize,
    E: From<ProviderError> + Rejection,
    Read: AsyncFn(Option<Lookup<'_>>) -> Result<Option<Observation<T>>, E>,
    Reached: Fn(Option<&Observation<T>>, Uuid) -> bool,
    Submit: AsyncFn(Option<&Observation<T>>, Attempt) -> Result<Submission, E>,
    Poller: AsyncFn(&Operation) -> Result<Progress, ProviderError>,
{
    #[must_use]
    pub const fn new(repetition: Repetition, read: Read, reached: Reached, submit: Submit, status: Poller) -> Self {
        Self { repetition, read, reached, submit, status, advances: false, replaces: false, within: None }
    }

    pub async fn ensure<J, Address>(&self, run: &Provisioning<J>, key: Key<Address>, intent: Intent<Address>) -> Result<Option<Observation<T>>, E>
    where
        Address: Clone + Debug + Display + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let refused = |fault| Refusal { address: key.address.clone(), fault };
        let requests = run.journal.requests(&key.address).await?;
        let history = History::read(&requests).map_err(|error| refused(error.into()))?;
        let open = requests.iter().rev().find(|request| request.outcome.is_none() && [key.action, Action::Replace].contains(&request.action));
        let action = match open {
            Some(open) => open.action,
            None => {
                let found = (self.read)(history.lookup()).await?;
                let reached = history.origin().is_some_and(|origin| (self.reached)(found.as_ref(), origin.request));
                match history.required(key.action, found.as_ref(), reached, self.replaces).map_err(refused)? {
                    Some(required) => required,
                    None => return Ok(found),
                }
            }
        };
        let (_, converged) = self.converge(run, Key { action, ..key }, intent).await?;
        Ok(if let Poll::Ready(found) = converged { found } else { None })
    }

    pub async fn converge<J, Address>(&self, run: &Provisioning<J>, key: Key<Address>, intent: Intent<Address>) -> Result<(Uuid, Poll<Option<Observation<T>>>), E>
    where
        Address: Clone + Debug + Display + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        self.settle(run, key, intent).await.map(|(request, _, reached)| (request, reached))
    }

    pub async fn retire<J, Address>(&self, run: &Provisioning<J>, address: Address, intent: Intent<Address>) -> Result<Uuid, E>
    where
        Address: Clone + Debug + Display + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        match self.settle(run, Key { address: address.clone(), action: Action::Retire }, intent).await? {
            (request, _, Poll::Ready(_)) => Ok(request),
            (request, dispatch, Poll::Pending) => Err(Refusal { address, fault: Fault::Unfinished { request, reason: dispatch.to_string() } }.into()),
        }
    }

    pub async fn apply<J, Address>(&self, step: &Step<'_, J, Address>) -> Result<Option<Observation<T>>, E>
    where
        Address: Clone + Debug + Display + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let change = step.task.change;
        let requests = step.run.journal.requests(&change.address).await?;
        let history = History::read(&requests).map_err(|error| step.task.refused(error.into()))?;
        let work = Work { run: step.run, key: change.key(), request: step.request.clone(), history, step: Some(step) };
        let (receipt, reached) = self.reach(&work, change.within.or(self.within)).await?;
        match reached {
            Poll::Ready(found) => {
                let proof = serde_json::to_value(receipt).map_err(|error| work.refused(error))?;
                step.receipt.get_or_init(|| proof);
                Ok(found)
            }
            Poll::Pending => Err(work.refused(Fault::Unfinished { request: work.request.id, reason: receipt.dispatch.to_string() }).into()),
        }
    }

    async fn settle<J, Address>(&self, run: &Provisioning<J>, key: Key<Address>, intent: Intent<Address>) -> Result<(Uuid, Dispatch, Poll<Option<Observation<T>>>), E>
    where
        Address: Clone + Debug + Display + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let requests = run.journal.requests(&key.address).await?;
        let history = History::read(&requests).map_err(|error| Refusal { address: key.address.clone(), fault: error.into() })?;
        let request = run.request::<Address, E>(&key, intent, Basis::default(), &requests).await?;
        let work = Work { run, key, request, history, step: None };
        let (receipt, reached) = self.reach(&work, self.within).await?;
        if reached.is_ready() {
            work.record::<E>(&receipt, Some(Outcome::Applied)).await?;
        }
        Ok((work.request.id, receipt.dispatch, reached))
    }

    async fn reach<J, Address>(&self, work: &Work<'_, J, Address>, within: Option<SignedDuration>) -> Result<(Receipt, Poll<Option<Observation<T>>>), E>
    where
        Address: Clone + Debug + Display + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let mut receipt = Receipt::read(&work.key.address, &work.request, &work.history)?;
        let mut seen = None;
        let supplier = within.and_then(|within| Instant::now().checked_add(within.unsigned_abs()));
        let advancing = self.advance(work, &mut receipt, &mut seen);
        let Some(deadline) = [work.run.deadline, supplier].into_iter().flatten().min() else {
            let reached = advancing.await?;
            return Ok((receipt, reached));
        };
        match timeout_at(deadline, advancing).await {
            Ok(outcome) => outcome.map(|reached| (receipt, reached)),
            Err(_) => {
                let request = work.request.id;
                let predecessor = work.history.identity().filter(|&held| work.key.action == Action::Replace && seen.as_ref() == Some(held));
                let fault = predecessor.map_or_else(|| Fault::Unfinished { request, reason: receipt.dispatch.to_string() }, |held| Fault::Predecessor { request, object: held.id.clone() });
                Err(work.refused(fault).into())
            }
        }
    }

    async fn advance<J, Address>(&self, work: &Work<'_, J, Address>, receipt: &mut Receipt, seen: &mut Option<Identity>) -> Result<Poll<Option<Observation<T>>>, E>
    where
        Address: Clone + Debug + Display + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let Work { run, key, request: Request { id: request, outcome, .. }, history, .. } = work;
        let attempt = Attempt { request: *request, owner: receipt.origin.request };
        let creates = matches!(key.action, Action::Create | Action::Capture);
        let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
        loop {
            let Poll::Ready(failure) = self.finished(work, receipt).await? else { return Ok(Poll::Pending) };
            let found = (self.read)(Some(receipt.lookup(key.action, history))).await?;
            *seen = found.as_ref().map(|found| found.identity.clone());
            if key.action != Action::Replace || receipt.dispatch == Dispatch::Prepared {
                history.check(found.as_ref()).map_err(|fault| work.refused(fault))?;
            }
            let observed = found.as_ref().map(erased).transpose().map_err(|error| work.refused(error))?;
            if (self.reached)(found.as_ref(), attempt.owner) {
                receipt.observed = observed;
                return Ok(Poll::Ready(found));
            }
            if let Some(reason) = failure {
                receipt.observed = observed;
                work.record::<E>(receipt, Some(Outcome::Rejected { reason: reason.clone() })).await?;
                return Err(work.refused(Fault::Rejected { request: *request, reason }).into());
            }
            if outcome.is_some() {
                return Err(work.refused(drifted(receipt.observed.as_ref(), observed.as_ref()).unwrap_or_else(Fault::from)).into());
            }
            let situation = (creates, found.is_some(), self.advances && observed != receipt.observed);
            match (self.repetition.next(&receipt.dispatch, situation, Timestamp::now()), run.policy) {
                (Next::Submit, Policy::Submit) => {
                    self.send(work, receipt, found.as_ref(), attempt).await?;
                    receipt.observed = observed;
                    work.record::<E>(receipt, None).await?;
                }
                (Next::Recover, Policy::Submit) => return Err(work.refused(Fault::Unresolved { request: *request, reason: receipt.dispatch.to_string() }).into()),
                (_, Policy::Observe) => return Ok(Poll::Pending),
                (Next::Wait, Policy::Submit) => sleep(delays.next().unwrap_or_default()).await,
            }
        }
    }

    async fn finished<J, Address>(&self, work: &Work<'_, J, Address>, receipt: &mut Receipt) -> Result<Poll<Option<String>>, E>
    where
        Address: Clone,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
        while let (Dispatch::Submitted(Submission { id, operation: Some(operation) }), None) = (&receipt.dispatch, &work.request.outcome) {
            let answered = Submission { id: id.clone(), operation: None };
            match (self.status)(operation).await? {
                Progress::Pending if work.run.policy == Policy::Observe => return Ok(Poll::Pending),
                Progress::Pending => sleep(delays.next().unwrap_or_default()).await,
                Progress::Finished => receipt.dispatch = Dispatch::Submitted(answered),
                Progress::Expired => {
                    receipt.dispatch = Dispatch::Expired(answered);
                    work.record::<E>(receipt, None).await?;
                }
                Progress::Failed { reason } => {
                    receipt.dispatch = Dispatch::Submitted(answered);
                    return Ok(Poll::Ready(Some(reason)));
                }
            }
        }
        Ok(Poll::Ready(None))
    }

    async fn send<J, Address>(&self, work: &Work<'_, J, Address>, receipt: &mut Receipt, found: Option<&Observation<T>>, attempt: Attempt) -> Result<(), E>
    where
        Address: Clone + Debug + Display + PartialEq,
        J: Journal<Address>,
        E: From<J::Error> + From<Refusal<Address>>,
    {
        let reviewed = work.step.filter(|_| receipt.dispatch == Dispatch::Prepared).map_or(Ok(()), |step| step.require_basis(found));
        if let Err(refusal) = reviewed {
            work.record::<E>(receipt, Some(Outcome::Rejected { reason: refusal.fault.to_string() })).await?;
            return Err(refusal.into());
        }
        match (self.repetition, &receipt.dispatch) {
            (Repetition::Conditional, _) | (Repetition::Token { .. }, Dispatch::Sending(_)) => work.run.journal.require_current().await?,
            (Repetition::Token { .. } | Repetition::Owner | Repetition::Never, _) => {
                receipt.dispatch = Dispatch::Sending(Timestamp::now());
                work.record::<E>(receipt, None).await?;
            }
        }
        match (self.submit)(found, attempt).await {
            Ok(submission) => {
                work.step.into_iter().for_each(|step| step.task.report(Status::Submitted { object: submission.id.clone() }));
                receipt.dispatch = Dispatch::Submitted(submission);
                Ok(())
            }
            Err(error) if error.rejected() => {
                work.record::<E>(receipt, Some(Outcome::Rejected { reason: Report::new(&error).to_string() })).await?;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }
}

fn erased(found: &Observation<impl Serialize>) -> Result<Observation<Value>, Fault> { Ok(serde_path_to_error::deserialize(serde_json::to_value(found)?)?) }

fn drifted(expected: Option<&Observation<Value>>, observed: Option<&Observation<Value>>) -> Result<Fault, serde_json::Error> {
    Ok(Fault::Drifted { expected: expected.map(serde_json::to_value).transpose()?, observed: observed.map(serde_json::to_value).transpose()? })
}
