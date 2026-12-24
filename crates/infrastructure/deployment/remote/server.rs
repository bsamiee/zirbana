use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use jiff::Timestamp;
use serde_json::Value;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;
use zirbana::machine::{Capacity, ExistingPolicy, Machine, Server};
use zirbana::names::Name;
use zirbana_accounts::Observation;
use zirbana_compute::machines::{self, Change, CreateRequest, MachineIdentity, Machines, NetworkAttachment, Receipt};
use zirbana_machine::cloud_init::{CloudInit, wait};
use zirbana_provisioning::change::Key;
use zirbana_provisioning::claim::Shared;
use zirbana_provisioning::journal::Provisioning;
use zirbana_provisioning::reconciler::{Attempt, Reconciler, Repetition};
use zirbana_ssh::SshError;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::errors::StateFailure;
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::DeploymentError;
use crate::accounts::compute::is_ordered;
use crate::accounts::{AccountError, Accounts};
use crate::inventory::Provision;
use crate::machines::connections::{Connections, address, enrolled, login_key};
use crate::record::{Allocation, Deployed, Dispatch, provisioning};
use crate::report::Plan;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Access {
    pub(crate) instance: Option<machines::Machine>,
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
    Found(Receipt),
}

impl<'declaration> Request<'declaration> {
    fn of(machine: &'declaration Machine) -> Result<Self, DeploymentError> {
        machine.provisioning().map(|settings| Self { machine, settings }).ok_or_else(|| unsupported(machine, "there is no server creation request"))
    }

    fn fingerprint(&self) -> Result<String, DeploymentError> {
        let encoded = serde_json::to_vec(&(&self.machine.capacity, self.settings))?;
        Ok(hex::encode(Hash::hash(&encoded)))
    }

    async fn recover(&self, accounts: &Accounts, state: &Snapshot<Deployed>, held: &Allocation) -> Result<Option<Receipt>, DeploymentError> {
        verify_scope(&self.machine.capacity, Some(held))?;
        (held.request == self.fingerprint()?).ok_or_else(|| unsupported(self.machine, "the recorded server has different creation settings"))?;
        let operation = state.journal().require(creation(self.machine, held)?)?;
        if held.dispatch == Some(Dispatch::Prepared) {
            return Ok(None);
        }
        let recovered = machines(accounts, self.machine).await?.recover(operation.request(), held.receipt.as_ref()).await?;
        let found = recovered.as_ref().and_then(|receipt| receipt.id.as_deref());
        (held.id.as_deref().zip(found).is_none_or(|(held, found)| held == found)).then_some(recovered).ok_or_else(|| unsupported(self.machine, "the provider returned a different allocation identity"))
    }

    async fn submit(self, connections: &Connections<'_>, claim: &mut Claim<'_, Deployed>, attachment: Option<&NetworkAttachment>, creation: Creation) -> Result<Boot<'declaration>, DeploymentError> {
        let machine = self.machine;
        let name = machine.id.name();
        let machines = machines(connections.accounts, machine).await?;
        let public = login_key(&connections.login(machine).await?).to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
        let label = format!("{name}.{}", connections.project);
        let account = match creation {
            Creation::Found(_) => None,
            Creation::First(_) | Creation::Retry => machines.creation_account().await?,
        };
        let launch = hex::encode(Hash::hash(&serde_json::to_vec(&(&label, account, attachment, &public))?));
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
                    launch: Some(launch),
                    dispatch: Some(Dispatch::Prepared),
                    id: None,
                    immutable_id: None,
                    scope: provider_scope(&machine.capacity)?,
                    operation: Some(operation.clone()),
                    receipt: None,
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
                    (held.launch.as_deref() == Some(launch.as_str()))
                        .ok_or_else(|| unsupported(machine, format!("request {attempt} needs its original account, network, and SSH public key to be sent again")))?;
                }
                (operation, attempt, record_identity(held).map(str::to_owned))
            }
        };
        let request = CreateRequest { name: &label, owner: attempt, network: attachment, public_key: &public };
        let receipt = match creation {
            Creation::Found(receipt) => {
                claim.require_current().await?;
                machines.resume(&request, &receipt).await?
            }
            Creation::First(_) | Creation::Retry => {
                let unsent = claim
                    .update(|state| {
                        let held = state
                            .contents
                            .servers
                            .get_mut(name)
                            .filter(|held| held.operation.as_ref() == Some(&operation))
                            .ok_or_else(|| unsupported(machine, "the selected request has no recorded allocation"))?;
                        let unsent = held.dispatch == Some(Dispatch::Prepared);
                        (unsent || machines.create_is_idempotent())
                            .ok_or_else(|| unsupported(machine, format!("the provider has no confirmed machine for request {attempt}. Use `existing` to adopt the allocation if it appears")))?;
                        held.dispatch = Some(Dispatch::Sending);
                        Ok::<_, DeploymentError>(unsent)
                    })
                    .await?;
                match machines.create(&request).await {
                    Ok(receipt) => receipt,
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
        remember(claim, machine, &receipt, None).await?;
        awaited(machine, &receipt)?;
        Ok(Boot { machine, attempt, receipt: Mutex::new(receipt), expected })
    }
}

struct Boot<'declaration> {
    machine: &'declaration Machine,
    attempt: Uuid,
    receipt: Mutex<Receipt>,
    expected: Option<String>,
}

