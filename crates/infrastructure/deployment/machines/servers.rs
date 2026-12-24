use core::time::Duration;

use backon::{ExponentialBuilder, Retryable};
use hmac_sha256::Hash;
use jiff::Timestamp;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::reference::Origin;
use zirbana_accounts::{Identity, Lookup, Observation, Progress, ProviderError, Recorded, Refusal, Replay, Resource, Standing, Submission, Supplier};
use zirbana_compute::machines::{self, BootDisk, Change, NetworkAttachment, Power, PowerState};
use zirbana_machine::cloud_init::{CloudInit, wait};
use zirbana_ssh::SshError;
use zirbana_state::StateFailure;
use zirbana_state::records::Revision;

use crate::DeploymentError;
use crate::accounts::compute::{ComputeAccount, is_ordered, launch, provider, size};
use crate::accounts::{AccountError, Accounts};
use crate::inventory::Provision;
use crate::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::machines::connections::{Connections, address, enrolled, login_key};
use crate::provisioning::{Provisioning, Steps};
use crate::record::{Allocation, Dispatch};
use crate::state::{Claim, Snapshot};

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Access {
    pub(crate) instance: Option<Observation<machines::Machine>>,
    pub(crate) connection: Result<Option<zirbana_ssh::Client>, DeploymentError>,
    pub(crate) provision: Option<Provision>,
}

impl Access {
    pub(crate) fn connected(self, target: &Name) -> Result<zirbana_ssh::Client, DeploymentError> {
        self.connection?.ok_or_else(|| DeploymentError::Unsupported { target: target.clone(), reason: "the server is awaiting provisioning".to_owned() })
    }
}

struct Request<'declaration>(&'declaration Machine);

enum Creation {
    First(Revision),
    Retry,
    Found(Submission),
}

impl<'declaration> Request<'declaration> {
    fn of(machine: &'declaration Machine) -> Result<Self, DeploymentError> {
        machine.capacity.launches().then_some(Self(machine)).ok_or_else(|| unsupported(machine, "state the image a new server launches from, or the ID of an existing one as `existing` or `adopt`"))
    }

    fn fingerprint(&self) -> Result<String, DeploymentError> {
        let Machine { capacity, connection, .. } = self.0;
        Ok(hex::encode(Hash::hash(&serde_json::to_vec(&(capacity, &connection.user, connection.private))?)))
    }

    async fn recover(&self, accounts: &Accounts, state: &Snapshot, held: &Allocation) -> Result<Option<Observation<machines::Machine>>, DeploymentError> {
        let machine = self.0;
        verify_scope(&machine.capacity, Some(held))?;
        (held.request == self.fingerprint()?).ok_or_else(|| unsupported(machine, "the recorded server has different creation settings"))?;
        let operation = state.journal().require(creation(machine, held)?)?;
        if held.dispatch == Some(Dispatch::Prepared) {
            return Ok(None);
        }
        let submitted = held.id.as_deref().or_else(|| held.submission.as_ref()?.id.as_deref());
        let account = compute(accounts, machine).await?;
        Ok(account.machines().read(submitted.map_or(Lookup::Owner(operation.request()), Lookup::Id)).await?)
    }

