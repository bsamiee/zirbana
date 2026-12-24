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
use zirbana_accounts::{Identity, Lookup, Operation, Progress, ProviderError, Submission};
use zirbana_edge::Tunnel;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{self, NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};
use zirbana_virtual_networks::Outcome;
use zirbana_virtual_networks::nat_gateways::NatGateway;
use zirbana_virtual_networks::networks::Network;
use zirbana_virtual_networks::peerings::Peering;
use zirbana_virtual_networks::routes::{IpForwarding, Route, TableAttachment, TableIdentity};

use crate::DeploymentError;
use crate::record::Deployed;

// --- [VALUES] --------------------------------------------------------------------------

const ACQUISITIONS: [OperationAction; 3] = [OperationAction::Create, OperationAction::Adopt, OperationAction::Capture];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESOURCES]

pub(crate) trait Resource: Serialize {
    fn identity(&self) -> Identity;

    fn failure(&self) -> Option<&str> { None }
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
    NatGateway => |held| (held.id, held.id),
    Network => |held| (held.id, held.identity),
    Route => |held| (held.id, held.identity),
    TableAttachment => |held| (held.table, held.identity),
    TableIdentity => |held| (held.id, held.identity),
}

impl<T: Serialize> Resource for zirbana_accounts::Observation<T> {
    fn identity(&self) -> Identity { self.identity.clone() }

    fn failure(&self) -> Option<&str> { self.failure.as_deref() }
}

impl Resource for Tunnel<Uuid> {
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
    pub insists: Option<Instant>,
}