impl Boot<'_> {
    fn receipt(&self) -> Receipt { self.receipt.lock().unwrap_or_else(PoisonError::into_inner).clone() }

    async fn boot(&self, accounts: &Accounts, deadline: Instant) -> Result<machines::Machine, DeploymentError> {
        let machine = self.machine;
        let machines = machines(accounts, machine).await?;
        wait_for(machine, "running instance", deadline, async || {
            let Some(receipt) = machines.recover(self.attempt, Some(&self.receipt())).await? else { return Ok(None) };
            self.receipt.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&receipt);
            awaited(machine, &receipt)?;
            let instance = machines.created(&receipt).await?.filter(machines::Machine::is_running);
            instance.as_ref().map(|instance| identity(machine, self.expected.as_deref(), &instance.id)).transpose()?;
            Ok(instance)
        })
        .await
    }

    async fn settled(&self, claim: &mut Claim<'_, Deployed>, booted: Result<machines::Machine, DeploymentError>) -> Result<machines::Machine, DeploymentError> {
        let saved = remember(claim, self.machine, &self.receipt(), booted.as_ref().ok()).await;
        DeploymentError::cleaned(booted, saved)
    }
}

fn creation<'held>(machine: &Machine, held: &'held Allocation) -> Result<&'held OperationId, DeploymentError> {
    held.operation.as_ref().ok_or_else(|| unsupported(machine, "the recorded server names no creation"))
}

async fn machines(accounts: &Accounts, machine: &Machine) -> Result<Machines, AccountError> { accounts.machines(&machine.capacity, machine.provisioning()).await }

fn awaited(machine: &Machine, receipt: &Receipt) -> Result<(), DeploymentError> {
    receipt.awaiting.as_ref().map_or(Ok(()), |step| Err(unsupported(machine, format!("{step}. Run apply or state repair again after activation"))))
}

#[derive(Debug, thiserror::Error)]
enum BootError {
    #[error("provider operation is still pending")]
    Pending,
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
            let machines = machines(accounts, machine).await?;
            let instance = read_machine(&machines, &machine.capacity, id).await?;
            (*policy == ExistingPolicy::Resize || machines.matches_size(&instance)).ok_or_else(|| unsupported(machine, format!("declared {}, found {instance}", machine.capacity)))?;
            identity(machine, held.and_then(record_identity), &instance.id)?;
            let managed = held.and_then(|allocation| allocation.operation.as_ref()).and_then(|operation| state.journal().get(operation)).and_then(Operation::outcome);
            let resized = *policy == ExistingPolicy::Resize && !machines.matches_size(&instance);
            let provision = match (*policy, resized, managed) {
                (ExistingPolicy::Resize, true, _) => Some(Provision::Resize),
                (ExistingPolicy::Resize | ExistingPolicy::Adopt, false, Some(OperationOutcome::Applied)) if instance.is_running() => None,
                (ExistingPolicy::Resize, false, Some(OperationOutcome::Applied)) => Some(Provision::Initialize),
                (ExistingPolicy::Resize | ExistingPolicy::Adopt, false, _) => Some(Provision::Adopt),
                _ => None,
            };
            let connection = match (*policy, instance.is_running()) {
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
            let receipt = Request::of(machine)?.recover(accounts, state, held).await?;
            let instance = match &receipt {
                Some(receipt) => machines(accounts, machine).await?.created(receipt).await?,
                None => None,
            };
            instance.as_ref().map(|instance| identity(machine, record_identity(held), &instance.id)).transpose()?;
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

pub(crate) async fn located(accounts: &Accounts, capacity: &Capacity, id: &str) -> Result<machines::Machine, DeploymentError> {
    read_machine(&accounts.machines(capacity, None).await?, capacity, id).await
}

async fn read_machine(machines: &Machines, capacity: &Capacity, id: &str) -> Result<machines::Machine, DeploymentError> {
    machines.read(id).await?.ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "the recorded machine" }.into())
}