    async fn submit(self, connections: &Connections<'_>, claim: &Claim, attachment: Option<&NetworkAttachment>, creation: Creation) -> Result<Boot<'declaration>, DeploymentError> {
        let machine = self.0;
        let name = machine.id.name();
        let account = compute(connections.accounts, machine).await?;
        let machines = account.machines();
        let public = login_key(&connections.login(machine).await?).to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
        let label = format!("{name}.{}", connections.project);
        let holder = match (&creation, machines.replay()) {
            (Creation::First(_) | Creation::Retry, Replay::Token { .. } | Replay::Name) => machines.account().await?,
            _ => None,
        };
        let fingerprint = hex::encode(Hash::hash(&serde_json::to_vec(&(&label, holder, attachment, &public))?));
        let (operation, attempt, expected) = match creation {
            Creation::First(revision) => {
                let operation = OperationId { revision, target: OperationTarget::Machine(machine.id.clone()), action: OperationAction::Create };
                if let Some(settled) = claim.state().journal().get(&operation).and_then(Operation::outcome) {
                    let reason = match settled {
                        OperationOutcome::Rejected { reason } => reason.as_str(),
                        OperationOutcome::Applied => "the recorded server creation already completed without a stored allocation",
                    };
                    return Err(unsupported(machine, reason));
                }
                let allocation = Allocation {
                    request: self.fingerprint()?,
                    launch: Some(fingerprint),
                    dispatch: Some(Dispatch::Prepared),
                    id: None,
                    immutable_id: None,
                    scope: provider_scope(&machine.capacity)?,
                    operation: Some(operation.clone()),
                    submission: None,
                };
                let attempt = claim
                    .update(|state| {
                        state.contents.servers.insert(name.clone(), allocation);
                        state.journal_mut().intend(&operation, Timestamp::now(), Some(machine.id.clone()))
                    })
                    .await?;
                (operation, attempt, None)
            }
            _ => {
                let state = claim.state();
                let held = state.contents.servers.get(name).ok_or_else(|| unsupported(machine, "there is no pending allocation to recover"))?;
                let operation = self::creation(machine, held)?.clone();
                let attempt = claim.state().journal().require(&operation)?.request();
                if matches!(creation, Creation::Retry) {
                    (held.launch.as_deref() == Some(fingerprint.as_str()))
                        .ok_or_else(|| unsupported(machine, format!("request {attempt} needs its original account, network, and SSH public key to be sent again")))?;
                }
                (operation, attempt, record_identity(held).map(str::to_owned))
            }
        };
        let submission = match creation {
            Creation::Found(submission) => {
                claim.require_current().await?;
                submission
            }
            Creation::First(_) | Creation::Retry => {
                let (size, launch) = size(&machine.capacity)
                    .zip(machine.server_connection().and_then(|login| launch(&machine.capacity, &login)))
                    .ok_or_else(|| unsupported(machine, "there is no server creation request"))?;
                let request = machines::Request { name: &label, size: &size, boot: BootDisk::default(), network: attachment, public_key: &public, launch: &launch };
                let unsent = claim
                    .update(|state| {
                        let elapsed = Timestamp::now().duration_since(state.journal().require(&operation)?.at()).unsigned_abs();
                        let held = state
                            .contents
                            .servers
                            .get_mut(name)
                            .filter(|held| held.operation.as_ref() == Some(&operation))
                            .ok_or_else(|| unsupported(machine, "the selected request has no recorded allocation"))?;
                        let unsent = held.dispatch == Some(Dispatch::Prepared);
                        (unsent || machines.replay().repeats(elapsed)).ok_or_else(|| {
                            unsupported(machine, format!("the provider has no confirmed machine for request {attempt}. State its ID as `adopt` to take over the allocation if it appears"))
                        })?;
                        held.dispatch = Some(Dispatch::Sending);
                        Ok::<_, DeploymentError>(unsent)
                    })
                    .await?;
                match machines.create(request, attempt).await {
                    Ok(submission) => submission,
                    Err(error) if unsent && error.rejected() => {
                        let settled = claim.update(|state| {
                            state.contents.servers.remove(machine.id.name());
                            state.journal_mut().finish(&operation, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now())
                        });
                        settled.await?;
                        return Err(error.into());
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        };
        remember(claim, machine, &submission, None).await?;
        Ok(Boot { machine, attempt, submission, expected })
    }
}

struct Boot<'declaration> {
    machine: &'declaration Machine,
    attempt: Uuid,
    submission: Submission,
    expected: Option<String>,
}

impl Boot<'_> {
    async fn boot(&self, accounts: &Accounts, run: &Provisioning<'_>) -> Result<Observation<machines::Machine>, DeploymentError> {
        let machine = self.machine;
        let account = compute(accounts, machine).await?;
        let machines = account.machines();
        let lookup = self.submission.id.as_deref().map_or(Lookup::Owner(self.attempt), Lookup::Id);
        wait_for(machine, "running instance", run, async || {
            let progress = match &self.submission.operation {
                Some(operation) => machines.status(operation).await.map_err(DeploymentError::from)?,
                None => Progress::Finished,
            };
            match progress {
                Progress::Finished | Progress::Expired => Ok(()),
                Progress::Pending { after } => Err(BootError::Pending { after }),
                Progress::Awaiting(step) => Err(unsupported(machine, format!("{step}. Run apply or state repair again after activation")).into()),
                Progress::Failed { reason } => Err(unsupported(machine, reason).into()),
            }?;
            match machines.read(lookup).await.map_err(DeploymentError::from)? {
                None if self.expected.is_some() => Err(unsupported(machine, "the recorded server no longer exists").into()),
                None => Err(BootError::Pending { after: None }),
                Some(found) => {
                    identity(machine, self.expected.as_deref(), &found.identity.immutable)?;
                    (found.failure.is_some() || is_running(&found)).then_some(found).ok_or(BootError::Pending { after: None })
                }
            }
        })
        .await
    }

    async fn settled(&self, claim: &Claim, booted: Result<Observation<machines::Machine>, DeploymentError>) -> Result<Observation<machines::Machine>, DeploymentError> {
        match booted {
            Ok(Observation { failure: Some(reason), observed, .. }) if observed.power == PowerState::Deleted => {
                let rejected = |state: &mut Snapshot| {
                    let held = state.contents.servers.remove(self.machine.id.name()).ok_or_else(|| unsupported(self.machine, "the failed launch has no recorded allocation"))?;
                    state.journal_mut().finish(creation(self.machine, &held)?, OperationOutcome::Rejected { reason: reason.clone() }, Timestamp::now())?;
                    Ok::<_, DeploymentError>(())
                };
                claim.update(rejected).await?;
                Err(unsupported(self.machine, reason))
            }
            booted => {
                let saved = remember(claim, self.machine, &self.submission, booted.as_ref().ok()).await;
                let booted = booted.and_then(|found| match found.failure {
                    Some(reason) => Err(unsupported(self.machine, reason)),
                    None => Ok(found),
                });
                DeploymentError::cleaned(booted, saved)
            }
        }
    }
}

fn creation<'held>(machine: &Machine, held: &'held Allocation) -> Result<&'held OperationId, DeploymentError> {
    held.operation.as_ref().ok_or_else(|| unsupported(machine, "the recorded server names no creation"))
}

