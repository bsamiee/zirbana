use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use jiff::Timestamp;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;
use zirbana::machine::{Capacity, ExistingPolicy, Machine, Server};
use zirbana::names::Name;
use zirbana_accounts::Progress;
use zirbana_compute::Submitted;
use zirbana_compute::machines::{self, Change, CreateRequest, Creation, Launch, MachineIdentity, Machines, NetworkAttachment};
use zirbana_docker::Project;
use zirbana_machine::cloud_init::{CloudInit, wait};
use zirbana_ssh::SshError;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::errors::StateFailure;
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use crate::DeploymentError;
use crate::accounts::compute::launch;
use crate::accounts::{AccountError, Accounts};
use crate::inventory::Provision;
use crate::machines::connections::{Connections, address, enrolled, login_key};
use crate::record::{Allocation, Deployed};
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
    launch: Launch,
    label: String,
}

impl<'declaration> Request<'declaration> {
    fn of(project: &Project, machine: &'declaration Machine) -> Result<Self, DeploymentError> {
        let missing = || unsupported(machine, "there is no server creation request");
        let settings = machine.provisioning().ok_or_else(missing)?;
        Ok(Self { machine, settings, launch: launch(settings).ok_or_else(missing)?, label: format!("{}.{project}", machine.id.name()) })
    }

    fn fingerprint(&self) -> Result<String, DeploymentError> {
        let encoded = serde_json::to_vec(&(&self.machine.capacity, self.settings))?;
        Ok(hex::encode(Hash::hash(&encoded)))
    }

    const fn creation<'request>(&'request self, owner: Uuid, attachment: Option<&'request NetworkAttachment>) -> CreateRequest<'request> {
        CreateRequest { name: self.label.as_str(), owner, launch: &self.launch, network: attachment }
    }

    async fn recover(&self, accounts: &Accounts, state: &Snapshot<Deployed>, held: &Allocation, attachment: Option<&NetworkAttachment>) -> Result<Option<Creation>, DeploymentError> {
        verify_scope(&self.machine.capacity, Some(held))?;
        (held.request == self.fingerprint()?).ok_or_else(|| unsupported(self.machine, "the recorded server has different creation settings"))?;
        let operation = state.journal().require(creation(self.machine, held)?)?;
        let recorded: Option<Creation> = native_receipt(Some(operation))?;
        let recovered = accounts.machines(&self.machine.capacity).await?.recover(&self.creation(operation.request(), attachment), recorded.as_ref()).await?;
        let found = recovered.as_ref().and_then(Creation::id);
        (held.id.as_ref().zip(found.as_deref()).is_none_or(|(held, found)| held == found))
            .then_some(recovered)
            .ok_or_else(|| unsupported(self.machine, "the provider returned a different allocation identity"))
    }

    async fn submit(
        self,
        connections: &Connections<'_>,
        claim: &mut Claim<'_, Deployed>,
        attachment: Option<&'declaration NetworkAttachment>,
        found: Option<Creation>,
    ) -> Result<Boot<'declaration>, DeploymentError> {
        let machine = self.machine;
        let held = claim.state().contents.servers.get(machine.id.name()).ok_or_else(|| unsupported(machine, "there is no pending allocation to recover"))?;
        let (operation, expected) = (creation(machine, held)?.clone(), record_identity(held).map(str::to_owned));
        let attempt = claim.state().journal().require(&operation)?.request();
        let machines = connections.accounts.machines(&machine.capacity).await?;
        let public = login_key(&connections.login(machine).await?).to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
        claim.require_current().await?;
        let request = self.creation(attempt, attachment);
        let receipt = match (found, &machines) {
            (Some(Creation::Hostinger(order)), Machines::Hostinger(machines)) => Creation::Hostinger(machines.finish_setup(&request, &public, &order).await?.unwrap_or(order)),
            (Some(receipt), _) => receipt,
            (None, machines) => match machines.create(&request, &public).await {
                Ok(receipt) => receipt,
                Err(error) if error.rejected() => {
                    let settled = claim.update(|state| {
                        state.contents.servers.remove(machine.id.name());
                        state.journal_mut().finish(&operation, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now())
                    });
                    settled.await?;
                    return Err(error.into());
                }
                Err(error) => return Err(error.into()),
            },
        };
        remember(claim, machine, &receipt, None).await?;
        pending_payment(machine, attempt, &receipt)?;
        Ok(Boot { request: self, attachment, attempt, receipt: Mutex::new(receipt), expected })
    }
}

