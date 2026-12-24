use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use jiff::Timestamp;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;
use zirbana::machine::{Capacity, ExistingPolicy, Machine, Server};
use zirbana::names::Name;
use zirbana_accounts::{Identity, Lookup, Observation, Progress, ProviderError, Recorded, Refusal, Replay, Resource, Standing, Submission, Supplier};
use zirbana_compute::machines::{self, BootDisk, Change, NetworkAttachment, Power, PowerState};
use zirbana_machine::cloud_init::{CloudInit, wait};
use zirbana_ssh::SshError;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::errors::StateFailure;
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::DeploymentError;
use crate::accounts::compute::{ComputeAccount, is_ordered, launch, provider, size};
use crate::accounts::{AccountError, Accounts};
use crate::inventory::Provision;
use crate::machines::connections::{Connections, address, enrolled, login_key};
use crate::provisioning::{Provisioning, Steps};
use crate::record::{Allocation, Deployed, Dispatch};
use crate::report::Plan;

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

struct Request<'declaration> {
    machine: &'declaration Machine,
    settings: &'declaration Server,
}

enum Creation {
    First(Revision),
    Retry,
    Found(Submission),
}

impl<'declaration> Request<'declaration> {
    fn of(machine: &'declaration Machine) -> Result<Self, DeploymentError> {
        machine.provisioning().map(|settings| Self { machine, settings }).ok_or_else(|| unsupported(machine, "there is no server creation request"))
    }

    fn fingerprint(&self) -> Result<String, DeploymentError> {
        let encoded = serde_json::to_vec(&(&self.machine.capacity, self.settings))?;
        Ok(hex::encode(Hash::hash(&encoded)))
    }

    async fn recover(&self, accounts: &Accounts, state: &Snapshot<Deployed>, held: &Allocation) -> Result<Option<Observation<machines::Machine>>, DeploymentError> {
        verify_scope(&self.machine.capacity, Some(held))?;
        (held.request == self.fingerprint()?).ok_or_else(|| unsupported(self.machine, "the recorded server has different creation settings"))?;
        let operation = state.journal().require(creation(self.machine, held)?)?;
        if held.dispatch == Some(Dispatch::Prepared) {
            return Ok(None);
        }
        let submitted = held.id.as_deref().or_else(|| held.submission.as_ref()?.id.as_deref());
        let account = compute(accounts, self.machine).await?;
        Ok(account.machines().read(submitted.map_or(Lookup::Owner(operation.request()), Lookup::Id)).await?)
    }