async fn compute(accounts: &Accounts, machine: &Machine) -> Result<ComputeAccount, AccountError> { accounts.compute(&machine.capacity, machine.origin.id()).await }

fn fits(capacity: &Capacity, instance: &Observation<machines::Machine>) -> bool { size(capacity).zip(provider(capacity)).is_some_and(|(size, provider)| size.matches(&instance.observed, provider)) }

fn is_running(instance: &Observation<machines::Machine>) -> bool { instance.observed.power == PowerState::Running }

#[derive(Debug, thiserror::Error)]
enum BootError {
    #[error("provider operation is still pending")]
    Pending { after: Option<Duration> },
    #[error(transparent)]
    Rejected(#[from] DeploymentError),
}

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(crate) async fn observe(connections: &Connections<'_>, machine: &Machine, state: &Snapshot) -> Result<Access, DeploymentError> {
    let (held, accounts) = (state.contents.servers.get(machine.id.name()), connections.accounts);
    match (&machine.capacity, &machine.origin, held) {
        (Capacity::Ssh(_), _, None) => Ok(Access { instance: None, connection: connections.open(machine, state).await.map(Some), provision: None }),
        (Capacity::Ssh(_), _, Some(_)) => Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")),
        (_, origin @ (Origin::Existing(id) | Origin::Adopt(id)), held) => {
            verify_scope(&machine.capacity, held)?;
            verify_reference(machine, held, id)?;
            let instance = located(accounts, &machine.capacity, id).await?;
            let (managed, sized) = (matches!(origin, Origin::Adopt(_)), fits(&machine.capacity, &instance));
            (managed || sized).ok_or_else(|| unsupported(machine, format!("declared {}, found {}", machine.capacity, instance.observed)))?;
            identity(machine, held.and_then(record_identity), &instance.identity.immutable)?;
            let outcome = held.and_then(|allocation| allocation.operation.as_ref()).and_then(|operation| state.journal().get(operation)).and_then(Operation::outcome);
            let provision = match (sized, outcome) {
                _ if !managed => None,
                (false, _) => Some(Provision::Resize),
                (true, Some(OperationOutcome::Applied)) if is_running(&instance) => None,
                (true, Some(OperationOutcome::Applied)) => Some(Provision::Initialize),
                (true, _) => Some(Provision::Adopt),
            };
            let connection = if managed && !is_running(&instance) { Ok(None) } else { connections.open_instance(machine, &instance, state).await.map(Some) };
            Ok(Access { instance: Some(instance), connection, provision })
        }
        (_, Origin::Create, None) => {
            Request::of(machine)?;
            Ok(Access { instance: None, connection: Ok(None), provision: Some(Provision::Allocate) })
        }
        (_, Origin::Create, Some(held)) => {
            let instance = Request::of(machine)?.recover(accounts, state, held).await?;
            instance.as_ref().map(|instance| identity(machine, record_identity(held), &instance.identity.immutable)).transpose()?;
            let created = held.operation.as_ref().and_then(|id| state.journal().get(id)).and_then(Operation::outcome) == Some(&OperationOutcome::Applied);
            let (connection, provision) = match &instance {
                Some(instance) if created => (connections.open_instance(machine, instance, state).await.map(Some), None),
                _ => (Ok(None), Some(if held.dispatch == Some(Dispatch::Prepared) { Provision::Allocate } else { Provision::Initialize })),
            };
            Ok(Access { instance, connection, provision })
        }
    }
}

pub(crate) async fn located(accounts: &Accounts, capacity: &Capacity, id: &str) -> Result<Observation<machines::Machine>, DeploymentError> {
    read_machine(accounts.compute(capacity, None).await?.machines(), capacity, id).await
}

async fn read_machine(machines: &dyn Supplier<machines::Machine>, capacity: &Capacity, id: &str) -> Result<Observation<machines::Machine>, DeploymentError> {
    machines.read(Lookup::Id(id)).await?.ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "the recorded machine" }.into())
}

