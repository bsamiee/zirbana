use core::task::Poll;

use backon::{BackoffBuilder, ExponentialBuilder};
use itertools::Itertools;
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;
use zirbana::reference::{Id, Kind};
use zirbana_accounts::{Operation, Progress, ProviderError};
use zirbana_compute::machines::Machine;
use zirbana_compute::{Identity, Lookup, Submission};
use zirbana_edge::tunnels::Tunnel;
use zirbana_managed_databases::servers::Server;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};
use zirbana_virtual_networks::Outcome;
use zirbana_virtual_networks::internet_access::InternetAccess;
use zirbana_virtual_networks::nat_gateways::NatGateway;
use zirbana_virtual_networks::networks::Network;
use zirbana_virtual_networks::peerings::Peering;
use zirbana_virtual_networks::routes::{IpForwarding, Route, TableAttachment, TableIdentity};

use crate::DeploymentError;
use crate::record::Deployed;

// --- [VALUES] --------------------------------------------------------------------------

const BIRTHS: [OperationAction; 3] = [OperationAction::Create, OperationAction::Adopt, OperationAction::Capture];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESOURCES]

pub(crate) trait Resource: Serialize {
    fn identity(&self) -> Identity;
}

macro_rules! identified {
    ($($resource:ty => |$held:ident| ($id:expr, $immutable:expr)),+ $(,)?) => {$(
        impl Resource for $resource {
            fn identity(&self) -> Identity {
                let $held = self;
                Identity { id: $id.clone(), immutable: $immutable.clone() }
            }
        }
    )+};
}

identified! {
    IpForwarding => |held| (held.interface, held.interface),
    Machine => |held| (held.id, held.id),
    NatGateway => |held| (held.id, held.id),
    Network => |held| (held.id, held.identity),
    Server => |held| (held.id, held.id),
    Route => |held| (held.id, held.identity),
    TableAttachment => |held| (held.table, held.identity),
    TableIdentity => |held| (held.id, held.identity),
}

impl<T: Serialize> Resource for zirbana_compute::Observation<T> {
    fn identity(&self) -> Identity { self.identity.clone() }
}

impl Resource for InternetAccess {
    fn identity(&self) -> Identity { Identity { id: String::new(), immutable: String::new() } }
}

impl Resource for Tunnel {
    fn identity(&self) -> Identity { Identity { id: self.id.to_string(), immutable: self.id.to_string() } }
}

impl Resource for Peering {
    fn identity(&self) -> Identity {
        let id = self.identities.first().cloned().unwrap_or_default();
        Identity { immutable: id.clone(), id }
    }
}

pub(crate) struct Steps<Read, Reached, Send, Status> {
    pub machine: Option<Id<{ Kind::Machine }>>,
    pub intent: Value,
    pub read: Read,
    pub reached: Reached,
    pub send: Send,
    pub status: Status,
    pub repeats: bool,
}

impl<Read, Reached, Send, Status> Steps<Read, Reached, Send, Status> {
    pub(crate) const fn of<T>(read: Read, reached: Reached, send: Send, status: Status) -> Self
    where
        Read: AsyncFn(Option<Lookup<'_>>) -> Result<Option<T>, DeploymentError>,
        Reached: Fn(Option<&T>, Uuid) -> bool,
        Send: AsyncFn(Option<&T>, Uuid) -> Result<Submission, DeploymentError>,
        Status: AsyncFn(&Operation) -> Result<Progress, ProviderError>,
    {
        Self { machine: None, intent: Value::Null, read, reached, send, status, repeats: false }
    }
}

// --- [EVIDENCE]

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Evidence {
    intent: Value,
    owner: Option<Uuid>,
    submission: Option<Submission>,
    observed: Option<(Identity, Value)>,
}

impl Evidence {
    fn of(operation: &zirbana_state::journal::Operation) -> Result<Option<Self>, DeploymentError> {
        match operation.receipts().last() {
            Some(NativeReceipt::ProviderAllocation { receipt, .. }) => Ok(Some(serde_path_to_error::deserialize(receipt)?)),
            _ => Ok(None),
        }
    }

    fn receipt(&self, request: Uuid) -> Result<NativeReceipt, DeploymentError> { Ok(NativeReceipt::ProviderAllocation { identity: request.to_string(), receipt: serde_json::to_value(self)? }) }
}

#[derive(Debug, Clone)]
pub(crate) struct Allocation {
    pub owner: Uuid,
    pub submitted: Option<String>,
    pub identity: Option<Identity>,
    observed: Value,
}

impl Allocation {
    pub(crate) fn lookup(&self) -> Lookup<'_> {
        let known = self.identity.as_ref().map(|identity| identity.id.as_str()).or(self.submitted.as_deref());
        known.map_or(Lookup::Owner(self.owner), Lookup::Id)
    }