struct Boot<'declaration> {
    request: Request<'declaration>,
    attachment: Option<&'declaration NetworkAttachment>,
    attempt: Uuid,
    receipt: Mutex<Creation>,
    expected: Option<String>,
}

impl Boot<'_> {
    fn receipt(&self) -> Creation { self.receipt.lock().unwrap_or_else(PoisonError::into_inner).clone() }

    async fn boot(&self, accounts: &Accounts, deadline: Instant) -> Result<machines::Machine, DeploymentError> {
        let machine = self.request.machine;
        let machines = accounts.machines(&machine.capacity).await?;
        let request = self.request.creation(self.attempt, self.attachment);
        wait_for(machine, "running instance", deadline, async || {
            let Some(receipt) = machines.recover(&request, Some(&self.receipt())).await? else { return Ok(None) };
            self.receipt.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&receipt);
            pending_payment(machine, self.attempt, &receipt)?;
            let instance = machines.created(&receipt).await?.filter(machines::Machine::is_running);
            instance.as_ref().map(|instance| identity(machine, self.expected.as_deref(), &instance.id)).transpose()?;
            Ok(instance)
        })
        .await
    }

    async fn settled(&self, claim: &mut Claim<'_, Deployed>, booted: Result<machines::Machine, DeploymentError>) -> Result<machines::Machine, DeploymentError> {
        let saved = remember(claim, self.request.machine, &self.receipt(), booted.as_ref().ok()).await;
        DeploymentError::cleaned(booted, saved)
    }
}

fn creation<'held>(machine: &Machine, held: &'held Allocation) -> Result<&'held OperationId, DeploymentError> {
    held.operation.as_ref().ok_or_else(|| unsupported(machine, "the recorded server names no creation"))
}

fn pending_payment(machine: &Machine, attempt: Uuid, receipt: &Creation) -> Result<(), DeploymentError> {
    match receipt {
        Creation::Hostinger(purchase) if purchase.pending_payment && !purchase.setup_started => {
            let order = purchase.order.as_ref().and_then(|order| order.id).map_or_else(|| attempt.to_string(), |id| id.to_string());
            Err(unsupported(machine, format!("Hostinger order {order} is awaiting payment or VPS assignment. Run apply or state repair again after activation")))
        }
        _ => Ok(()),
    }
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
            let machines = accounts.machines(&machine.capacity).await?;
            let instance = located(accounts, &machine.capacity, id).await?;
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
            Request::of(connections.project, machine)?;
            Ok(Access { instance: None, connection: Ok(None), provision: Some(Provision::Allocate) })
        }
        (_, Some(_), Some(held)) => {
            let receipt = Request::of(connections.project, machine)?.recover(accounts, state, held, None).await?;
            let instance = match &receipt {
                Some(receipt) => accounts.machines(&machine.capacity).await?.created(receipt).await?,
                None => None,
            };
            instance.as_ref().map(|instance| identity(machine, record_identity(held), &instance.id)).transpose()?;
            let created = held.operation.as_ref().and_then(|id| state.journal().get(id)).and_then(Operation::outcome) == Some(&OperationOutcome::Applied);
            let (connection, provision) = match &instance {
                Some(instance) if created => (connections.open_instance(machine, instance, state).await.map(Some), None),
                _ => (Ok(None), Some(Provision::Initialize)),
            };
            Ok(Access { instance, connection, provision })
        }
        (_, None, _) => Err(unsupported(machine, "choose a provider instance or an explicit creation request")),
    }
}

pub(crate) async fn located(accounts: &Accounts, capacity: &Capacity, id: &str) -> Result<machines::Machine, DeploymentError> {
    accounts.machines(capacity).await?.read(id).await?.ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "the recorded machine" }.into())
}

async fn progress(machines: &Machines, submitted: Option<&Submitted>) -> Result<Progress, DeploymentError> {
    match submitted.map(|submitted| &submitted.operation) {
        Some(Some(operation)) => Ok(machines.status(operation).await?),
        Some(None) => Ok(Progress::Finished),
        None => Ok(Progress::Expired),
    }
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
        request == reference || id.as_deref().or(immutable_id.as_deref()).is_none_or(|held| held == reference) || immutable_id.as_deref() == Some(reference)
    });
    allowed.then_some(()).ok_or_else(|| unsupported(machine, "the recorded server has a different provider reference"))
}