pub(crate) fn unsupported(machine: &Machine, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: machine.id.name().clone(), reason: reason.into() } }

fn record_identity(allocation: &Allocation) -> Option<&str> { allocation.immutable_id.as_deref().or_else(|| allocation.operation.is_none().then_some(allocation.id.as_deref()).flatten()) }

fn identity(machine: &Machine, prior: Option<&str>, native: &str) -> Result<(), DeploymentError> {
    prior.is_none_or(|prior| prior == native).then_some(()).ok_or_else(|| unsupported(machine, format!("the provider instance changed to {native}")))
}

pub(crate) fn provider_scope(capacity: &Capacity) -> Result<Option<serde_json::Value>, DeploymentError> {
    capacity.provider_scope().map(serde_json::to_value).transpose().map_err(DeploymentError::from)
}

fn verify_reference(machine: &Machine, held: Option<&Allocation>, reference: &str) -> Result<(), DeploymentError> {
    let allowed = held.is_none_or(|Allocation { request, id, immutable_id, .. }| {
        request == reference || id.as_deref().or(immutable_id.as_deref()).is_none_or(|native| native == reference) || immutable_id.as_deref() == Some(reference)
    });
    allowed.then_some(()).ok_or_else(|| unsupported(machine, "the recorded server has a different provider reference"))
}

fn verify_scope(capacity: &Capacity, held: Option<&Allocation>) -> Result<(), DeploymentError> {
    let observed = provider_scope(capacity)?;
    let matches = held.and_then(|allocation| allocation.scope.as_ref()).is_none_or(|prior| observed.as_ref() == Some(prior));
    matches.then_some(()).ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "the account or location of the recorded server" }.into())
}

// --- [LIFECYCLE] -----------------------------------------------------------------------

pub(crate) async fn adopt(connections: &Connections<'_>, machine: &Machine, run: &Provisioning<'_>) -> Result<String, DeploymentError> {
    let Origin::Adopt(id) = &machine.origin else {
        return Err(unsupported(machine, "the definition reads this server through `existing`. State its ID as `adopt` to take it over"));
    };
    let (claim, state) = (run.claim, run.state());
    let held = state.contents.servers.get(machine.id.name());
    verify_scope(&machine.capacity, held)?;
    verify_reference(machine, held, id)?;
    let accounts = connections.accounts;
    let current = located(accounts, &machine.capacity, id).await?;
    let connection = connections.open_instance(machine, &current, &claim.state()).await?;
    let trusted = enrolled(machine, &claim.state(), &connection)?;
    adopt_existing(machine, accounts, (id, &current.identity.immutable), run).await?;
    record_host(claim, machine.id.name(), trusted.clone()).await?;
    Ok(trusted)
}