    pub(crate) fn resource<T: DeserializeOwned>(&self) -> Result<Option<T>, DeploymentError> { Ok(self.identity.is_some().then(|| serde_path_to_error::deserialize(&self.observed)).transpose()?) }

    pub(crate) fn check(&self, target: &OperationTarget, found: Option<&impl Resource>) -> Result<(), DeploymentError> {
        let same = |left: &Identity, right: &Identity| left.id.eq_ignore_ascii_case(&right.id) && left.immutable.eq_ignore_ascii_case(&right.immutable);
        let changed = found.map(Resource::identity).zip(self.identity.as_ref()).is_some_and(|(seen, held)| !same(&seen, held));
        (!changed).ok_or_else(|| refused(target, "has a different native identity from the recorded one"))
    }
}

// --- [OPERATIONS]

pub(crate) struct Provisioning<'claim, 'store> {
    pub claim: &'claim mut Claim<'store, Deployed>,
    pub revision: Revision,
    pub deadline: Option<Instant>,
}

impl Provisioning<'_, '_> {
    pub(crate) const fn state(&self) -> &Snapshot<Deployed> { self.claim.state() }

    pub(crate) fn operation(&self, target: &OperationTarget, action: OperationAction) -> OperationId {
        let pending = self.state().journal().unsettled_for(target, action).map(|(id, _)| id.clone());
        pending.unwrap_or_else(|| OperationId { revision: self.revision, target: target.clone(), action })
    }