pub(crate) fn unsupported(machine: &Machine, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: machine.id.name().clone(), reason: reason.into() } }

fn record_identity(allocation: &Allocation) -> Option<&str> { allocation.immutable_id.as_deref().or_else(|| allocation.operation.is_none().then_some(allocation.id.as_deref()).flatten()) }

fn identity(machine: &Machine, prior: Option<&str>, native: &str) -> Result<(), DeploymentError> {
    prior.is_none_or(|prior| prior == native).then_some(()).ok_or_else(|| unsupported(machine, format!("the provider instance changed to {native}")))
}

pub(crate) fn provider_scope(capacity: &Capacity) -> Result<Option<Value>, DeploymentError> { capacity.provider_scope().map(serde_json::to_value).transpose().map_err(DeploymentError::from) }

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
    adopt_existing(machine, accounts, (id, &current.id), &provisioning(claim, revision, Some(deadline))).await?;
    record_host(claim, machine.id.name(), trusted.clone()).await?;
    Ok(trusted)
}

async fn adopt_existing<'native>(
    machine: &Machine,
    accounts: &Accounts,
    (reference, immutable): (&'native str, &'native str),
    run: &Provisioning<Shared<'_, '_, Deployed>>,
) -> Result<MachineIdentity<'native>, DeploymentError> {
    let (name, state) = (machine.id.name(), run.journal.state());
    let held = state.contents.servers.get(name);
    verify_scope(&machine.capacity, held)?;
    identity(machine, held.and_then(record_identity), immutable)?;
    let unidentified = held.is_some_and(|allocation| allocation.id.is_none());
    let recorded = held.and_then(|allocation| allocation.operation.clone());
    let outcome = |id: &OperationId| state.journal().get(id).and_then(Operation::outcome);
    if let Some(created) = recorded.as_ref().filter(|id| id.action != OperationAction::Adopt && !unidentified) {
        let applied = state.journal().get(created).filter(|entry| entry.outcome() == Some(&OperationOutcome::Applied));
        let owner = applied.ok_or_else(|| unsupported(machine, "the recorded provider allocation has not finished"))?.request();
        return Ok(MachineIdentity { id: reference, immutable, owner: Some(owner) });
    }
    let ordered = recorded.clone().filter(|id| id.action == OperationAction::Create && outcome(id).is_none() && state.journal().get(id).is_some());
    let target = OperationTarget::Machine(machine.id.clone());
    let adopted = recorded.filter(|id| id.action == OperationAction::Adopt && !matches!(outcome(id), Some(OperationOutcome::Rejected { .. })));
    let open = || state.journal().unsettled_for(&target, OperationAction::Adopt).map(|(id, _)| id.clone());
    let id = adopted.or_else(open).unwrap_or_else(|| OperationId { revision: Revision::new(Timestamp::now()), target: target.clone(), action: OperationAction::Adopt });
    let settled = outcome(&id).is_some();
    let allocation = Allocation {
        request: held.map_or_else(|| reference.to_owned(), |entry| entry.request.clone()),
        launch: None,
        dispatch: None,
        id: Some(reference.to_owned()),
        immutable_id: Some(immutable.to_owned()),
        scope: provider_scope(&machine.capacity)?,
        operation: Some(id.clone()),
        receipt: None,
    };
    let owner = run
        .journal
        .update(|draft| {
            draft.contents.servers.insert(name.clone(), allocation);
            let (journal, now) = (draft.journal_mut(), Timestamp::now());
            let reason = || OperationOutcome::Rejected { reason: format!("the definition names {reference} as this machine") };
            ordered.iter().try_for_each(|order| journal.finish(order, reason(), now))?;
            journal.intend(&id, now, Some(machine.id.clone()))
        })
        .await?;
    let native = MachineIdentity { id: reference, immutable, owner: Some(owner) };
    if !(settled && machines(accounts, machine).await?.is_adopted(native).await?) {
        change(accounts, machine, native, OperationAction::Adopt, run).await?;
    }
    Ok(native)
}