async fn adopt_existing(machine: &Machine, accounts: &Accounts, (reference, immutable): (&str, &str), run: &Provisioning<'_>) -> Result<Recorded, DeploymentError> {
    let (name, state) = (machine.id.name(), &run.state());
    let held = state.contents.servers.get(name);
    verify_scope(&machine.capacity, held)?;
    identity(machine, held.and_then(record_identity), immutable)?;
    let native = Identity { id: reference.to_owned(), immutable: immutable.to_owned() };
    let unidentified = held.is_some_and(|allocation| allocation.id.is_none());
    let recorded = held.and_then(|allocation| allocation.operation.clone());
    let outcome = |id: &OperationId| state.journal().get(id).and_then(Operation::outcome);
    if let Some(created) = recorded.as_ref().filter(|id| id.action != OperationAction::Adopt && !unidentified) {
        let applied = state.journal().get(created).filter(|entry| entry.outcome() == Some(&OperationOutcome::Applied));
        let owner = applied.ok_or_else(|| unsupported(machine, "the recorded provider allocation has not finished"))?.request();
        return Ok(Recorded { identity: native, owner: Some(owner) });
    }
    let ordered = recorded.clone().filter(|id| id.action == OperationAction::Create && outcome(id).is_none() && state.journal().get(id).is_some());
    let adopted = recorded.filter(|id| id.action == OperationAction::Adopt && (id.revision == run.revision || !matches!(outcome(id), Some(OperationOutcome::Rejected { .. }))));
    let id = adopted.unwrap_or_else(|| run.operation(&OperationTarget::Machine(machine.id.clone()), OperationAction::Adopt));
    let allocation = Allocation {
        request: held.map_or_else(|| reference.to_owned(), |entry| entry.request.clone()),
        launch: None,
        dispatch: None,
        id: Some(reference.to_owned()),
        immutable_id: Some(immutable.to_owned()),
        scope: provider_scope(&machine.capacity)?,
        operation: Some(id.clone()),
        submission: None,
    };
    let owner = run
        .claim
        .update(|draft| {
            draft.contents.servers.insert(name.clone(), allocation);
            let (journal, now) = (draft.journal_mut(), Timestamp::now());
            let reason = || OperationOutcome::Rejected { reason: format!("the definition names {reference} as this machine") };
            ordered.iter().try_for_each(|order| journal.finish(order, reason(), now))?;
            journal.intend(&id, now, Some(machine.id.clone()))
        })
        .await?;
    let target = Recorded { identity: native, owner: Some(owner) };
    change(accounts, machine, &target, &id, run).await?;
    Ok(target)
}

async fn change(accounts: &Accounts, machine: &Machine, target: &Recorded, id: &OperationId, run: &Provisioning<'_>) -> Result<bool, DeploymentError> {
    let account = compute(accounts, machine).await?;
    let (machines, size) = (account.machines(), size(&machine.capacity));
    let desired = match id.action {
        OperationAction::PowerOff => Some(Change::Power(Power::Off)),
        OperationAction::PowerOn => Some(Change::Power(Power::On)),
        OperationAction::Resize => size.as_ref().map(Change::Resize),
        _ => None,
    };
    let insists = run.halfway().filter(|_| id.action == OperationAction::PowerOff);
    let steps = Steps::of(
        async |_| {
            let current = read_machine(machines, &machine.capacity, &target.identity.id).await?;
            identity(machine, Some(&target.identity.immutable), &current.identity.immutable)?;
            Ok(Some(current))
        },
        |found: Option<&Observation<machines::Machine>>, _| {
            found.is_some_and(|found| match &desired {
                Some(change) => machines::Machine::compare(found, change, machines.provider()) == Standing::Settled,
                None => machines.owns(found, target.owner),
            })
        },
        async |_, request| {
            Ok(match &desired {
                Some(Change::Power(Power::Off)) => power_off(machines, target, insists, request).await,
                Some(change) => machines.change(target, change, request).await,
                None => machines.adopt(target).await,
            }?)
        },
        async |operation| machines.status(operation).await,
    );
    Ok(run.converge(id, Steps { machine: Some(machine.id.clone()), insists, ..steps }).await?.is_ready())
}