fn verify_scope(capacity: &Capacity, held: Option<&Allocation>) -> Result<(), DeploymentError> {
    let observed = provider_scope(capacity)?;
    let matches = held.and_then(|allocation| allocation.scope.as_ref()).is_none_or(|prior| observed.as_ref() == Some(prior));
    matches.then_some(()).ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "the account or location of the recorded server" }.into())
}

fn native_receipt<T: serde::de::DeserializeOwned>(operation: Option<&Operation>) -> Result<Option<T>, serde_path_to_error::Error<serde_json::Error>> {
    operation
        .into_iter()
        .flat_map(Operation::receipts)
        .rev()
        .find_map(|receipt| match receipt {
            NativeReceipt::ProviderAllocation { receipt, .. } => Some(serde_path_to_error::deserialize(receipt)),
            _ => None,
        })
        .transpose()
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
    adopt_existing(machine, revision, accounts, id, &current.id, claim, deadline).await?;
    record_host(claim, machine.id.name(), trusted.clone()).await?;
    Ok(trusted)
}

async fn adopt_existing<'native>(
    machine: &Machine,
    revision: Revision,
    accounts: &Accounts,
    reference: &'native str,
    immutable: &'native str,
    claim: &mut Claim<'_, Deployed>,
    deadline: Instant,
) -> Result<MachineIdentity<'native>, DeploymentError> {
    let name = machine.id.name();
    let held = claim.state().contents.servers.get(name);
    verify_scope(&machine.capacity, held)?;
    identity(machine, held.and_then(record_identity), immutable)?;
    let unidentified = held.is_some_and(|allocation| allocation.id.is_none());
    let recorded = held.and_then(|allocation| allocation.operation.clone());
    let ordered = recorded.clone().filter(|operation| unidentified && operation.action == OperationAction::Create);
    let prior = recorded.filter(|operation| match operation.action {
        OperationAction::Adopt => operation.revision == revision || !matches!(claim.state().journal().get(operation).and_then(Operation::outcome), Some(OperationOutcome::Rejected { .. })),
        _ => !unidentified,
    });
    let operation = prior.unwrap_or_else(|| OperationId { revision, target: OperationTarget::Machine(machine.id.clone()), action: OperationAction::Adopt });
    let request = held.map_or_else(|| reference.to_owned(), |entry| entry.request.clone());
    match operation.action {
        OperationAction::Adopt => {
            let allocation =
                Allocation { request, scope: provider_scope(&machine.capacity)?, id: Some(reference.to_owned()), immutable_id: Some(immutable.to_owned()), operation: Some(operation.clone()) };
            let owner = claim
                .update(|state| {
                    state.contents.servers.insert(name.clone(), allocation);
                    let (journal, now) = (state.journal_mut(), Timestamp::now());
                    let reason = || OperationOutcome::Rejected { reason: format!("the definition names {reference} as this machine") };
                    ordered
                        .iter()
                        .filter(|order| journal.get(order).is_some_and(|order| order.outcome().is_none()))
                        .cloned()
                        .collect::<Vec<_>>()
                        .iter()
                        .try_for_each(|order| journal.finish(order, reason(), now))?;
                    journal.intend(&operation, now, Some(machine.id.clone()))
                })
                .await?;
            let target = MachineIdentity { id: reference, immutable, owner: Some(owner) };
            lifecycle(accounts, machine, target, (&operation, claim), deadline, None, async || Ok(accounts.machines(&machine.capacity).await?.is_adopted(target).await?)).await?;
            Ok(target)
        }
        _ => {
            let created = claim
                .state()
                .journal()
                .get(&operation)
                .filter(|entry| entry.outcome() == Some(&OperationOutcome::Applied))
                .ok_or_else(|| unsupported(machine, "the recorded provider allocation has not finished"))?;
            Ok(MachineIdentity { id: reference, immutable, owner: Some(created.request()) })
        }
    }
}