async fn change(accounts: &Accounts, machine: &Machine, target: MachineIdentity<'_>, action: OperationAction, run: &Provisioning<Shared<'_, '_, Deployed>>) -> Result<bool, DeploymentError> {
    let machines = machines(accounts, machine).await?;
    let server = Reconciler::new(
        Repetition::Conditional,
        async |_| {
            if action == OperationAction::Adopt && !machines.is_adopted(target).await? {
                return Ok(None);
            }
            let current = read_machine(&machines, &machine.capacity, target.id).await?;
            identity(machine, Some(target.immutable), &current.id)?;
            Ok(Some(Observation::new(target.id, current.id.clone(), target.owner, current.is_running(), current)))
        },
        |found, _| {
            found.is_some_and(|found| match action {
                OperationAction::PowerOff => found.observed.is_stopped(),
                OperationAction::PowerOn => found.observed.is_running(),
                OperationAction::Resize => machines.matches_size(&found.observed),
                _ => true,
            })
        },
        async |_, Attempt { request, .. }| {
            Ok::<_, DeploymentError>(match action {
                OperationAction::PowerOff => machines.update(target, Change::Power(false), request).await,
                OperationAction::PowerOn => machines.update(target, Change::Power(true), request).await,
                OperationAction::Resize => machines.update(target, Change::Resize, request).await,
                _ => machines.adopt(target).await,
            }?)
        },
        async |operation| machines.status(operation).await,
    );
    let key = Key { address: OperationTarget::Machine(machine.id.clone()), action: action.into() };
    Ok(server.converge(run, key, Value::Null.into()).await?.1.is_ready())
}