pub(crate) async fn power_off(machines: &dyn Supplier<machines::Machine>, target: &Recorded, insists: Option<Instant>, request: Uuid) -> Result<Submission, ProviderError> {
    let change = async |power| machines.change(target, &Change::Power(power), request).await;
    match insists {
        Some(at) if Instant::now() >= at => match change(Power::Cut).await {
            Err(error) if matches!(error.refusal(), Some(Refusal::Unsupported(_))) => change(Power::Off).await,
            answer => answer,
        },
        _ => change(Power::Off).await,
    }
}

async fn existing(machine: &Machine, accounts: &Accounts, reference: &str, observed: &Observation<machines::Machine>, run: &Provisioning<'_>) -> Result<(), DeploymentError> {
    let (name, state) = (machine.id.name(), run.state());
    let held = state.contents.servers.get(name);
    verify_scope(&machine.capacity, held)?;
    verify_reference(machine, held, reference)?;
    let immutable = observed.identity.immutable.as_str();
    identity(machine, held.and_then(record_identity), immutable)?;
    let resizes = matches!(machine.origin, Origin::Adopt(_)) && !fits(&machine.capacity, observed);
    (!resizes || !is_ordered(&machine.capacity)).ok_or_else(|| unsupported(machine, "this provider needs a separate resize or billing request"))?;
    if !matches!(machine.origin, Origin::Adopt(_)) {
        let scope = provider_scope(&machine.capacity)?;
        let request = held.map_or_else(|| reference.to_owned(), |entry| entry.request.clone());
        let operation = held.and_then(|allocation| allocation.operation.clone());
        let allocation = Allocation { request, launch: None, dispatch: None, id: Some(reference.to_owned()), immutable_id: Some(immutable.to_owned()), scope, operation, submission: None };
        let recorded = run.claim.update(|draft| {
            draft.contents.servers.insert(name.clone(), allocation);
            Ok::<_, StateFailure>(())
        });
        return Ok(recorded.await?);
    }
    let target = adopt_existing(machine, accounts, (reference, immutable), run).await?;
    let resizing: &[_] = if resizes { &[OperationAction::PowerOff, OperationAction::Resize] } else { &[] };
    for action in resizing.iter().copied().chain((resizes || !is_running(observed)).then_some(OperationAction::PowerOn)) {
        change(accounts, machine, &target, &run.operation(&OperationTarget::Machine(machine.id.clone()), action), run).await?;
    }
    Ok(())
}

// --- [ALLOCATION] ----------------------------------------------------------------------

pub(crate) async fn converge(
    connections: &Connections<'_>,
    machine: &Machine,
    (planned, attachment): (Option<&Observation<machines::Machine>>, Option<&NetworkAttachment>),
    run: &Provisioning<'_>,
) -> Result<(), DeploymentError> {
    let (accounts, state) = (connections.accounts, run.state());
    let held = state.contents.servers.get(machine.id.name());
    let is_created = |stored: &Allocation| stored.operation.as_ref().and_then(|id| state.journal().get(id)).and_then(Operation::outcome) == Some(&OperationOutcome::Applied);
    let boot = match (&machine.capacity, &machine.origin, held) {
        (Capacity::Ssh(_), _, Some(_)) => return Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")),
        (Capacity::Ssh(_), _, None) => return Ok(()),
        (_, Origin::Existing(id) | Origin::Adopt(id), _) => {
            let observed = planned.ok_or_else(|| unsupported(machine, "the provider instance was not resolved"))?;
            return Box::pin(existing(machine, accounts, id, observed, run)).await;
        }
        (_, Origin::Create, Some(held)) if is_created(held) => {
            verify_scope(&machine.capacity, Some(held))?;
            return planned.map_or(Ok(()), |planned| identity(machine, record_identity(held), &planned.identity.immutable));
        }
        (_, Origin::Create, Some(held)) => {
            let request = Request::of(machine)?;
            let found = request.recover(accounts, &state, held).await?;
            request.submit(connections, run.claim, attachment, followed(held, found.as_ref()).map_or(Creation::Retry, Creation::Found)).await?
        }
        (_, Origin::Create, None) => Request::of(machine)?.submit(connections, run.claim, attachment, Creation::First(run.revision)).await?,
    };
    let booted = boot.boot(accounts, run).await;
    boot.settled(run.claim, booted).await.map(drop)
}