async fn existing(
    work: &crate::machines::Work<'_>,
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
    let machines = accounts.machines(&machine.capacity).await?;
    let read = async |native: &str| {
        let current = located(accounts, &machine.capacity, reference).await?;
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
    (!may_resize || !matches!(machine.capacity, Capacity::Ssh(_) | Capacity::Hostinger(_)))
        .then_some(())
        .ok_or_else(|| unsupported(machine, "this provider needs a separate resize or billing request"))?;
    let owning = match policy {
        ExistingPolicy::Adopt | ExistingPolicy::Resize => Some(adopt_existing(machine, revision, accounts, reference, immutable, claim, work.deadline).await?),
        ExistingPolicy::Observe => {
            let scope = provider_scope(&machine.capacity)?;
            let request = held.map_or_else(|| reference.to_owned(), |entry| entry.request.clone());
            let operation = held.and_then(|allocation| allocation.operation.clone());
            claim
                .update(|state| {
                    state.contents.servers.insert(name.clone(), Allocation { request, scope, id: Some(reference.to_owned()), immutable_id: Some(immutable.to_owned()), operation });
                    Ok::<_, StateFailure>(())
                })
                .await?;
            None
        }
    };
    let current = match (policy, owning, may_resize, observed.is_running()) {
        (ExistingPolicy::Resize, Some(target), true, _) | (ExistingPolicy::Resize, Some(target), false, false) => {
            let at = |action| OperationId { revision, target: OperationTarget::Machine(machine.id.clone()), action };
            if may_resize {
                let stopped = &at(OperationAction::PowerOff);
                lifecycle(accounts, machine, target, (stopped, claim), work.deadline, Some(Change::Power(false)), async || Ok(machines.can_resize(&read(immutable).await?))).await?;
                let resize = &at(OperationAction::Resize);
                lifecycle(accounts, machine, target, (resize, claim), work.deadline, Some(Change::Resize), async || Ok(machines.matches_size(&read(immutable).await?))).await?;
            }
            let started = &at(OperationAction::PowerOn);
            lifecycle(accounts, machine, target, (started, claim), work.deadline, Some(Change::Power(true)), async || Ok(read(immutable).await?.is_running())).await?;
            Some(read(immutable).await?)
        }
        _ => None,
    };
    let current = assets(work, accounts, machine, current.as_ref().unwrap_or(&observed), revision, claim).await?.or(current);
    let connection = match (current, cached) {
        (None, Some(connection)) => connection,
        (current, _) => connections.open_instance(machine, current.as_ref().unwrap_or(&observed), claim.state()).await?,
    };
    record_host(claim, name, enrolled(machine, claim.state(), &connection)?).await?;
    Ok(connection)
}

async fn assets(
    work: &crate::machines::Work<'_>,
    accounts: &Accounts,
    machine: &Machine,
    instance: &machines::Machine,
    revision: Revision,
    claim: &mut Claim<'_, Deployed>,
) -> Result<Option<machines::Machine>, DeploymentError> {
    let changed = crate::storage::reconcile_machine(work.environment, machine, instance, accounts, claim, (revision, work.deadline)).await?;
    if !changed {
        return Ok(None);
    }
    let reference = claim.state().contents.servers.get(machine.id.name()).and_then(|record| record.id.as_deref()).ok_or_else(|| unsupported(machine, "the asset target has no provider reference"))?;
    let current = located(accounts, &machine.capacity, reference).await?;
    identity(machine, Some(&instance.id), &current.id)?;
    Ok(Some(current))
}

async fn lifecycle(
    accounts: &Accounts,
    machine: &Machine,
    target: MachineIdentity<'_>,
    (operation, claim): (&OperationId, &mut Claim<'_, Deployed>),
    deadline: Instant,
    change: Option<Change>,
    reached: impl AsyncFn() -> Result<bool, DeploymentError>,
) -> Result<(), DeploymentError> {
    let prior = claim.state().journal().get(operation);
    match prior.and_then(Operation::outcome) {
        Some(OperationOutcome::Rejected { reason }) => return Err(unsupported(machine, reason.clone())),
        Some(OperationOutcome::Applied) => return Ok(()),
        None => {}
    }
    let recorded: Option<Submitted> = native_receipt(prior)?;
    let machines = accounts.machines(&machine.capacity).await?;
    let request = claim.intend(operation, Timestamp::now(), Some(machine.id.clone())).await?;
    let native = match recorded {
        None if !reached().await? => {
            claim.require_current().await?;
            let dispatched = match change {
                None => machines.adopt(target, request).await,
                Some(change) => machines.update(target, change, request).await,
            };
            let receipt = match dispatched {
                Ok(receipt) => receipt,
                Err(error) if error.rejected() => {
                    claim.finish(operation, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now()).await?;
                    return Err(error.into());
                }
                Err(error) => return Err(error.into()),
            };
            claim.receive(operation, NativeReceipt::ProviderAllocation { identity: target.immutable.to_owned(), receipt: serde_json::to_value(&receipt)? }).await?;
            Some(receipt)
        }
        receipt => receipt,
    };
    wait_for(machine, operation, deadline, async || {
        let completion = progress(&machines, native.as_ref()).await?;
        match completion {
            Progress::Pending => Ok(None),
            Progress::Finished | Progress::Expired => Ok(reached().await?.then_some(())),
        }
    })
    .await?;
    Ok(claim.complete(operation, NativeReceipt::Machine { identity: target.immutable.to_owned() }, Timestamp::now()).await?)
}

// --- [ALLOCATION] ----------------------------------------------------------------------

pub(super) async fn provision(
    work: &crate::machines::Work<'_>,
    plan: &Plan,
    attachments: &BTreeMap<Name, NetworkAttachment>,
    machines: &mut BTreeMap<Name, zirbana_ssh::Client>,
    claim: &mut Claim<'_, Deployed>,
) -> Result<Vec<(Name, DeploymentError)>, DeploymentError> {
    let accounts = Accounts::new(work.secrets, work.native);
    let connections = Connections::new(work.project, work.environment, &accounts, work.secrets);
    let revision = claim.state().pending().map(|pending| pending.revision).ok_or_else(|| unsupported_environment(work, "machine allocation requires a recorded release identity"))?;
    let mut failures = Vec::new();
    let mut launches = Vec::new();
    for machine in &work.environment.machines {
        let name = machine.id.name();
        let observed = || plan.server(name).ok_or_else(|| unsupported(machine, "the provider instance was not resolved"));
        let result = async {
            let held = claim.state().contents.servers.get(name);
            match (&machine.server, held, machines.get(name)) {
                (None, Some(_), _) => Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")),
                (Some(Server::Existing { id, policy, .. }), _, _) => {
                    let connection = Box::pin(existing(work, &connections, machine, (id, *policy, observed()?), machines.remove(name), revision, claim)).await?;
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
                    let ready = match assets(work, &accounts, machine, observed, revision, claim).await? {
                        Some(instance) => connections.open_instance(machine, &instance, claim.state()).await?,
                        None => ssh.clone(),
                    };
                    record_host(claim, name, enrolled(machine, claim.state(), &ready)?).await?;
                    machines.insert(name.clone(), ready);
                    Ok(None)
                }
                (None, _, None) => Err(unsupported(machine, "the SSH connection was not resolved")),
                (Some(_), Some(held), None) => {
                    let request = Request::of(work.project, machine)?;
                    let found = request.recover(&accounts, claim.state(), held, attachments.get(name)).await?;
                    if found.is_none() && matches!(machine.capacity, Capacity::Hostinger(_)) {
                        let attempt = claim.state().journal().require(creation(machine, held)?)?.request();
                        return Err(unsupported(
                            machine,
                            format!("Hostinger repeats no order, and none of its machines carries request {attempt}. If the order was billed, name its VPS with `existing`"),
                        ));
                    }
                    let planned = plan.server(name).map(|instance| instance.id.as_str());
                    let recorded = record_identity(held).map(str::to_owned).or_else(|| found.as_ref()?.immutable_id().map(Cow::into_owned));
                    recorded.map(|native| identity(machine, planned, &native)).transpose()?;
                    let boot = request.submit(&connections, claim, attachments.get(name), found).await?;
                    Ok(Some(Boot { expected: boot.expected.or_else(|| planned.map(str::to_owned)), ..boot }))
                }
                (Some(_), None, _) => {
                    let operation = OperationId { revision, target: OperationTarget::Machine(machine.id.clone()), action: OperationAction::Create };
                    if let Some(settled) = claim.state().journal().get(&operation).and_then(Operation::outcome) {
                        let reason = match settled {
                            OperationOutcome::Rejected { reason } => reason.as_str(),
                            OperationOutcome::Applied => "the recorded server creation already completed without a stored allocation",
                        };
                        return Err(unsupported(machine, reason));
                    }
                    let request = Request::of(work.project, machine)?;
                    connections.login(machine).await?;
                    let allocation = Allocation { request: request.fingerprint()?, scope: provider_scope(&machine.capacity)?, id: None, immutable_id: None, operation: Some(operation.clone()) };
                    claim
                        .update(|state| {
                            state.contents.servers.insert(name.clone(), allocation);
                            state.journal_mut().intend(&operation, Timestamp::now(), Some(machine.id.clone()))
                        })
                        .await?;
                    request.submit(&connections, claim, attachments.get(name), None).await.map(Some)
                }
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
            let booted = launch.boot(&accounts, work.deadline).await;
            (launch, booted)
        })
        .buffer_unordered(work.bound.get());
    let mut boots = core::pin::pin!(boots);
    let mut started = Vec::new();
    while let Some((launch, booted)) = boots.next().await {
        let machine = launch.request.machine;
        let ready = async {
            let instance = launch.settled(claim, booted).await?;
            Ok(assets(work, &accounts, machine, &instance, revision, claim).await?.unwrap_or(instance))
        };
        match ready.await {
            Ok(instance) => started.push((machine, instance)),
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((machine.id.name().clone(), error)),
        }
    }
    let logins = stream::iter(&started).map(async |(machine, instance)| (machine, first_login(&connections, machine, instance, claim.state(), work.deadline).await)).buffer_unordered(work.bound.get());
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
        let request = Request::of(connections.project, machine)?;
        let found = request.recover(accounts, claim.state(), held, None).await?.ok_or_else(|| unsupported(machine, "the provider holds no machine for its request. The next `apply` decides it"))?;
        let boot = request.submit(connections, claim, None, Some(found)).await?;
        let booted = boot.boot(accounts, deadline).await;
        let instance = boot.settled(claim, booted).await?;
        let connection = first_login(connections, machine, &instance, claim.state(), deadline).await?;
        record_host(claim, name, enrolled(machine, claim.state(), &connection)?).await?;
        let ready = initialized(machine, connection, claim, deadline).await?;
        return Ok(Access { instance: Some(instance), connection: Ok(Some(ready)), provision: None });
    }
    let Access { instance, connection, provision } = observe(connections, machine, claim.state()).await?;
    let target = OperationTarget::Machine(machine.id.clone());
    let unresolved = claim
        .state()
        .journal()
        .unsettled()
        .filter(|(id, _)| id.target == target && matches!(id.action, OperationAction::Adopt | OperationAction::PowerOff | OperationAction::PowerOn | OperationAction::Resize))
        .max_by_key(|(id, entry)| (entry.at(), id.revision));
    if let (Some(Server::Existing { id, .. }), Some(instance), Some((operation, entry))) = (&machine.server, instance.as_ref(), unresolved) {
        let held = claim.state().contents.servers.get(name);
        identity(machine, held.and_then(record_identity), &instance.id)?;
        let native: Option<Submitted> = match entry.receipts().last() {
            Some(NativeReceipt::ProviderAllocation { identity, .. } | NativeReceipt::Machine { identity }) if *identity == instance.id => native_receipt(Some(entry))?,
            Some(NativeReceipt::ProviderAllocation { .. } | NativeReceipt::Machine { .. }) => return Err(unsupported(machine, "the live instance differs from the pending provider receipt")),
            Some(_) => return Err(unsupported(machine, "the pending operation carries an unsupported receipt")),
            None => None,
        };
        let machines = accounts.machines(&machine.capacity).await?;
        let postcondition = match operation.action {
            OperationAction::Adopt => true,
            OperationAction::PowerOff => machines.can_resize(instance),
            OperationAction::PowerOn => instance.is_running(),
            OperationAction::Resize => machines.matches_size(instance),
            _ => false,
        };
        let allocation = match operation.action {
            OperationAction::Adopt => Some(entry.request()),
            _ => held.and_then(|held| claim.state().journal().get(held.operation.as_ref()?)).filter(|held| held.outcome() == Some(&OperationOutcome::Applied)).map(Operation::request),
        };
        let status = progress(&machines, native.as_ref()).await?;
        let owned = match (status, allocation, postcondition) {
            (Progress::Finished | Progress::Expired, Some(allocation), true) => machines.is_adopted(MachineIdentity { id, immutable: &instance.id, owner: Some(allocation) }).await?,
            _ => false,
        };
        if owned {
            let operation = operation.clone();
            claim.complete(&operation, NativeReceipt::Machine { identity: instance.id.clone() }, Timestamp::now()).await?;
        }
    }
    if let Ok(Some(connected)) = &connection
        && !claim.state().contents.hosts.contains_key(name)
    {
        record_host(claim, name, enrolled(machine, claim.state(), connected)?).await?;
    }
    Ok(Access { instance, connection, provision })
}

fn unsupported_environment(work: &crate::machines::Work<'_>, reason: &str) -> DeploymentError { DeploymentError::Unsupported { target: work.environment.id.name().clone(), reason: reason.to_owned() } }

async fn record_host(claim: &mut Claim<'_, Deployed>, name: &Name, host_key: String) -> Result<(), StateFailure> {
    claim
        .update(|state| {
            state.contents.hosts.insert(name.clone(), host_key);
            Ok(())
        })
        .await
}

async fn remember(claim: &mut Claim<'_, Deployed>, machine: &Machine, receipt: &Creation, observed: Option<&machines::Machine>) -> Result<(), DeploymentError> {
    claim
        .update(|state| {
            let record = state.contents.servers.get_mut(machine.id.name()).ok_or_else(|| unsupported(machine, "the provider response has no recorded allocation"))?;
            let immutable = receipt.immutable_id();
            let native = match observed {
                Some(instance) => {
                    identity(machine, immutable.as_deref(), &instance.id)?;
                    Some(instance.id.as_str())
                }
                None => immutable.as_deref(),
            };
            if let Some(native) = native {
                identity(machine, record_identity(record), native)?;
                record.immutable_id = Some(native.to_owned());
            }
            if let Some(id) = receipt.id() {
                identity(machine, record.id.as_deref(), &id)?;
                record.id = Some(id.into_owned());
            }
            if let Some(operation) = record.operation.clone() {
                let owner = state.journal().require(&operation)?.request();
                let evidence = NativeReceipt::ProviderAllocation { identity: owner.to_string(), receipt: serde_json::to_value(receipt)? };
                state.journal_mut().receive(&operation, evidence)?;
            }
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
    let addressed = wait_for(machine, "server SSH address", deadline, async || {
        let current = located(connections.accounts, &machine.capacity, reference).await?;
        identity(machine, Some(&instance.id), &current.id)?;
        Ok(address(&policy, &current).map(|_| current))
    })
    .await?;
    let refused = |error: &DeploymentError| matches!(error, DeploymentError::Ssh(error) if error.is_retryable() || matches!(error, SshError::Login { partial: false, .. }));
    let open = || connections.open_instance(machine, &addressed, state);
    let login = open.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(refused);
    timeout_at(deadline, login).await.map_err(|error| unsupported(machine, format!("SSH after first boot {error}")))?
}

pub(super) async fn initialized(machine: &Machine, connection: zirbana_ssh::Client, claim: &mut Claim<'_, Deployed>, deadline: Instant) -> Result<zirbana_ssh::Client, DeploymentError> {
    let created = claim.state().contents.servers.get(machine.id.name()).filter(|_| machine.provisioning().is_some()).and_then(|held| held.operation.clone());
    let Some(operation) = created else { return Ok(connection) };
    match claim.state().journal().require(&operation)?.outcome() {
        Some(OperationOutcome::Applied) => Ok(connection),
        Some(OperationOutcome::Rejected { reason }) => Err(unsupported(machine, reason.clone())),
        None => {
            let mut host = zirbana_machine::Machine::from(connection);
            let status = wait(&mut host, deadline.saturating_duration_since(Instant::now())).await?;
            if let CloudInit::Degraded { detail } = status {
                tracing::warn!(machine = %machine.id, %detail, "cloud-init completed with warnings");
            }
            claim.finish(&operation, OperationOutcome::Applied, Timestamp::now()).await?;
            Ok(host.into_client().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected))?)
        }
    }
}