impl<Read, Reached, Send, Status> Steps<Read, Reached, Send, Status> {
    pub(crate) const fn of<T>(read: Read, reached: Reached, send: Send, status: Status) -> Self
    where
        Read: AsyncFn(Option<Lookup<'_>>) -> Result<Option<T>, DeploymentError>,
        Reached: Fn(Option<&T>, Uuid) -> bool,
        Send: AsyncFn(Option<&T>, Uuid) -> Result<Submission, DeploymentError>,
        Status: AsyncFn(&Operation) -> Result<Progress, ProviderError>,
    {
        Self { machine: None, intent: Value::Null, read, reached, send, status, repeats: false, insists: None }
    }
}

// --- [EVIDENCE]

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Evidence {
    intent: Value,
    owner: Option<Uuid>,
    dispatch: Dispatch,
    observed: Option<(Identity, Value)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Dispatch {
    Prepared,
    Sending,
    Submitted(Submission),
}

impl Evidence {
    const fn submission(&self) -> Option<&Submission> {
        match &self.dispatch {
            Dispatch::Submitted(answer) => Some(answer),
            Dispatch::Prepared | Dispatch::Sending => None,
        }
    }

    fn of(operation: &journal::Operation) -> Result<Option<Self>, DeploymentError> {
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
    fn from_operations(operations: &[(&OperationId, &journal::Operation)]) -> Result<Option<Self>, DeploymentError> {
        let Some(((_, first), changes)) = operations.split_first() else { return Ok(None) };
        let initial = Evidence::of(first)?;
        let owner = initial.as_ref().and_then(|receipt| receipt.owner).unwrap_or_else(|| first.request());
        let submitted = initial.as_ref().and_then(|receipt| receipt.submission()?.id.clone());
        let latest = changes.iter().rev().find_map(|(_, entry)| Evidence::of(entry).map(|receipt| receipt?.observed).transpose()).transpose()?;
        let (identity, observed) = latest.or_else(|| initial?.observed).unzip();
        Ok(Some(Self { owner, submitted, identity, observed: observed.unwrap_or_default() }))
    }

    pub(crate) fn lookup(&self) -> Lookup<'_> {
        let known = self.identity.as_ref().map(|identity| identity.id.as_str()).or(self.submitted.as_deref());
        known.map_or(Lookup::Owner(self.owner), Lookup::Id)
    }

    pub(crate) fn resource<T: DeserializeOwned>(&self) -> Result<Option<T>, DeploymentError> { Ok(self.identity.is_some().then(|| serde_path_to_error::deserialize(&self.observed)).transpose()?) }

    pub(crate) fn check(&self, target: &OperationTarget, found: Option<&impl Resource>) -> Result<(), DeploymentError> {
        let changed = found.map(Resource::identity).zip(self.identity.as_ref()).is_some_and(|(seen, held)| seen != *held);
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

    pub(crate) fn halfway(&self) -> Option<Instant> {
        let now = Instant::now();
        self.deadline.map(|end| now + end.saturating_duration_since(now) / 2)
    }

    pub(crate) fn operation(&self, target: &OperationTarget, action: OperationAction) -> OperationId {
        let pending = self.state().journal().unsettled_for(target, action).map(|(id, _)| id.clone());
        pending.unwrap_or_else(|| OperationId { revision: self.revision, target: target.clone(), action })
    }

    pub(crate) async fn ensure<T: Resource>(
        &mut self,
        (target, acquisition, replaces): (&OperationTarget, OperationAction, bool),
        steps: Steps<
            impl AsyncFn(Option<Lookup<'_>>) -> Result<Option<T>, DeploymentError>,
            impl Fn(Option<&T>, Uuid) -> bool,
            impl AsyncFn(Option<&T>, Uuid) -> Result<Submission, DeploymentError>,
            impl AsyncFn(&Operation) -> Result<Progress, ProviderError>,
        >,
    ) -> Result<Option<T>, DeploymentError> {
        let operations = active_operations(self.state(), target);
        let held = Allocation::from_operations(&operations)?;
        let first = operations.first().map(|(id, _)| id.action);
        let pending = operations.iter().rev().find(|(id, entry)| entry.outcome().is_none() && [acquisition, OperationAction::Replace].contains(&id.action)).map(|(id, _)| (*id).clone());
        first.is_none_or(|action| action == acquisition).ok_or_else(|| refused(target, "has a different ownership mode from the recorded state"))?;
        let id = match (pending, held) {
            (Some(pending), _) => pending,
            (None, None) => {
                let found = (steps.read)(None).await?;
                match (acquisition, found.is_some()) {
                    (OperationAction::Create, true) => return Err(refused(target, "is visible without recorded ownership")),
                    (OperationAction::Adopt, false) => return Err(refused(target, "was not found at its declared native identity")),
                    _ => self.operation(target, acquisition),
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
        match self.converge(&id, steps).await? {
            Poll::Ready(_) => Ok(id),
            Poll::Pending => Err(refused(target, "removal is pending")),
        }
    }

    pub(crate) async fn forget(&mut self, target: &OperationTarget) -> Result<(), DeploymentError> {
        if self.state().journal().current(target).is_none() {
            return Ok(());
        }
        let recorded = self.state().journal();
        let children = recorded.iter().filter_map(|(id, _)| match (target, &id.target) {
            (OperationTarget::VirtualNetwork(parent), OperationTarget::InternetAccess(network) | OperationTarget::Subnet { network, .. })
                if parent == network && recorded.current(&id.target).is_some_and(|(latest, _)| latest == id) =>
                Some(&id.target),
            _ => None,
        });
        let removals = children.chain([target]).map(|held| self.operation(held, OperationAction::Retire)).collect::<Vec<_>>();
        self.claim
            .update(|state| {
                let now = Timestamp::now();
                let journal = state.journal_mut();
                for id in &removals {
                    if journal.get(id).is_none() {
                        journal.intend(id, now, None)?;
                    }
                    journal.complete(id, NativeReceipt::Removed, now)?;
                }
                match target {
                    OperationTarget::Machine(machine) => {
                        state.contents.servers.remove(machine.name());
                        state.contents.hosts.remove(machine.name());
                    }
                    OperationTarget::ManagedDatabase(name) if !state.contents.volumes.contains_key(name) => {
                        state.contents.record.instances.remove(name);
                    }
                    _ => (),
                }
                Ok(())
            })
            .await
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
        self.converge_checked(id, steps, None::<fn(Option<&T>) -> Result<(), DeploymentError>>).await
    }

    pub(crate) async fn converge_checked<T: Resource>(
        &mut self,
        id: &OperationId,
        steps: Steps<
            impl AsyncFn(Option<Lookup<'_>>) -> Result<Option<T>, DeploymentError>,
            impl Fn(Option<&T>, Uuid) -> bool,
            impl AsyncFn(Option<&T>, Uuid) -> Result<Submission, DeploymentError>,
            impl AsyncFn(&Operation) -> Result<Progress, ProviderError>,
        >,
        precondition: Option<impl Fn(Option<&T>) -> Result<(), DeploymentError>>,
    ) -> Result<Poll<Option<T>>, DeploymentError> {
        let deadline = self.deadline;
        let advanced = Box::pin(self.advance(id, steps, precondition));
        match deadline {
            Some(deadline) => timeout_at(deadline, advanced).await.map_err(|_| refused(&id.target, format!("did not finish its {} before the deadline", id.action)))?,
            None => advanced.await,
        }
    }

    async fn advance<T: Resource>(
        &mut self,
        id: &OperationId,
        Steps { machine, intent, read, reached, send, status, repeats, mut insists }: Steps<
            impl AsyncFn(Option<Lookup<'_>>) -> Result<Option<T>, DeploymentError>,
            impl Fn(Option<&T>, Uuid) -> bool,
            impl AsyncFn(Option<&T>, Uuid) -> Result<Submission, DeploymentError>,
            impl AsyncFn(&Operation) -> Result<Progress, ProviderError>,
        >,
        precondition: Option<impl Fn(Option<&T>) -> Result<(), DeploymentError>>,
    ) -> Result<Poll<Option<T>>, DeploymentError> {
        let existing = self.state().journal().get(id);
        let settled = existing.is_some_and(|entry| entry.outcome().is_some());
        let (request, mut evidence) = self.begin(id, machine, intent).await?;
        let held = allocation(self.state(), &id.target)?.ok_or_else(|| refused(&id.target, "has no active operation"))?;
        let creates = matches!(id.action, OperationAction::Create | OperationAction::Capture);
        let once = !repeats && (creates || precondition.is_some());
        let mut pending = evidence.submission().and_then(|sent| sent.operation.as_ref());
        let mut identified = Allocation { submitted: evidence.submission().and_then(|sent| sent.id.clone()).or(held.submitted.clone()), ..held };
        let mut delays = ExponentialBuilder::default().with_jitter().without_max_times().build();
        loop {
            let insisting = evidence.submission().is_some() && insists.take_if(|at| Instant::now() >= *at).is_some();
            pending = pending.filter(|_| !insisting);
            let mut stated = None;
            if let Some(operation) = pending.filter(|_| !settled) {
                match status(operation).await? {
                    Progress::Pending { after } => stated = after,
                    Progress::Finished | Progress::Expired => pending = None,
                    Progress::Awaiting(step) => return Err(refused(&id.target, step)),
                    Progress::Failed { reason } => {
                        if !creates || read(Some(identified.lookup())).await?.is_none() {
                            self.claim.finish(id, OperationOutcome::Rejected { reason: reason.clone() }, Timestamp::now()).await?;
                        }
                        return Err(refused(&id.target, reason));
                    }
                }
            }
            if settled || pending.is_none() {
                let found = read(Some(identified.lookup())).await?;
                if id.action != OperationAction::Replace || evidence.submission().is_none() {
                    identified.check(&id.target, found.as_ref())?;
                }
                if !settled
                    && matches!(evidence.dispatch, Dispatch::Prepared)
                    && let Some(check) = &precondition
                    && let Err(error) = check(found.as_ref())
                {
                    self.claim.finish(id, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now()).await?;
                    return Err(error);
                }
                if reached(found.as_ref(), request) {
                    if !settled {
                        if id.action == OperationAction::Retire {
                            self.forget(&id.target).await?;
                        } else {
                            let observed = found.as_ref().map(observation).transpose()?;
                            self.claim.complete(id, Evidence { observed, ..evidence }.receipt(request)?, Timestamp::now()).await?;
                        }
                    }
                    return Ok(Poll::Ready(found));
                }
                if settled {
                    return Err(refused(&id.target, "is no longer in the state its operation reached"));
                }
                if creates
                    && evidence.submission().is_some()
                    && let Some(reason) = found.as_ref().and_then(Resource::failure)
                {
                    return Err(refused(&id.target, reason));
                }
                if self.deadline.is_none() {
                    return Ok(Poll::Pending);
                }
                let observed = found.as_ref().map(observation).transpose()?;
                let due = match &evidence.dispatch {
                    Dispatch::Sending if creates && once && precondition.is_none() && found.is_none() =>
                        return Err(refused(&id.target, "has an unresolved creation request with no visible resource. Recover the original request before ordering another")),
                    Dispatch::Sending if once => false,
                    Dispatch::Prepared | Dispatch::Sending => !creates || repeats || found.is_none(),
                    Dispatch::Submitted(_) => insisting || repeats && observed != evidence.observed,
                };
                if due {
                    if once {
                        evidence.dispatch = Dispatch::Sending;
                        self.claim.receive(id, evidence.receipt(request)?).await?;
                    } else {
                        self.claim.require_current().await?;
                    }
                    let submission = self.answered(id, send(found.as_ref(), request).await).await?;
                    identified.submitted = submission.id.clone().or(identified.submitted);
                    evidence = Evidence { dispatch: Dispatch::Submitted(submission), observed, ..evidence };
                    self.claim.receive(id, evidence.receipt(request)?).await?;
                    pending = evidence.submission().and_then(|sent| sent.operation.as_ref());
                    continue;
                }
            }
            if self.deadline.is_none() {
                return Ok(Poll::Pending);
            }
            sleep(stated.or_else(|| delays.next()).unwrap_or_default()).await;
        }
    }

    pub(crate) async fn prepare(&mut self, id: &OperationId, intent: Value) -> Result<Uuid, DeploymentError> { self.begin(id, None, intent).await.map(|(request, _)| request) }

    async fn begin(&mut self, id: &OperationId, machine: Option<Id<{ Kind::Machine }>>, intent: Value) -> Result<(Uuid, Evidence), DeploymentError> {
        let journal = self.state().journal();
        if let Some(entry) = journal.get(id) {
            if let Some(OperationOutcome::Rejected { reason }) = entry.outcome() {
                return Err(refused(&id.target, reason));
            }
            let recorded = Evidence::of(entry)?.unwrap_or_else(|| Evidence { intent: intent.clone(), owner: None, dispatch: Dispatch::Prepared, observed: None });
            if recorded.intent != intent {
                return Err(refused(&id.target, "was requested with settings that differ from the declared ones"));
            }
            return Ok((entry.request(), recorded));
        }
        let held = allocation(self.state(), &id.target)?;
        let evidence = Evidence { intent, owner: held.as_ref().map(|held| held.owner), dispatch: Dispatch::Prepared, observed: held.and_then(|held| Some((held.identity?, held.observed))) };
        self.claim
            .update(|state| {
                let (draft, now) = (state.journal_mut(), Timestamp::now());
                let request = draft.intend(id, now, machine)?;
                draft.receive(id, evidence.receipt(request)?)?;
                Ok((request, evidence))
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
    state.journal().get(id).map(requested).transpose().map(Option::flatten)
}

pub(crate) fn requested<T: DeserializeOwned>(operation: &journal::Operation) -> Result<Option<T>, DeploymentError> {
    let evidence = Evidence::of(operation)?;
    Ok(evidence.map(|evidence| serde_path_to_error::deserialize(&evidence.intent)).transpose()?)
}

pub(crate) fn pending(operation: &journal::Operation) -> String {
    match Evidence::of(operation) {
        Ok(Some(evidence)) => match evidence.dispatch {
            Dispatch::Prepared => "the request is recorded. Resume the deployment to submit it".to_owned(),
            Dispatch::Sending => "the provider may have received the request. Its outcome is unknown".to_owned(),
            Dispatch::Submitted(_) => "the provider accepted the request. Run `state repair` again to observe its result".to_owned(),
        },
        Ok(None) => "the operation has no confirmed outcome".to_owned(),
        Err(error) => error.to_string(),
    }
}

pub(crate) fn dispatched(operation: &journal::Operation) -> Result<bool, DeploymentError> { Ok(Evidence::of(operation)?.is_some_and(|evidence| !matches!(evidence.dispatch, Dispatch::Prepared))) }

pub(crate) fn submission(id: impl Into<Option<String>>, operation: Option<Operation>) -> Submission { Submission { id: id.into(), operation } }

pub(crate) fn allocation(state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<Allocation>, DeploymentError> { Allocation::from_operations(&active_operations(state, target)) }

pub(crate) fn recorded<T: DeserializeOwned>(state: &Snapshot<Deployed>, target: &OperationTarget) -> Result<Option<T>, DeploymentError> {
    allocation(state, target)?.map(|held| held.resource()).transpose().map(Option::flatten)
}

pub(crate) fn refused(target: &OperationTarget, reason: impl Into<String>) -> DeploymentError { DeploymentError::Resource { target: Box::new(target.clone()), reason: reason.into() } }

pub(crate) fn origin<'state>(state: &'state Snapshot<Deployed>, target: &OperationTarget) -> Option<(&'state OperationId, &'state journal::Operation)> {
    active_operations(state, target).into_iter().find(|(id, _)| ACQUISITIONS.contains(&id.action))
}

fn active_operations<'state>(state: &'state Snapshot<Deployed>, target: &OperationTarget) -> Vec<(&'state OperationId, &'state journal::Operation)> {
    let journal = state.journal();
    let retired = journal.latest_where(target, |id, entry| id.action == OperationAction::Retire && entry.outcome() == Some(&OperationOutcome::Applied)).map(|(_, entry)| entry.sequence());
    let standing = journal.iter().filter(|(id, entry)| id.target == *target && !matches!(entry.outcome(), Some(OperationOutcome::Rejected { .. })));
    standing.filter(|(_, entry)| retired.is_none_or(|retired| entry.sequence() > retired)).sorted_by_key(|(_, entry)| entry.sequence()).collect()
}

fn observation(found: &impl Resource) -> Result<(Identity, Value), DeploymentError> { Ok((found.identity(), serde_json::to_value(found)?)) }