pub(crate) async fn repair(connections: &Connections<'_>, machine: &Machine, run: &Provisioning<'_>) -> Result<Access, DeploymentError> {
    let claim = run.claim;
    let (name, accounts) = (machine.id.name(), connections.accounts);
    if machine.capacity.launches()
        && let Some(held) = claim.state().contents.servers.get(name)
        && claim.state().journal().require(creation(machine, held)?)?.outcome().is_none()
    {
        let request = Request::of(machine)?;
        let found = request.recover(accounts, &claim.state(), held).await?;
        let submission = followed(held, found.as_ref()).ok_or_else(|| unsupported(machine, "the provider holds no machine for its request. The next `apply` decides it"))?;
        let boot = request.submit(connections, claim, None, Creation::Found(submission)).await?;
        let booted = boot.boot(accounts, run).await;
        let instance = boot.settled(claim, booted).await?;
        let connection = Box::pin(first_login(connections, machine, run)).await?;
        record_host(claim, name, enrolled(machine, &claim.state(), &connection)?).await?;
        let ready = initialized(machine, connection, run).await?;
        return Ok(Access { instance: Some(instance), connection: Ok(Some(ready)), provision: None });
    }
    let Access { instance, connection, provision } = observe(connections, machine, &claim.state()).await?;
    let target = OperationTarget::Machine(machine.id.clone());
    let changes = [OperationAction::Adopt, OperationAction::PowerOff, OperationAction::PowerOn, OperationAction::Resize];
    let state = claim.state();
    let unresolved = state.journal().unsettled().filter(|(id, _)| id.target == target && changes.contains(&id.action)).max_by_key(|(_, entry)| entry.sequence());
    if let (Some(id), Some(instance), Some((operation, entry))) = (machine.origin.id(), instance.as_ref(), unresolved) {
        let (operation, held) = (operation.clone(), state.contents.servers.get(name));
        identity(machine, held.and_then(record_identity), &instance.identity.immutable)?;
        let allocated = held.and_then(|held| state.journal().get(held.operation.as_ref()?)).filter(|held| held.outcome() == Some(&OperationOutcome::Applied));
        let owner = if operation.action == OperationAction::Adopt { Some(entry.request()) } else { allocated.map(Operation::request) };
        if owner.is_some() {
            let observing = &Provisioning::observing(claim, operation.revision);
            let native = Identity { id: id.to_owned(), immutable: instance.identity.immutable.clone() };
            change(accounts, machine, &Recorded { identity: native, owner }, &operation, observing).await?;
        }
    }
    if let Ok(Some(connected)) = &connection
        && !claim.state().contents.hosts.contains_key(name)
    {
        record_host(claim, name, enrolled(machine, &claim.state(), connected)?).await?;
    }
    Ok(Access { instance, connection, provision })
}

pub(crate) async fn record_host(claim: &Claim, name: &Name, host_key: String) -> Result<(), StateFailure> {
    claim
        .update(|state| {
            state.contents.hosts.insert(name.clone(), host_key);
            Ok(())
        })
        .await
}

fn followed(held: &Allocation, found: Option<&Observation<machines::Machine>>) -> Option<Submission> {
    held.submission.clone().or_else(|| found.map(|found| Submission::new(&found.identity.id, None)))
}

async fn remember(claim: &Claim, machine: &Machine, submission: &Submission, observed: Option<&Observation<machines::Machine>>) -> Result<(), DeploymentError> {
    claim
        .update(|state| {
            let record = state.contents.servers.get_mut(machine.id.name()).ok_or_else(|| unsupported(machine, "the provider response has no recorded allocation"))?;
            if let Some(Identity { immutable, .. }) = observed.map(|found| &found.identity) {
                identity(machine, record_identity(record), immutable)?;
                record.immutable_id = Some(immutable.clone());
            }
            if let Some(id) = observed.map(|found| &found.identity.id).or(submission.id.as_ref()) {
                identity(machine, record.id.as_deref(), id)?;
                record.id = Some(id.clone());
            }
            record.submission = Some(submission.clone());
            Ok(())
        })
        .await
}