    async fn submit(self, connections: &Connections<'_>, claim: &mut Claim<'_, Deployed>, attachment: Option<&NetworkAttachment>, creation: Creation) -> Result<Boot<'declaration>, DeploymentError> {
        let machine = self.machine;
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
                let held = claim.state().contents.servers.get(name).ok_or_else(|| unsupported(machine, "there is no pending allocation to recover"))?;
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
                let (size, launch) = size(&machine.capacity).zip(launch(self.settings)).ok_or_else(|| unsupported(machine, "there is no server creation request"))?;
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
                        (unsent || machines.replay().repeats(elapsed))
                            .ok_or_else(|| unsupported(machine, format!("the provider has no confirmed machine for request {attempt}. Use `existing` to adopt the allocation if it appears")))?;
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
    async fn boot(&self, accounts: &Accounts, deadline: Instant) -> Result<Observation<machines::Machine>, DeploymentError> {
        let machine = self.machine;
        let account = compute(accounts, machine).await?;
        let machines = account.machines();
        let lookup = self.submission.id.as_deref().map_or(Lookup::Owner(self.attempt), Lookup::Id);
        wait_for(machine, "running instance", deadline, async || {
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

    async fn settled(&self, claim: &mut Claim<'_, Deployed>, booted: Result<Observation<machines::Machine>, DeploymentError>) -> Result<Observation<machines::Machine>, DeploymentError> {
        match booted {
            Ok(Observation { failure: Some(reason), observed, .. }) if observed.power == PowerState::Deleted => {
                let rejected = |state: &mut Snapshot<Deployed>| {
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

async fn compute(accounts: &Accounts, machine: &Machine) -> Result<ComputeAccount, AccountError> { accounts.compute(&machine.capacity, machine.server.as_ref()).await }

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

pub(crate) async fn observe(connections: &Connections<'_>, machine: &Machine, state: &Snapshot<Deployed>) -> Result<Access, DeploymentError> {
    let (held, accounts) = (state.contents.servers.get(machine.id.name()), connections.accounts);
    match (&machine.capacity, &machine.server, held) {
        (Capacity::Ssh(_), None, None) => Ok(Access { instance: None, connection: connections.open(machine, state).await.map(Some), provision: None }),
        (Capacity::Ssh(_), _, _) => Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")),
        (_, Some(Server::Existing { id, policy, .. }), held) => {
            verify_scope(&machine.capacity, held)?;
            verify_reference(machine, held, id)?;
            let instance = located(accounts, &machine.capacity, id).await?;
            let fits = fits(&machine.capacity, &instance);
            (*policy == ExistingPolicy::Resize || fits).ok_or_else(|| unsupported(machine, format!("declared {}, found {}", machine.capacity, instance.observed)))?;
            identity(machine, held.and_then(record_identity), &instance.identity.immutable)?;
            let managed = held.and_then(|allocation| allocation.operation.as_ref()).and_then(|operation| state.journal().get(operation)).and_then(Operation::outcome);
            let resized = *policy == ExistingPolicy::Resize && !fits;
            let provision = match (*policy, resized, managed) {
                (ExistingPolicy::Resize, true, _) => Some(Provision::Resize),
                (ExistingPolicy::Resize | ExistingPolicy::Adopt, false, Some(OperationOutcome::Applied)) if is_running(&instance) => None,
                (ExistingPolicy::Resize, false, Some(OperationOutcome::Applied)) => Some(Provision::Initialize),
                (ExistingPolicy::Resize | ExistingPolicy::Adopt, false, _) => Some(Provision::Adopt),
                _ => None,
            };
            let connection = match (*policy, is_running(&instance)) {
                (ExistingPolicy::Resize, false) => Ok(None),
                _ => connections.open_instance(machine, &instance, state).await.map(Some),
            };
            Ok(Access { instance: Some(instance), connection, provision })
        }
        (_, Some(_), None) => {
            Request::of(machine)?;
            Ok(Access { instance: None, connection: Ok(None), provision: Some(Provision::Allocate) })
        }
        (_, Some(_), Some(held)) => {
            let instance = Request::of(machine)?.recover(accounts, state, held).await?;
            instance.as_ref().map(|instance| identity(machine, record_identity(held), &instance.identity.immutable)).transpose()?;
            let created = held.operation.as_ref().and_then(|id| state.journal().get(id)).and_then(Operation::outcome) == Some(&OperationOutcome::Applied);
            let (connection, provision) = match &instance {
                Some(instance) if created => (connections.open_instance(machine, instance, state).await.map(Some), None),
                _ => (Ok(None), Some(if held.dispatch == Some(Dispatch::Prepared) { Provision::Allocate } else { Provision::Initialize })),
            };
            Ok(Access { instance, connection, provision })
        }
        (_, None, _) => Err(unsupported(machine, "choose a provider instance or an explicit creation request")),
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

pub(crate) async fn adopt(connections: &Connections<'_>, machine: &Machine, revision: Revision, claim: &mut Claim<'_, Deployed>, deadline: Instant) -> Result<String, DeploymentError> {
    let Some(Server::Existing { id, policy: ExistingPolicy::Adopt | ExistingPolicy::Resize, .. }) = &machine.server else {
        return Err(unsupported(machine, "provider adoption requires an explicit existing server and adoption policy"));
    };
    let held = claim.state().contents.servers.get(machine.id.name());
    verify_scope(&machine.capacity, held)?;
    verify_reference(machine, held, id)?;
    let accounts = connections.accounts;
    let current = located(accounts, &machine.capacity, id).await?;
    let connection = connections.open_instance(machine, &current, claim.state()).await?;
    let trusted = enrolled(machine, claim.state(), &connection)?;
    adopt_existing(machine, accounts, (id, &current.identity.immutable), &mut Provisioning { claim, revision, deadline: Some(deadline) }).await?;
    record_host(claim, machine.id.name(), trusted.clone()).await?;
    Ok(trusted)
}

async fn adopt_existing(machine: &Machine, accounts: &Accounts, (reference, immutable): (&str, &str), run: &mut Provisioning<'_, '_>) -> Result<Recorded, DeploymentError> {
    let (name, state) = (machine.id.name(), run.state());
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

async fn change(accounts: &Accounts, machine: &Machine, target: &Recorded, id: &OperationId, run: &mut Provisioning<'_, '_>) -> Result<bool, DeploymentError> {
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

async fn existing(
    rollout: &crate::machines::Rollout<'_>,
    connections: &Connections<'_>,
    machine: &Machine,
    (reference, policy, expected): (&str, ExistingPolicy, &Observation<machines::Machine>),
    cached: Option<zirbana_ssh::Client>,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
) -> Result<zirbana_ssh::Client, DeploymentError> {
    let (name, accounts) = (machine.id.name(), connections.accounts);
    let held = claim.state().contents.servers.get(name);
    verify_scope(&machine.capacity, held)?;
    verify_reference(machine, held, reference)?;
    let prior = held.and_then(record_identity).unwrap_or(&expected.identity.immutable);
    let read = async |native: &str| {
        let current = located(accounts, &machine.capacity, reference).await?;
        identity(machine, Some(native), &current.identity.immutable)?;
        Ok::<_, DeploymentError>(current)
    };
    let observed = read(prior).await?;
    let addresses = |instance: &machines::Machine| [instance.public.iter().copied().collect::<BTreeSet<_>>(), instance.private.iter().copied().collect()];
    let (now, planned) = (&observed.observed, &expected.observed);
    let unchanged = now.size == planned.size
        && now.hardware.vcpus == planned.hardware.vcpus
        && now.hardware.memory_bytes == planned.hardware.memory_bytes
        && now.power == planned.power
        && addresses(now) == addresses(planned);
    unchanged.then_some(()).ok_or_else(|| unsupported(machine, "provider size, power or addresses changed after planning"))?;
    let immutable = observed.identity.immutable.as_str();
    let may_resize = policy == ExistingPolicy::Resize && !fits(&machine.capacity, &observed);
    (!may_resize || !is_ordered(&machine.capacity)).then_some(()).ok_or_else(|| unsupported(machine, "this provider needs a separate resize or billing request"))?;
    let owning = match policy {
        ExistingPolicy::Adopt | ExistingPolicy::Resize =>
            Some(adopt_existing(machine, accounts, (reference, immutable), &mut Provisioning { claim, revision, deadline: Some(rollout.deadline) }).await?),
        ExistingPolicy::Observe => {
            let scope = provider_scope(&machine.capacity)?;
            let request = held.map_or_else(|| reference.to_owned(), |entry| entry.request.clone());
            let operation = held.and_then(|allocation| allocation.operation.clone());
            claim
                .update(|state| {
                    state.contents.servers.insert(
                        name.clone(),
                        Allocation { request, launch: None, dispatch: None, id: Some(reference.to_owned()), immutable_id: Some(immutable.to_owned()), scope, operation, submission: None },
                    );
                    Ok::<_, StateFailure>(())
                })
                .await?;
            None
        }
    };
    let current = match (policy, owning, may_resize, is_running(&observed)) {
        (ExistingPolicy::Resize, Some(target), true, _) | (ExistingPolicy::Resize, Some(target), false, false) => {
            let mut run = Provisioning { claim, revision, deadline: Some(rollout.deadline) };
            let resizing: &[_] = if may_resize { &[OperationAction::PowerOff, OperationAction::Resize] } else { &[] };
            for action in resizing.iter().copied().chain([OperationAction::PowerOn]) {
                let id = run.operation(&OperationTarget::Machine(machine.id.clone()), action);
                change(accounts, machine, &target, &id, &mut run).await?;
            }
            Some(read(immutable).await?)
        }
        _ => None,
    };
    let current = assets(rollout, accounts, machine, current.as_ref().unwrap_or(&observed), revision, claim).await?.or(current);
    let connection = match (current, cached) {
        (None, Some(connection)) => connection,
        (current, _) => connections.open_instance(machine, current.as_ref().unwrap_or(&observed), claim.state()).await?,
    };
    record_host(claim, name, enrolled(machine, claim.state(), &connection)?).await?;
    Ok(connection)
}

async fn assets(
    rollout: &crate::machines::Rollout<'_>,
    accounts: &Accounts,
    machine: &Machine,
    instance: &Observation<machines::Machine>,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
) -> Result<Option<Observation<machines::Machine>>, DeploymentError> {
    let changed = crate::storage::reconcile_machine(rollout.environment, machine, instance, accounts, claim, (revision, rollout.deadline)).await?;
    if !changed {
        return Ok(None);
    }
    let reference = claim.state().contents.servers.get(machine.id.name()).and_then(|record| record.id.as_deref()).ok_or_else(|| unsupported(machine, "the asset target has no provider reference"))?;
    let current = located(accounts, &machine.capacity, reference).await?;
    identity(machine, Some(&instance.identity.immutable), &current.identity.immutable)?;
    Ok(Some(current))
}

// --- [ALLOCATION] ----------------------------------------------------------------------

pub(super) async fn provision(
    rollout: &crate::machines::Rollout<'_>,
    plan: &Plan,
    attachments: &BTreeMap<Name, NetworkAttachment>,
    machines: &mut BTreeMap<Name, zirbana_ssh::Client>,
    claim: &mut Claim<'_, Deployed>,
) -> Result<Vec<(Name, DeploymentError)>, DeploymentError> {
    let accounts = Accounts::new(rollout.secrets, rollout.native);
    let connections = Connections::new(rollout.project, rollout.environment, &accounts, rollout.secrets);
    let revision = claim.state().pending().map(|pending| pending.revision).ok_or_else(|| unsupported_environment(rollout, "machine allocation requires a recorded release identity"))?;
    let mut failures = Vec::new();
    let mut launches = Vec::new();
    for machine in &rollout.environment.machines {
        let name = machine.id.name();
        let observed = || plan.server(name).ok_or_else(|| unsupported(machine, "the provider instance was not resolved"));
        let result = async {
            let held = claim.state().contents.servers.get(name);
            match (&machine.server, held, machines.get(name)) {
                (None, Some(_), _) => Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")),
                (Some(Server::Existing { id, policy, .. }), _, _) => {
                    let connection = Box::pin(existing(rollout, &connections, machine, (id, *policy, observed()?), machines.remove(name), revision, claim)).await?;
                    machines.insert(name.clone(), connection);
                    Ok(None)
                }
                (None, None, Some(ssh)) => {
                    record_host(claim, name, enrolled(machine, claim.state(), ssh)?).await?;
                    Ok(None)
                }
                (Some(_), Some(held), Some(ssh)) => {
                    verify_scope(&machine.capacity, Some(held))?;
                    let observed = observed()?;
                    identity(machine, record_identity(held), &observed.identity.immutable)?;
                    let ready = match assets(rollout, &accounts, machine, observed, revision, claim).await? {
                        Some(instance) => connections.open_instance(machine, &instance, claim.state()).await?,
                        None => ssh.clone(),
                    };
                    record_host(claim, name, enrolled(machine, claim.state(), &ready)?).await?;
                    machines.insert(name.clone(), ready);
                    Ok(None)
                }
                (None, _, None) => Err(unsupported(machine, "the SSH connection was not resolved")),
                (Some(_), Some(held), None) => {
                    let request = Request::of(machine)?;
                    let found = request.recover(&accounts, claim.state(), held).await?;
                    let planned = plan.server(name).map(|instance| instance.identity.immutable.as_str());
                    let recorded = record_identity(held).or_else(|| found.as_ref().map(|found| found.identity.immutable.as_str()));
                    recorded.map(|native| identity(machine, planned, native)).transpose()?;
                    let boot = request.submit(&connections, claim, attachments.get(name), followed(held, found.as_ref()).map_or(Creation::Retry, Creation::Found)).await?;
                    Ok(Some(Boot { expected: boot.expected.or_else(|| planned.map(str::to_owned)), ..boot }))
                }
                (Some(_), None, _) => Request::of(machine)?.submit(&connections, claim, attachments.get(name), Creation::First(revision)).await.map(Some),
            }
        }
        .await;
        match result {
            Ok(launch) => launches.extend(launch),
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => {
                machines.remove(name);
                failures.push((name.clone(), error));
            }
        }
    }

    let boots = stream::iter(launches)
        .map(async |launch| {
            let booted = launch.boot(&accounts, rollout.deadline).await;
            (launch, booted)
        })
        .buffer_unordered(rollout.bound.get());
    let mut boots = core::pin::pin!(boots);
    let mut started = Vec::new();
    while let Some((launch, booted)) = boots.next().await {
        let machine = launch.machine;
        let ready = async {
            let instance = launch.settled(claim, booted).await?;
            Ok(assets(rollout, &accounts, machine, &instance, revision, claim).await?.unwrap_or(instance))
        };
        match ready.await {
            Ok(instance) => started.push((machine, instance)),
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((machine.id.name().clone(), error)),
        }
    }
    let logins = stream::iter(&started).map(async |(machine, instance)| (machine, first_login(&connections, machine, instance, claim.state(), rollout.deadline).await)).buffered(rollout.bound.get());
    let logins = logins.collect::<Vec<_>>().await;
    for (machine, connected) in logins {
        let name = machine.id.name();
        match connected.and_then(|connection| enrolled(machine, claim.state(), &connection).map(|key| (connection, key))) {
            Ok((connection, key)) => {
                record_host(claim, name, key).await?;
                machines.insert(name.clone(), connection);
            }
            Err(error) => failures.push((name.clone(), error)),
        }
    }
    Ok(failures)
}

pub(crate) async fn repair(connections: &Connections<'_>, machine: &Machine, claim: &mut Claim<'_, Deployed>, deadline: Instant) -> Result<Access, DeploymentError> {
    let (name, accounts) = (machine.id.name(), connections.accounts);
    if machine.provisioning().is_some()
        && let Some(held) = claim.state().contents.servers.get(name)
        && claim.state().journal().require(creation(machine, held)?)?.outcome().is_none()
    {
        let request = Request::of(machine)?;
        let found = request.recover(accounts, claim.state(), held).await?;
        let submission = followed(held, found.as_ref()).ok_or_else(|| unsupported(machine, "the provider holds no machine for its request. The next `apply` decides it"))?;
        let boot = request.submit(connections, claim, None, Creation::Found(submission)).await?;
        let booted = boot.boot(accounts, deadline).await;
        let instance = boot.settled(claim, booted).await?;
        let connection = first_login(connections, machine, &instance, claim.state(), deadline).await?;
        record_host(claim, name, enrolled(machine, claim.state(), &connection)?).await?;
        let ready = initialized(machine, connection, claim, deadline).await?;
        return Ok(Access { instance: Some(instance), connection: Ok(Some(ready)), provision: None });
    }
    let Access { instance, connection, provision } = observe(connections, machine, claim.state()).await?;
    let target = OperationTarget::Machine(machine.id.clone());
    let changes = [OperationAction::Adopt, OperationAction::PowerOff, OperationAction::PowerOn, OperationAction::Resize];
    let unresolved = claim.state().journal().unsettled().filter(|(id, _)| id.target == target && changes.contains(&id.action)).max_by_key(|(_, entry)| entry.sequence());
    if let (Some(Server::Existing { id, .. }), Some(instance), Some((operation, entry))) = (&machine.server, instance.as_ref(), unresolved) {
        let (operation, held) = (operation.clone(), claim.state().contents.servers.get(name));
        identity(machine, held.and_then(record_identity), &instance.identity.immutable)?;
        let allocated = held.and_then(|held| claim.state().journal().get(held.operation.as_ref()?)).filter(|held| held.outcome() == Some(&OperationOutcome::Applied));
        let owner = if operation.action == OperationAction::Adopt { Some(entry.request()) } else { allocated.map(Operation::request) };
        if owner.is_some() {
            let run = &mut Provisioning { claim, revision: operation.revision, deadline: None };
            let native = Identity { id: id.clone(), immutable: instance.identity.immutable.clone() };
            change(accounts, machine, &Recorded { identity: native, owner }, &operation, run).await?;
        }
    }
    if let Ok(Some(connected)) = &connection
        && !claim.state().contents.hosts.contains_key(name)
    {
        record_host(claim, name, enrolled(machine, claim.state(), connected)?).await?;
    }
    Ok(Access { instance, connection, provision })
}

fn unsupported_environment(rollout: &crate::machines::Rollout<'_>, reason: &str) -> DeploymentError {
    DeploymentError::Unsupported { target: rollout.environment.id.name().clone(), reason: reason.to_owned() }
}

async fn record_host(claim: &mut Claim<'_, Deployed>, name: &Name, host_key: String) -> Result<(), StateFailure> {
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

async fn remember(claim: &mut Claim<'_, Deployed>, machine: &Machine, submission: &Submission, observed: Option<&Observation<machines::Machine>>) -> Result<(), DeploymentError> {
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

async fn wait_for<T>(machine: &Machine, subject: impl core::fmt::Display, deadline: Instant, read: impl AsyncFn() -> Result<T, BootError>) -> Result<T, DeploymentError> {
    let retry = (async || read().await).retry(ExponentialBuilder::default().with_jitter().without_max_times());
    let retry = retry.when(|error| matches!(error, BootError::Pending { .. })).adjust(|error, delay| match error {
        BootError::Pending { after } => after.or(delay),
        BootError::Rejected(_) => delay,
    });
    timeout_at(deadline, retry).await.map_err(|error| unsupported(machine, format!("{subject} {error}")))?.map_err(|error| match error {
        BootError::Rejected(source) => source,
        BootError::Pending { .. } => unsupported(machine, error.to_string()),
    })
}

async fn first_login(
    connections: &Connections<'_>,
    machine: &Machine,
    instance: &Observation<machines::Machine>,
    state: &Snapshot<Deployed>,
    deadline: Instant,
) -> Result<zirbana_ssh::Client, DeploymentError> {
    let policy = machine.server_connection().ok_or_else(|| unsupported(machine, "the provider server has no SSH connection policy"))?;
    let reference = state.contents.servers.get(machine.id.name()).and_then(|held| held.id.as_deref()).ok_or_else(|| unsupported(machine, "the provider did not return an instance reference"))?;
    let addressed = wait_for(machine, "server SSH address", deadline, async || {
        let current = located(connections.accounts, &machine.capacity, reference).await?;
        identity(machine, Some(&instance.identity.immutable), &current.identity.immutable)?;
        address(&policy, &current.observed).map(|_| current).ok_or(BootError::Pending { after: None })
    })
    .await?;
    let refused = |error: &DeploymentError| matches!(error, DeploymentError::Ssh(error) if error.is_retryable() || matches!(error, SshError::Login { partial: false, .. }));
    let open = || connections.open_instance(machine, &addressed, state);
    let login = open.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(refused);
    timeout_at(deadline, login).await.map_err(|error| unsupported(machine, format!("SSH after first boot {error}")))?
}

pub(super) fn initialization_pending(machine: &Machine, state: &Snapshot<Deployed>) -> Result<Option<(OperationId, String)>, DeploymentError> {
    let created = state.contents.servers.get(machine.id.name()).filter(|_| machine.provisioning().is_some()).and_then(|held| held.operation.as_ref());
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

pub(super) async fn wait_initialized(machine: &Machine, connection: zirbana_ssh::Client, deadline: Instant) -> Result<zirbana_ssh::Client, DeploymentError> {
    let mut host = zirbana_machine::Machine::from(connection);
    let status = wait(&mut host, deadline.saturating_duration_since(Instant::now())).await?;
    if let CloudInit::Degraded { detail } = status {
        tracing::warn!(machine = %machine.id, %detail, "cloud-init completed with warnings");
    }
    Ok(host.into_client().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected))?)
}

pub(super) async fn initialized(machine: &Machine, connection: zirbana_ssh::Client, claim: &mut Claim<'_, Deployed>, deadline: Instant) -> Result<zirbana_ssh::Client, DeploymentError> {
    match initialization_pending(machine, claim.state())? {
        None => Ok(connection),
        Some((operation, native)) => {
            let ready = wait_initialized(machine, connection, deadline).await?;
            claim.complete(&operation, NativeReceipt::Machine { identity: native }, Timestamp::now()).await?;
            Ok(ready)
        }
    }
}