async fn existing(
    rollout: &crate::machines::Rollout<'_>,
    connections: &Connections<'_>,
    machine: &Machine,
    (reference, policy, expected): (&str, ExistingPolicy, &machines::Machine),
    cached: Option<zirbana_ssh::Client>,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
) -> Result<zirbana_ssh::Client, DeploymentError> {
    let (name, accounts) = (machine.id.name(), connections.accounts);
    let held = claim.state().contents.servers.get(name);
    verify_scope(&machine.capacity, held)?;
    verify_reference(machine, held, reference)?;
    let prior = held.and_then(record_identity).unwrap_or(&expected.id);
    let machines = machines(accounts, machine).await?;
    let read = async |native: &str| {
        let current = read_machine(&machines, &machine.capacity, reference).await?;
        identity(machine, Some(native), &current.id)?;
        Ok::<_, DeploymentError>(current)
    };
    let observed = read(prior).await?;
    let addresses = |instance: &machines::Machine| [instance.public.iter().copied().collect::<BTreeSet<_>>(), instance.private.iter().copied().collect()];
    let unchanged = observed.size == expected.size
        && observed.hardware.vcpus == expected.hardware.vcpus
        && observed.hardware.memory_bytes == expected.hardware.memory_bytes
        && observed.power == expected.power
        && addresses(&observed) == addresses(expected);
    unchanged.then_some(()).ok_or_else(|| unsupported(machine, "provider size, power or addresses changed after planning"))?;
    let immutable = observed.id.as_str();
    let may_resize = policy == ExistingPolicy::Resize && !machines.matches_size(&observed);
    (!may_resize || !is_ordered(&machine.capacity)).then_some(()).ok_or_else(|| unsupported(machine, "this provider needs a separate resize or billing request"))?;
    let owning = match policy {
        ExistingPolicy::Adopt | ExistingPolicy::Resize => Some(adopt_existing(machine, accounts, (reference, immutable), &provisioning(claim, revision, Some(rollout.deadline))).await?),
        ExistingPolicy::Observe => {
            let scope = provider_scope(&machine.capacity)?;
            let request = held.map_or_else(|| reference.to_owned(), |entry| entry.request.clone());
            let operation = held.and_then(|allocation| allocation.operation.clone());
            claim
                .update(|state| {
                    state.contents.servers.insert(
                        name.clone(),
                        Allocation { request, launch: None, dispatch: None, id: Some(reference.to_owned()), immutable_id: Some(immutable.to_owned()), scope, operation, receipt: None },
                    );
                    Ok::<_, StateFailure>(())
                })
                .await?;
            None
        }
    };
    let current = match (policy, owning, may_resize, observed.is_running()) {
        (ExistingPolicy::Resize, Some(target), true, _) | (ExistingPolicy::Resize, Some(target), false, false) => {
            let run = provisioning(claim, revision, Some(rollout.deadline));
            let resizing: &[_] = if may_resize { &[OperationAction::PowerOff, OperationAction::Resize] } else { &[] };
            for action in resizing.iter().copied().chain([OperationAction::PowerOn]) {
                change(accounts, machine, target, action, &run).await?;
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
    instance: &machines::Machine,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
) -> Result<Option<machines::Machine>, DeploymentError> {
    let changed = crate::storage::reconcile_machine(rollout.environment, machine, instance, accounts, claim, (revision, rollout.deadline)).await?;
    if !changed {
        return Ok(None);
    }
    let reference = claim.state().contents.servers.get(machine.id.name()).and_then(|record| record.id.as_deref()).ok_or_else(|| unsupported(machine, "the asset target has no provider reference"))?;
    let current = located(accounts, &machine.capacity, reference).await?;
    identity(machine, Some(&instance.id), &current.id)?;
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
                    identity(machine, record_identity(held), &observed.id)?;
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
                    let planned = plan.server(name).map(|instance| instance.id.as_str());
                    let recorded = record_identity(held).map(str::to_owned).or_else(|| found.as_ref()?.immutable.clone());
                    recorded.map(|native| identity(machine, planned, &native)).transpose()?;
                    let boot = request.submit(&connections, claim, attachments.get(name), found.map_or(Creation::Retry, Creation::Found)).await?;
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
        let found = request.recover(accounts, claim.state(), held).await?.ok_or_else(|| unsupported(machine, "the provider holds no machine for its request. The next `apply` decides it"))?;
        let boot = request.submit(connections, claim, None, Creation::Found(found)).await?;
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
        identity(machine, held.and_then(record_identity), &instance.id)?;
        let allocated = held.and_then(|held| claim.state().journal().get(held.operation.as_ref()?)).filter(|held| held.outcome() == Some(&OperationOutcome::Applied));
        let owner = if operation.action == OperationAction::Adopt { Some(entry.request()) } else { allocated.map(Operation::request) };
        if owner.is_some() {
            let run = &provisioning(claim, operation.revision, None);
            change(accounts, machine, MachineIdentity { id, immutable: &instance.id, owner }, operation.action, run).await?;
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

async fn remember(claim: &mut Claim<'_, Deployed>, machine: &Machine, receipt: &Receipt, observed: Option<&machines::Machine>) -> Result<(), DeploymentError> {
    claim
        .update(|state| {
            let record = state.contents.servers.get_mut(machine.id.name()).ok_or_else(|| unsupported(machine, "the provider response has no recorded allocation"))?;
            let immutable = receipt.immutable.as_deref();
            let native = match observed {
                Some(instance) => {
                    identity(machine, immutable, &instance.id)?;
                    Some(instance.id.as_str())
                }
                None => immutable,
            };
            if let Some(native) = native {
                identity(machine, record_identity(record), native)?;
                record.immutable_id = Some(native.to_owned());
            }
            if let Some(id) = &receipt.id {
                identity(machine, record.id.as_deref(), id)?;
                record.id = Some(id.clone());
            }
            record.receipt = Some(receipt.clone());
            Ok(())
        })
        .await
}

async fn wait_for<T>(machine: &Machine, subject: impl core::fmt::Display, deadline: Instant, read: impl AsyncFn() -> Result<Option<T>, DeploymentError>) -> Result<T, DeploymentError> {
    let attempt = async || read().await?.ok_or(BootError::Pending);
    let retry = attempt.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| matches!(error, BootError::Pending));
    timeout_at(deadline, retry).await.map_err(|error| unsupported(machine, format!("{subject} {error}")))?.map_err(|error| match error {
        BootError::Rejected(source) => source,
        BootError::Pending => unsupported(machine, BootError::Pending.to_string()),
    })
}

async fn first_login(connections: &Connections<'_>, machine: &Machine, instance: &machines::Machine, state: &Snapshot<Deployed>, deadline: Instant) -> Result<zirbana_ssh::Client, DeploymentError> {
    let policy = machine.server_connection().ok_or_else(|| unsupported(machine, "the provider server has no SSH connection policy"))?;
    let reference = state.contents.servers.get(machine.id.name()).and_then(|held| held.id.as_deref()).ok_or_else(|| unsupported(machine, "the provider did not return an instance reference"))?;
    let machines = connections.accounts.machines(&machine.capacity, None).await?;
    let addressed = wait_for(machine, "server SSH address", deadline, async || {
        let current = read_machine(&machines, &machine.capacity, reference).await?;
        identity(machine, Some(&instance.id), &current.id)?;
        Ok(address(&policy, &current).map(|_| current))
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