async fn wait_for<T>(machine: &Machine, subject: impl core::fmt::Display, run: &Provisioning<'_>, read: impl AsyncFn() -> Result<T, BootError>) -> Result<T, DeploymentError> {
    let retry = (async || read().await).retry(ExponentialBuilder::default().with_jitter().without_max_times());
    let retry = retry.when(|error| matches!(error, BootError::Pending { .. })).adjust(|error, delay| match error {
        BootError::Pending { after } => after.or(delay),
        BootError::Rejected(_) => delay,
    });
    let waited = run.stop.run_until_cancelled(timeout_at(run.deadline.unwrap_or_else(Instant::now), retry)).await.ok_or_else(|| DeploymentError::Unfinished {
        target: Box::new(OperationTarget::Machine(machine.id.clone())),
        action: OperationAction::Create,
        reason: "the run stopped",
    })?;
    waited.map_err(|error| unsupported(machine, format!("{subject} {error}")))?.map_err(|error| match error {
        BootError::Rejected(source) => source,
        BootError::Pending { .. } => unsupported(machine, error.to_string()),
    })
}

pub(crate) async fn first_login(connections: &Connections<'_>, machine: &Machine, run: &Provisioning<'_>) -> Result<zirbana_ssh::Client, DeploymentError> {
    let state = run.state();
    let policy = machine.server_connection().ok_or_else(|| unsupported(machine, "the provider server has no SSH connection policy"))?;
    let held = state.contents.servers.get(machine.id.name()).ok_or_else(|| unsupported(machine, "the server is awaiting provisioning"))?;
    let reference = held.id.as_deref().ok_or_else(|| unsupported(machine, "the provider did not return an instance reference"))?;
    let addressed = wait_for(machine, "server SSH address", run, async || {
        let current = located(connections.accounts, &machine.capacity, reference).await?;
        identity(machine, record_identity(held), &current.identity.immutable)?;
        address(&policy, &current.observed).map(|_| current).ok_or(BootError::Pending { after: None })
    })
    .await?;
    let is_early = |error: &DeploymentError| matches!(error, DeploymentError::Ssh(error) if error.is_retryable() || matches!(error, SshError::Login { partial: false, .. }));
    Box::pin(wait_for(machine, "SSH after first boot", run, async || match connections.open_instance(machine, &addressed, &state).await {
        Err(error) if is_early(&error) => {
            tracing::debug!(machine = %machine.id, %error, "the server does not accept a login yet");
            Err(BootError::Pending { after: None })
        }
        opened => Ok(opened?),
    }))
    .await
}

fn initialization_pending(machine: &Machine, state: &Snapshot) -> Result<Option<(OperationId, String)>, DeploymentError> {
    let created = state.contents.servers.get(machine.id.name()).filter(|_| machine.capacity.launches()).and_then(|held| held.operation.as_ref());
    let Some(operation) = created else { return Ok(None) };
    match state.journal().require(operation)?.outcome() {
        Some(OperationOutcome::Applied) => Ok(None),
        Some(OperationOutcome::Rejected { reason }) => Err(unsupported(machine, reason.clone())),
        None => {
            let native = state.contents.servers.get(machine.id.name()).and_then(record_identity).ok_or_else(|| unsupported(machine, "the server has no recorded identity"))?;
            Ok(Some((operation.clone(), native.to_owned())))
        }
    }
}

pub(crate) async fn initialized(machine: &Machine, connection: zirbana_ssh::Client, run: &Provisioning<'_>) -> Result<zirbana_ssh::Client, DeploymentError> {
    let Some((operation, native)) = initialization_pending(machine, &run.state())? else { return Ok(connection) };
    let mut host = zirbana_machine::Machine::from(connection);
    let within = run.deadline.map_or(Duration::ZERO, |deadline| deadline.saturating_duration_since(Instant::now()));
    if let CloudInit::Degraded { detail } = wait(&mut host, within).await? {
        tracing::warn!(machine = %machine.id, %detail, "cloud-init completed with warnings");
    }
    run.claim.complete(&operation, NativeReceipt::Machine { identity: native }, Timestamp::now()).await?;
    Ok(host.into_client().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected))?)
}