    pub(crate) async fn ensure<T: Resource>(
        &mut self,
        (target, birth, replaces): (&OperationTarget, OperationAction, bool),
        steps: Steps<
            impl AsyncFn(Option<Lookup<'_>>) -> Result<Option<T>, DeploymentError>,
            impl Fn(Option<&T>, Uuid) -> bool,
            impl AsyncFn(Option<&T>, Uuid) -> Result<Submission, DeploymentError>,
            impl AsyncFn(&Operation) -> Result<Progress, ProviderError>,
        >,
    ) -> Result<Option<T>, DeploymentError> {
        let held = allocation(self.state(), target)?;
        let life = life(self.state(), target);
        let first = life.first().map(|(id, _)| id.action);
        let pending = life.iter().rev().find(|(id, entry)| entry.outcome().is_none() && [birth, OperationAction::Replace].contains(&id.action)).map(|(id, _)| (*id).clone());
        first.is_none_or(|action| action == birth).ok_or_else(|| refused(target, "has a different ownership mode from the recorded state"))?;
        let id = match (pending, held) {
            (Some(pending), _) => pending,
            (None, None) => {
                let found = (steps.read)(None).await?;
                match (birth, found.is_some()) {
                    (OperationAction::Create, true) => return Err(refused(target, "is visible without recorded ownership")),
                    (OperationAction::Adopt, false) => return Err(refused(target, "was not found at its declared native identity")),
                    _ => self.operation(target, birth),
                }
            }
            (None, Some(held)) => {
                let found = (steps.read)(Some(held.lookup())).await?;
                held.check(target, found.as_ref())?;
                match (steps.reached)(found.as_ref(), held.owner) {
                    true => return Ok(found),
                    false if replaces => self.operation(target, OperationAction::Replace),
                    false => return Err(refused(target, "no longer has a ready native resource matching the declaration")),
                }
            }
        };
        match self.converge(&id, steps).await? {
            Poll::Ready(found) => Ok(found),
            Poll::Pending => Ok(None),
        }
    }

    pub(crate) async fn retire<T: Resource>(
        &mut self,
        target: &OperationTarget,
        steps: Steps<
            impl AsyncFn(Option<Lookup<'_>>) -> Result<Option<T>, DeploymentError>,
            impl Fn(Option<&T>, Uuid) -> bool,
            impl AsyncFn(Option<&T>, Uuid) -> Result<Submission, DeploymentError>,
            impl AsyncFn(&Operation) -> Result<Progress, ProviderError>,
        >,
    ) -> Result<OperationId, DeploymentError> {
        let id = self.operation(target, OperationAction::Retire);
        self.converge(&id, steps).await.map(|_| id)
    }

    pub(crate) async fn forget(&mut self, target: &OperationTarget) -> Result<(), DeploymentError> {
        if self.state().journal().current(target).is_none() {
            return Ok(());
        }
        let steps = Steps::of(async |_| Ok(None::<Network>), |_, _| true, async |_, _| Ok(submission(None, None)), async |_| Ok(Progress::Finished));
        self.retire(target, steps).await.map(drop)
    }

    pub(crate) async fn converge<T: Resource>(
        &mut self,
        id: &OperationId,
        steps: Steps<
            impl AsyncFn(Option<Lookup<'_>>) -> Result<Option<T>, DeploymentError>,
            impl Fn(Option<&T>, Uuid) -> bool,
            impl AsyncFn(Option<&T>, Uuid) -> Result<Submission, DeploymentError>,
            impl AsyncFn(&Operation) -> Result<Progress, ProviderError>,
        >,
    ) -> Result<Poll<Option<T>>, DeploymentError> {
        match self.deadline {
            Some(deadline) => timeout_at(deadline, self.settle(id, steps)).await.map_err(|_| refused(&id.target, format!("did not settle its {} before the deadline", id.action)))?,
            None => self.settle(id, steps).await,
        }
    }

    async fn settle<T: Resource>(
        &mut self,
        id: &OperationId,
        Steps { machine, intent, read, reached, send, status, repeats }: Steps<
            impl AsyncFn(Option<Lookup<'_>>) -> Result<Option<T>, DeploymentError>,
            impl Fn(Option<&T>, Uuid) -> bool,
            impl AsyncFn(Option<&T>, Uuid) -> Result<Submission, DeploymentError>,
            impl AsyncFn(&Operation) -> Result<Progress, ProviderError>,
        >,
    ) -> Result<Poll<Option<T>>, DeploymentError> {
        let (request, mut evidence, settled) = self.begin(id, machine, intent).await?;
        let held = allocation(self.state(), &id.target)?.unwrap_or(Allocation { owner: request, submitted: None, identity: None, observed: Value::Null });
        let creates = matches!(id.action, OperationAction::Create | OperationAction::Capture);
        let mut submitted = evidence.submission.as_ref().map(|submission| submission.operation.clone());
        let mut identified = Allocation { submitted: evidence.submission.as_ref().and_then(|sent| sent.id.clone()).or(held.submitted.clone()), ..held };
        let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
        loop {
            let running = match &submitted {
                Some(Some(operation)) => status(operation).await? == Progress::Pending,
                _ => false,
            };
            if !running {
                let found = read(Some(identified.lookup())).await?;
                if submitted.is_none() {
                    identified.check(&id.target, found.as_ref())?;
                }
                if reached(found.as_ref(), request) {
                    if !settled {
                        let observed = found.as_ref().map(observation).transpose()?;
                        let receipt = if id.action == OperationAction::Retire { NativeReceipt::Removed } else { Evidence { observed, ..evidence }.receipt(request)? };
                        self.claim.complete(id, receipt, Timestamp::now()).await?;
                    }
                    return Ok(Poll::Ready(found));
                }
                settled.then(|| refused(&id.target, "is no longer in the state its operation reached")).map_or(Ok(()), Err)?;
                let observed = found.as_ref().map(observation).transpose()?;
                let due = match &submitted {
                    None => !creates || repeats || found.is_none(),
                    Some(Some(_)) => repeats,
                    Some(None) => repeats && observed != evidence.observed,
                };
                if due && self.deadline.is_some() {
                    let submission = self.answered(id, send(found.as_ref(), request).await).await?;
                    identified.submitted = submission.id.clone().or(identified.submitted);
                    evidence = Evidence { submission: Some(submission.clone()), observed, ..evidence };
                    self.claim.receive(id, evidence.receipt(request)?).await?;
                    submitted = Some(submission.operation);
                    continue;
                }
                submitted = submitted.map(|_| None);
            }
            if self.deadline.is_none() {
                return Ok(Poll::Pending);
            }
            sleep(delays.next().unwrap_or_default()).await;
        }
    }

    async fn begin(&mut self, id: &OperationId, machine: Option<Id<{ Kind::Machine }>>, intent: Value) -> Result<(Uuid, Evidence, bool), DeploymentError> {
        let journal = self.state().journal();
        if let Some(entry) = journal.get(id) {
            if let Some(OperationOutcome::Rejected { reason }) = entry.outcome() {
                return Err(refused(&id.target, reason));
            }
            let recorded = Evidence::of(entry)?.unwrap_or_else(|| Evidence { intent: intent.clone(), owner: None, submission: None, observed: None });
            let evidence = match recorded.intent == intent {
                true => recorded,
                false if BIRTHS.contains(&id.action) => return Err(refused(&id.target, "was requested with settings that differ from the declared ones")),
                false => Evidence { intent, submission: None, ..recorded },
            };
            return Ok((entry.request(), evidence, entry.outcome().is_some()));
        }
        let held = allocation(self.state(), &id.target)?;
        let evidence = Evidence { intent, owner: held.as_ref().map(|held| held.owner), submission: None, observed: held.and_then(|held| Some((held.identity?, held.observed))) };
        let withdrawn = journal.unsettled().filter(|(prior, _)| id.action == OperationAction::Retire && prior.target == id.target).map(|(prior, _)| prior.clone()).collect::<Vec<_>>();
        self.claim
            .update(|state| {
                let (draft, now) = (state.journal_mut(), Timestamp::now());
                let reason = || OperationOutcome::Rejected { reason: "its declaration was removed before it finished".to_owned() };
                withdrawn.iter().try_for_each(|prior| draft.finish(prior, reason(), now))?;
                let request = draft.intend(id, now, machine)?;
                draft.receive(id, evidence.receipt(request)?)?;
                Ok((request, evidence, false))
            })
            .await
    }

    pub(crate) async fn answered<T>(&mut self, id: &OperationId, answer: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        if let Err(DeploymentError::Account(source)) = &answer
            && source.rejected()
        {
            self.claim.finish(id, OperationOutcome::Rejected { reason: source.to_string() }, Timestamp::now()).await?;
        }
        answer
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn sent<T: Resource>(outcome: Outcome<T>) -> Submission {
    match outcome {
        Outcome::Ready(resource) => submission(resource.identity().id, None),
        Outcome::Pending { resource, operation } => submission(resource, Some(operation)),
    }
}

pub(crate) fn intent<T: DeserializeOwned>(state: &Snapshot<Deployed>, id: &OperationId) -> Result<Option<T>, DeploymentError> {
    let evidence = state.journal().get(id).map(Evidence::of).transpose()?.flatten();
    Ok(evidence.map(|evidence| serde_path_to_error::deserialize(&evidence.intent)).transpose()?)
}

pub(crate) fn submission(id: impl Into<Option<String>>, operation: Option<Operation>) -> Submission { Submission { id: id.into(), operation } }

pub(crate) fn allocation(state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<Allocation>, DeploymentError> {
    let life = life(state, target);
    let evidence = life.iter().map(|(_, entry)| Evidence::of(entry)).collect::<Result<Vec<_>, _>>()?;
    let Some(((_, first), birth)) = life.first().zip(evidence.first()) else { return Ok(None) };
    let owner = birth.as_ref().and_then(|birth| birth.owner).unwrap_or_else(|| first.request());
    let submitted = birth.as_ref().and_then(|birth| birth.submission.as_ref()?.id.clone());
    let (identity, observed) = evidence.into_iter().flatten().rev().find_map(|held| held.observed).unzip();
    Ok(Some(Allocation { owner, submitted, identity, observed: observed.unwrap_or_default() }))
}

pub(crate) fn recorded<T: DeserializeOwned>(state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<T>, DeploymentError> {
    allocation(state, target)?.map(|held| held.resource()).transpose().map(Option::flatten)
}

pub(crate) fn refused(target: &OperationTarget, reason: impl Into<String>) -> DeploymentError { DeploymentError::Resource { target: Box::new(target.clone()), reason: reason.into() } }

fn life<'state>(state: &'state Snapshot<Deployed>, target: &OperationTarget) -> Vec<(&'state OperationId, &'state zirbana_state::journal::Operation)> {
    let journal = state.journal();
    let retired = journal.latest_where(target, |id, entry| id.action == OperationAction::Retire && entry.outcome() == Some(&OperationOutcome::Applied)).map(|(_, entry)| entry.at());
    let standing = journal.iter().filter(|(id, entry)| id.target == *target && !matches!(entry.outcome(), Some(OperationOutcome::Rejected { .. })));
    standing.filter(|(_, entry)| retired.is_none_or(|retired| entry.at() > retired)).sorted_by_key(|(_, entry)| entry.at()).collect()
}

fn observation(found: &impl Resource) -> Result<(Identity, Value), DeploymentError> { Ok((found.identity(), serde_json::to_value(found)?)) }
