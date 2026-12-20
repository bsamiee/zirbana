use core::net::IpAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use jiff::Timestamp;
use russh::keys::PublicKey;
use secrecy::SecretString;
use tokio::time::{Instant, timeout_at};
use zirbana_docker::project::Project;
use zirbana_document::application::machine_key;
use zirbana_document::machine::{Capacity, ExistingPolicy, Machine, Server, ServerConnection, Ssh};
use zirbana_document::names::Name;
use zirbana_ssh::error::Unended;
use zirbana_ssh::exec::Privilege;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::error::SshError;
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{Allocation, EnvironmentLock, EnvironmentState};
use zirbana_state::error::StateError;
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::compute::lifecycle::{Change, Completion, OwnedInstance, Receipt};
use zirbana_vendors::compute::{AllocationError, AllocationReceipt, DropletLaunch, Instance};
use zirbana_vendors::network::Attachment;

use crate::inventory::Provision;
use crate::error::DeploymentError;
use crate::report::Plan;

const FIRST_BOOT: Duration = Duration::from_mins(30);

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Access {
    pub(crate) instance: Option<Instance>,
    pub(crate) connection: Result<Option<Connection>, DeploymentError>,
    pub(crate) provision: Option<Provision>,
}

impl Access {
    pub(crate) fn connected(self, target: &Name) -> Result<Connection, DeploymentError> {
        self.connection?.ok_or_else(|| DeploymentError::Unsupported { target: target.clone(), reason: "the server is awaiting provisioning".to_owned() })
    }
}

struct Request<'declaration> {
    machine: &'declaration Machine,
    settings: &'declaration Server,
    label: String,
}

impl<'declaration> Request<'declaration> {
    fn of(project: &Project, machine: &'declaration Machine) -> Result<Self, DeploymentError> {
        let settings = machine.provisioning().ok_or_else(|| unsupported(machine, "there is no server creation request"))?;
        Ok(Self { machine, settings, label: format!("{}.{project}", machine.id.name()) })
    }

    fn fingerprint(&self) -> Result<String, DeploymentError> {
        let encoded = serde_json::to_vec(&(&self.machine.capacity, self.settings))?;
        Ok(hex::encode(Hash::hash(&encoded)))
    }

    fn provider_request<'request>(
        &'request self,
        state: &EnvironmentState,
        operation: &OperationId,
        attachment: Option<&'request Attachment>,
    ) -> Result<zirbana_vendors::compute::Allocation<'request>, DeploymentError> {
        let intent = state.journal().get(operation).ok_or_else(|| StateError::Operation { id: Box::new(operation.clone()), issue: zirbana_state::error::JournalConflict::Missing })?;
        Ok(zirbana_vendors::compute::Allocation { name: &self.label, identity: intent.request(), settings: self.settings, attachment })
    }

    async fn legacy(&self, accounts: &Accounts<'_>, allocation: Option<&Allocation>) -> Result<Option<DropletLaunch>, DeploymentError> {
        let (Capacity::Digitalocean(capacity), Server::Droplet { image, vpc, subnet, ipv6 }) = (&self.machine.capacity, self.settings) else {
            return allocation.is_none().then_some(None).ok_or_else(|| unsupported(self.machine, "the recorded allocation is missing provider ownership evidence"));
        };
        let region = capacity.region.as_deref().ok_or_else(|| unsupported(self.machine, "choose a region for the Droplet"))?;
        let tag = format!("{}:{}", zirbana_plan::folder::OWN.trim_end_matches('.'), hex::encode(Hash::hash(self.label.as_bytes())));
        let scope = accounts.scope(self.machine.capacity.credential_scope());
        let token = scope.token(zirbana_document::provider::digitalocean::CREDENTIAL, &self.machine.capacity)?;
        let registered = zirbana_vendors::compute::digitalocean::lookup(&self.label, &tag, token).await?;
        let fingerprint = hex::encode(Hash::hash(&serde_json::to_vec(&(&tag, region, &capacity.size, image, vpc, ipv6))?));
        match (allocation, registered) {
            (None, None) => Ok(None),
            (None, Some(id)) => Err(unsupported(self.machine, format!("Droplet {id} already has the previous ownership tag. Select it by ID or import its allocation to use it"))),
            (Some(held), _) if held.request != fingerprint || subnet.is_some() => Err(unsupported(self.machine, "the recorded Droplet has a different region, size, image, network or IPv6 setting")),
            (Some(_), None) => Err(unsupported(self.machine, "no Droplet with the recorded ownership tag is visible. Resolve the prior allocation before requesting another server")),
            (Some(held), Some(id)) if held.id.as_ref().is_none_or(|expected| *expected == id) => Ok(Some(DropletLaunch { id, action: held.action })),
            (Some(_), Some(id)) => Err(unsupported(self.machine, format!("the tag moved to Droplet {id}"))),
        }
    }

    async fn recover(&self, accounts: &Accounts<'_>, state: &EnvironmentState, held: &Allocation, attachment: Option<&Attachment>) -> Result<Option<AllocationReceipt>, DeploymentError> {
        match &held.operation {
            None => self.legacy(accounts, Some(held)).await.map(|legacy| legacy.map(AllocationReceipt::Digitalocean)),
            Some(operation) => {
                (held.request == self.fingerprint()?).then_some(()).ok_or_else(|| unsupported(self.machine, "the recorded server has different creation settings"))?;
                let request = self.provider_request(state, operation, attachment)?;
                let receipt = native_receipt(state.journal().get(operation))?;
                let recovered = accounts.recover(&self.machine.capacity, &request, receipt.as_ref()).await?;
                let found = recovered.as_ref().and_then(AllocationReceipt::id);
                (held.id.as_ref().zip(found.as_deref()).is_none_or(|(held, found)| held == found))
                    .then_some(recovered)
                    .ok_or_else(|| unsupported(self.machine, "the provider returned a different allocation identity"))
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum BootError {
    #[error("provider operation is still pending")]
    Pending,
    #[error(transparent)]
    Rejected(#[from] DeploymentError),
}

struct Booted {
    receipt: AllocationReceipt,
    instance: Instance,
}

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(crate) async fn observe(project: &Project, machine: &Machine, accounts: &Accounts<'_>, names: &BTreeMap<String, SecretString>, state: &EnvironmentState) -> Result<Access, DeploymentError> {
    let held = state.servers.get(machine.id.name());
    match (&machine.capacity, &machine.server, held) {
        (Capacity::Ssh(ssh), None, None) => {
            let Ssh { host, port, user } = ssh;
            let connection = async { Ok(Some(Connection::open(host.as_ref(), *port, user.as_ref(), key(names, machine)?, known(machine, state)?.as_ref()).await?)) }.await;
            Ok(Access { instance: None, connection, provision: None })
        }
        (Capacity::Ssh(_), _, _) => Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")),
        (_, Some(Server::Existing { id, policy, .. }), held) => {
            let allowed = held.is_none_or(|allocation| allocation.request == *id || allocation.id.as_deref() == Some(id) || allocation.immutable_id.as_deref() == Some(id));
            allowed.then_some(()).ok_or_else(|| unsupported(machine, "the recorded server has a different provider reference"))?;
            let instance = match policy {
                ExistingPolicy::Observe | ExistingPolicy::Adopt => accounts.instance(&machine.capacity, id).await?,
                ExistingPolicy::Resize => accounts.locate(&machine.capacity, id).await?,
            };
            verify_scope(&machine.capacity, held)?;
            identity(machine, held.and_then(record_identity), &instance.id)?;
            let managed = held.and_then(|allocation| allocation.operation.as_ref()).and_then(|operation| state.journal().get(operation)).and_then(Operation::outcome);
            let resized = *policy == ExistingPolicy::Resize && !instance.matches_size(&machine.capacity);
            let provision = match (*policy, resized, managed) {
                (ExistingPolicy::Resize, true, _) => Some(Provision::Resize),
                (ExistingPolicy::Resize | ExistingPolicy::Adopt, false, Some(OperationOutcome::Applied)) if instance.running() => None,
                (ExistingPolicy::Resize, false, Some(OperationOutcome::Applied)) => Some(Provision::Initialize),
                (ExistingPolicy::Resize | ExistingPolicy::Adopt, false, _) => Some(Provision::Adopt),
                _ => None,
            };
            let connection = match (*policy, instance.running()) {
                (ExistingPolicy::Resize, false) => Ok(None),
                _ => access(machine, &instance, names, state).await,
            };
            Ok(Access { instance: Some(instance), connection, provision })
        }
        (_, Some(_), None) => {
            Request::of(project, machine)?.legacy(accounts, None).await?;
            Ok(Access { instance: None, connection: Ok(None), provision: Some(Provision::Allocate) })
        }
        (_, Some(_), Some(held)) => {
            let request = Request::of(project, machine)?;
            let receipt = request.recover(accounts, state, held, None).await?;
            let instance = match &receipt {
                Some(receipt) => accounts.allocated(&machine.capacity, receipt).await?,
                None => None,
            };
            if let Some(instance) = &instance {
                identity(machine, record_identity(held), &instance.id)?;
            }
            let last = held.operation.as_ref().and_then(|id| state.journal().get(id)).and_then(Operation::outcome);
            let initialized = match (&held.operation, last) {
                (Some(_), Some(OperationOutcome::Applied)) => true,
                (None, _) => held.action.is_none() && state.hosts.contains_key(machine.id.name()),
                _ => false,
            };
            let (connection, provision) = match (&instance, initialized) {
                (Some(instance), true) => (access(machine, instance, names, state).await, None),
                _ => (Ok(None), Some(Provision::Initialize)),
            };
            Ok(Access { instance, connection, provision })
        }
        (_, None, _) => Err(unsupported(machine, "choose a provider instance or an explicit creation request")),
    }
}

async fn access(machine: &Machine, instance: &Instance, names: &BTreeMap<String, SecretString>, state: &EnvironmentState) -> Result<Option<Connection>, DeploymentError> {
    instance.running().then_some(()).ok_or_else(|| unsupported(machine, format!("server {} is {}", instance.id, instance.state)))?;
    let policy = machine.server_connection().ok_or_else(|| unsupported(machine, "the provider server has no SSH connection policy"))?;
    let settings = address(&policy, instance).ok_or_else(|| unsupported(machine, format!("server {} has no {} address", instance.id, if policy.private { "private" } else { "public" })))?;
    let value = key(names, machine)?;
    Ok(Some(Connection::open(&settings.to_string(), policy.port, policy.user.as_ref().as_ref(), value, known(machine, state)?.as_ref()).await?))
}

fn address(policy: &ServerConnection<'_>, instance: &Instance) -> Option<IpAddr> {
    let named = match policy.private {
        true => &instance.private,
        false => &instance.public,
    };
    named.iter().copied().min()
}

fn unsupported(machine: &Machine, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: machine.id.name().clone(), reason: reason.into() } }

fn key<'secrets>(names: &'secrets BTreeMap<String, SecretString>, machine: &Machine) -> Result<&'secrets SecretString, DeploymentError> {
    let name = machine_key(&machine.id);
    names.get(name.as_ref()).ok_or_else(|| unsupported(machine, format!("{name} is unavailable")))
}

fn known(machine: &Machine, state: &EnvironmentState) -> Result<Option<PublicKey>, DeploymentError> {
    state.hosts.get(machine.id.name()).map(|line| PublicKey::from_openssh(line)).transpose().map_err(|error| unsupported(machine, error.to_string()))
}

pub(crate) fn enrolled(machine: &Machine, state: &EnvironmentState, connection: &Connection) -> Result<String, DeploymentError> {
    let observed = connection.host_key();
    known(machine, state)?.is_none_or(|expected| expected.key_data() == observed.key_data()).then_some(()).ok_or_else(|| unsupported(machine, "SSH host identity changed after planning"))?;
    observed.to_openssh().map_err(|error| unsupported(machine, error.to_string()))
}

fn record_identity(allocation: &Allocation) -> Option<&str> { allocation.immutable_id.as_deref().or_else(|| allocation.operation.is_none().then_some(allocation.id.as_deref()).flatten()) }

fn identity(machine: &Machine, prior: Option<&str>, native: &str) -> Result<(), DeploymentError> {
    prior.is_none_or(|prior| prior == native).then_some(()).ok_or_else(|| unsupported(machine, format!("the provider instance changed to {native}")))
}

pub(crate) fn provider_scope(capacity: &Capacity) -> Result<Option<serde_json::Value>, DeploymentError> {
    capacity.provider_scope().map(serde_json::to_value).transpose().map_err(DeploymentError::from)
}

fn verify_scope(capacity: &Capacity, held: Option<&Allocation>) -> Result<(), DeploymentError> {
    let observed = provider_scope(capacity)?;
    let matches = held.and_then(|allocation| allocation.scope.as_ref()).is_none_or(|prior| observed.as_ref() == Some(prior));
    matches
        .then_some(())
        .ok_or_else(|| zirbana_vendors::error::VendorsError::Capacity { target: capacity.to_string(), reason: "the account or provider location differs from the recorded server".to_owned() }.into())
}

fn native_receipt<T: serde::de::DeserializeOwned>(operation: Option<&Operation>) -> Result<Option<T>, serde_json::Error> {
    operation
        .into_iter()
        .flat_map(Operation::receipts)
        .rev()
        .find_map(|receipt| match receipt {
            NativeReceipt::ProviderAllocation { receipt, .. } => Some(T::deserialize(receipt)),
            _ => None,
        })
        .transpose()
}

// --- [LIFECYCLE] -----------------------------------------------------------------------

pub(crate) async fn adopt(
    machine: &Machine,
    revision: Revision,
    accounts: &Accounts<'_>,
    names: &BTreeMap<String, SecretString>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<String, DeploymentError> {
    let Some(Server::Existing { id, policy: ExistingPolicy::Adopt | ExistingPolicy::Resize, .. }) = &machine.server else {
        return Err(unsupported(machine, "provider adoption requires an explicit existing server and adoption policy"));
    };
    let current = accounts.locate(&machine.capacity, id).await?;
    let connection = access(machine, &current, names, state).await?.ok_or_else(|| unsupported(machine, "the SSH connection was not resolved"))?;
    let trusted = enrolled(machine, state, &connection)?;
    adopt_existing(machine, revision, accounts, id, &current.id, state, lock).await?;
    state.hosts.insert(machine.id.name().clone(), trusted.clone());
    lock.save(state).await?;
    Ok(trusted)
}

async fn adopt_existing<'native>(
    machine: &Machine,
    revision: Revision,
    accounts: &Accounts<'_>,
    reference: &'native str,
    immutable: &'native str,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<OwnedInstance<'native>, DeploymentError> {
    let name = machine.id.name();
    let held = state.servers.get(name);
    verify_scope(&machine.capacity, held)?;
    identity(machine, held.and_then(record_identity), immutable)?;
    let operation =
        held.and_then(|allocation| allocation.operation.clone()).unwrap_or_else(|| OperationId { revision, target: OperationTarget::Machine(machine.id.clone()), action: OperationAction::Adopt });
    let request = held.map_or_else(|| reference.to_owned(), |prior| prior.request.clone());
    state.servers.insert(
        name.clone(),
        Allocation { request, scope: provider_scope(&machine.capacity)?, id: Some(reference.to_owned()), immutable_id: Some(immutable.to_owned()), action: None, operation: Some(operation.clone()) },
    );
    match operation.action {
        OperationAction::Adopt => {
            let owner = lock.intend(state, &operation, Timestamp::now(), Some(machine.id.clone())).await?;
            let target = OwnedInstance { id: reference, immutable_id: immutable, allocation: Some(owner) };
            lifecycle(accounts, machine, target, &operation, state, lock, Change::Adopt, async || Ok(accounts.adopted(&machine.capacity, target).await?)).await?;
            Ok(target)
        }
        _ => {
            let prior = state
                .journal()
                .get(&operation)
                .filter(|held| held.outcome() == Some(&OperationOutcome::Applied))
                .ok_or_else(|| unsupported(machine, "the recorded provider allocation has not finished"))?;
            Ok(OwnedInstance { id: reference, immutable_id: immutable, allocation: Some(prior.request()) })
        }
    }
}

async fn existing(
    work: &super::machine::Work<'_>,
    accounts: &Accounts<'_>,
    machine: &Machine,
    reference: &str,
    expected: &Instance,
    policy: ExistingPolicy,
    cached: Option<Connection>,
    revision: Revision,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<Connection, DeploymentError> {
    let name = machine.id.name();
    let held = state.servers.get(name);
    verify_scope(&machine.capacity, held)?;
    let prior = held.and_then(record_identity).unwrap_or(&expected.id);
    let read = async |native: &str| {
        let current = accounts.locate(&machine.capacity, reference).await?;
        identity(machine, Some(native), &current.id)?;
        Ok::<_, DeploymentError>(current)
    };
    let observed = read(prior).await?;
    let addresses = |instance: &Instance| [instance.public.iter().copied().collect::<BTreeSet<_>>(), instance.private.iter().copied().collect()];
    let unchanged = observed.size == expected.size && observed.power == expected.power && addresses(&observed) == addresses(expected);
    unchanged.then_some(()).ok_or_else(|| unsupported(machine, "provider size, power or addresses changed after planning"))?;
    let immutable = observed.id.as_str();
    let may_resize = policy == ExistingPolicy::Resize && !observed.matches_size(&machine.capacity);
    (!may_resize || !matches!(machine.capacity, Capacity::Ssh(_) | Capacity::Hostinger(_)))
        .then_some(())
        .ok_or_else(|| unsupported(machine, "this provider needs a separate resize or billing request"))?;
    let owning = match policy {
        ExistingPolicy::Adopt | ExistingPolicy::Resize => Some(adopt_existing(machine, revision, accounts, reference, immutable, state, lock).await?),
        ExistingPolicy::Observe => {
            let scope = provider_scope(&machine.capacity)?;
            let request = held.map_or_else(|| reference.to_owned(), |prior| prior.request.clone());
            let operation = held.and_then(|allocation| allocation.operation.clone());
            state.servers.insert(name.clone(), Allocation { request, scope, id: Some(reference.to_owned()), immutable_id: Some(immutable.to_owned()), action: None, operation });
            None
        }
    };
    let current = match (policy, owning, may_resize, observed.running()) {
        (ExistingPolicy::Resize, Some(target), true, _) | (ExistingPolicy::Resize, Some(target), false, false) => {
            let at = |action| OperationId { revision, target: OperationTarget::Machine(machine.id.clone()), action };
            if may_resize {
                let stopped = &at(OperationAction::PowerOff);
                lifecycle(accounts, machine, target, stopped, state, lock, Change::Power(false), async || Ok(read(immutable).await?.can_resize(&machine.capacity))).await?;
                let resize = &at(OperationAction::Resize);
                lifecycle(accounts, machine, target, resize, state, lock, Change::Resize, async || Ok(read(immutable).await?.matches_size(&machine.capacity))).await?;
            }
            let started = &at(OperationAction::PowerOn);
            lifecycle(accounts, machine, target, started, state, lock, Change::Power(true), async || Ok(read(immutable).await?.running())).await?;
            Some(read(immutable).await?)
        }
        _ => None,
    };
    let current = assets(work, accounts, machine, current.as_ref().unwrap_or(&observed), revision, state, lock).await?.or(current);
    let connection = match (current, cached) {
        (None, Some(connection)) => connection,
        (current, _) => {
            let current = current.as_ref().unwrap_or(&observed);
            access(machine, current, work.secrets, state).await?.ok_or_else(|| unsupported(machine, "the SSH connection was not resolved"))?
        }
    };
    state.hosts.insert(name.clone(), enrolled(machine, state, &connection)?);
    lock.save(state).await?;
    Ok(connection)
}

async fn assets(
    work: &super::machine::Work<'_>,
    accounts: &Accounts<'_>,
    machine: &Machine,
    instance: &Instance,
    revision: Revision,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<Option<Instance>, DeploymentError> {
    let changed = crate::storage::reconcile_machine(work.environment, machine, instance, accounts, state, lock, revision).await?;
    if !changed {
        return Ok(None);
    }
    let reference = state.servers.get(machine.id.name()).and_then(|record| record.id.as_deref()).ok_or_else(|| unsupported(machine, "the asset target has no provider reference"))?;
    let current = accounts.locate(&machine.capacity, reference).await?;
    identity(machine, Some(&instance.id), &current.id)?;
    Ok(Some(current))
}

async fn lifecycle(
    accounts: &Accounts<'_>,
    machine: &Machine,
    target: OwnedInstance<'_>,
    operation: &OperationId,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
    change: Change,
    reached: impl AsyncFn() -> Result<bool, DeploymentError>,
) -> Result<(), DeploymentError> {
    let prior = state.journal().get(operation);
    match prior.and_then(Operation::outcome) {
        Some(OperationOutcome::Rejected { reason }) => return Err(unsupported(machine, reason.clone())),
        Some(OperationOutcome::Applied) => return Ok(()),
        None => {}
    }
    let receipt: Option<Receipt> = native_receipt(prior)?;
    let prior = prior.is_some();
    let request = lock.intend(state, operation, Timestamp::now(), Some(machine.id.clone())).await?;
    let native = match (receipt, reached().await?) {
        (Some(receipt), _) => Some(receipt),
        (None, true) => None,
        (None, false) if !prior || change == Change::Adopt => {
            let dispatched = accounts.change(&machine.capacity, target, change, request).await;
            let receipt = match dispatched {
                Ok(receipt) => receipt,
                Err(AllocationError::Rejected(error)) => {
                    lock.finish(state, operation, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now()).await?;
                    return Err(error.into());
                }
                Err(AllocationError::Unconfirmed(error)) => return Err(error.into()),
            };
            let observed =
                receipt.as_ref().map(|receipt| serde_json::to_value(receipt).map(|receipt| NativeReceipt::ProviderAllocation { identity: target.immutable_id.to_owned(), receipt })).transpose()?;
            if let Some(observed) = observed {
                lock.receive(state, operation, observed).await?;
            }
            receipt
        }
        (None, false) => None,
    };
    wait_for(machine, operation, Instant::now() + FIRST_BOOT, async || {
        let completion = match &native {
            Some(receipt) => accounts.change_status(&machine.capacity, receipt).await?,
            None => Completion::Expired,
        };
        match completion {
            Completion::Pending => Ok(None),
            Completion::Finished | Completion::Expired => Ok(reached().await?.then_some(())),
        }
    })
    .await?;
    lock.receive(state, operation, NativeReceipt::Machine { identity: target.immutable_id.to_owned(), action: None }).await?;
    Ok(lock.finish(state, operation, OperationOutcome::Applied, Timestamp::now()).await?)
}

// --- [ALLOCATION] ----------------------------------------------------------------------

pub(super) async fn provision(
    work: &super::machine::Work<'_>,
    plan: &Plan,
    attachments: &BTreeMap<Name, Attachment>,
    machines: &mut BTreeMap<Name, Connection>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<Vec<(Name, DeploymentError)>, DeploymentError> {
    let accounts = Accounts::new(work.secrets, work.native);
    let revision = state.pending.as_ref().map(|pending| pending.revision).ok_or_else(|| unsupported_environment(work, "machine allocation requires a recorded release identity"))?;
    let mut failures = Vec::new();
    let mut launches = Vec::new();
    for machine in &work.environment.machines {
        let name = machine.id.name();
        let result = async {
            let held = state.servers.get(name);
            match (&machine.server, held, machines.get(name)) {
                (None, Some(_), _) => Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")),
                (Some(Server::Existing { id, policy, .. }), _, _) => {
                    let native = plan.server(name).ok_or_else(|| unsupported(machine, "the provider instance was not resolved"))?;
                    let connection = existing(work, &accounts, machine, id, native, *policy, machines.remove(name), revision, state, lock).await?;
                    machines.insert(name.clone(), connection);
                    Ok(None)
                }
                (None, None, Some(ssh)) => {
                    state.hosts.insert(name.clone(), enrolled(machine, state, ssh)?);
                    lock.save(state).await?;
                    Ok(None)
                }
                (Some(_), Some(_), Some(ssh)) => {
                    let observed = plan.server(name).ok_or_else(|| unsupported(machine, "the provider instance was not resolved"))?;
                    let ready = match assets(work, &accounts, machine, observed, revision, state, lock).await? {
                        Some(instance) => access(machine, &instance, work.secrets, state).await?.ok_or_else(|| unsupported(machine, "the SSH connection was not resolved"))?,
                        None => ssh.clone(),
                    };
                    state.hosts.insert(name.clone(), enrolled(machine, state, &ready)?);
                    lock.save(state).await?;
                    machines.insert(name.clone(), ready);
                    Ok(None)
                }
                (None, _, None) => Err(unsupported(machine, "the SSH connection was not resolved")),
                (Some(_), Some(held), None) => {
                    let request = Request::of(work.project, machine)?;
                    let receipt = request.recover(&accounts, state, held, attachments.get(name)).await?;
                    let operation = held.operation.clone();
                    if let Some(receipt) = &receipt {
                        let planned = plan.server(name).map(|instance| instance.id.as_str());
                        receipt.immutable_id().as_deref().map(|native| identity(machine, planned, native)).transpose()?;
                        remember(state, lock, machine, receipt, None).await?;
                    }
                    Ok(Some((request, operation, receipt)))
                }
                (Some(_), None, _) => {
                    let operation = OperationId { revision, target: OperationTarget::Machine(machine.id.clone()), action: OperationAction::Create };
                    if let Some(OperationOutcome::Rejected { reason }) = state.journal().get(&operation).and_then(Operation::outcome) {
                        return Err(unsupported(machine, reason.clone()));
                    }
                    let request = Request::of(work.project, machine)?;
                    request.legacy(&accounts, None).await?;
                    let policy = machine.server_connection().ok_or_else(|| unsupported(machine, "the provider server has no SSH connection policy"))?;
                    let public = zirbana_ssh::connection::public_key(key(work.secrets, machine)?, &request.label, policy.user.as_ref().as_ref())?
                        .to_openssh()
                        .map_err(|error| unsupported(machine, error.to_string()))?;
                    let allocation =
                        Allocation { request: request.fingerprint()?, scope: provider_scope(&machine.capacity)?, id: None, immutable_id: None, action: None, operation: Some(operation.clone()) };
                    state.servers.insert(name.clone(), allocation);
                    lock.intend(state, &operation, Timestamp::now(), Some(machine.id.clone())).await?;
                    let submitted = accounts.allocate(&machine.capacity, &request.provider_request(state, &operation, attachments.get(name))?, &public).await;
                    let receipt = match submitted {
                        Ok(receipt) => receipt,
                        Err(AllocationError::Rejected(error)) => {
                            state.servers.remove(name);
                            lock.finish(state, &operation, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now()).await?;
                            return Err(error.into());
                        }
                        Err(AllocationError::Unconfirmed(error)) => return Err(error.into()),
                    };
                    remember(state, lock, machine, &receipt, None).await?;
                    Ok(Some((request, Some(operation), Some(receipt))))
                }
            }
        }
        .await;
        match result {
            Ok(Some((request, operation, receipt))) => launches.push((request, operation, receipt)),
            Ok(None) => {}
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => {
                machines.remove(name);
                failures.push((name.clone(), error));
            }
        }
    }

    let boots = launches
        .into_iter()
        .map(|(request, operation, receipt)| {
            let machine = request.machine;
            let attempt = operation
                .as_ref()
                .map(|id| {
                    state.journal().get(id).map(Operation::request).ok_or_else(|| StateError::Operation { id: Box::new(id.clone()), issue: zirbana_state::error::JournalConflict::Missing })
                })
                .transpose();
            let expected = state.servers.get(machine.id.name()).and_then(record_identity).map(str::to_owned);
            let attachment = attachments.get(machine.id.name());
            let accounts = &accounts;
            async move {
                let pending = async {
                    let provider = attempt?.map(|identity| zirbana_vendors::compute::Allocation { name: &request.label, identity, settings: request.settings, attachment });
                    boot(accounts, machine, provider.as_ref(), receipt, expected.as_deref()).await
                }
                .await;
                (machine, pending)
            }
        })
        .collect::<Vec<_>>();
    let boots = stream::iter(boots).buffer_unordered(work.bound.get());
    let mut boots = core::pin::pin!(boots);
    let mut logins = Vec::new();
    while let Some((machine, result)) = boots.next().await {
        let name = machine.id.name();
        let result = async {
            let Booted { receipt, instance } = result?;
            remember(state, lock, machine, &receipt, Some(&instance)).await?;
            let instance = assets(work, &accounts, machine, &instance, revision, state, lock).await?.unwrap_or(instance);
            let reference = receipt.id().ok_or_else(|| unsupported(machine, "the provider did not return an instance reference"))?.into_owned();
            Ok::<_, DeploymentError>((instance, reference))
        }
        .await;
        match result {
            Ok((instance, reference)) => {
                let trusted = known(machine, state);
                let configured = key(work.secrets, machine);
                let accounts = &accounts;
                logins.push(async move {
                    let connected = async { boot_login(accounts, machine, &instance, &reference, configured?, trusted?.as_ref()).await }.await;
                    (machine, connected)
                });
            }
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => failures.push((name.clone(), error)),
        }
    }
    let logins = stream::iter(logins).buffer_unordered(work.bound.get());
    let mut logins = core::pin::pin!(logins);
    while let Some((machine, result)) = logins.next().await {
        let name = machine.id.name();
        match result.and_then(|connection| enrolled(machine, state, &connection).map(|key| (connection, key))) {
            Ok((connection, key)) => {
                state.hosts.insert(name.clone(), key);
                lock.save(state).await?;
                machines.insert(name.clone(), connection);
            }
            Err(error) => failures.push((name.clone(), error)),
        }
    }
    Ok(failures)
}

pub(crate) async fn repair(
    project: &Project,
    machine: &Machine,
    accounts: &Accounts<'_>,
    names: &BTreeMap<String, SecretString>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<Access, DeploymentError> {
    let Access { instance, connection, provision } = observe(project, machine, accounts, names, state).await?;
    let target = OperationTarget::Machine(machine.id.clone());
    let unresolved =
        state.journal().unsettled().find(|(id, _)| id.target == target && matches!(id.action, OperationAction::Adopt | OperationAction::PowerOff | OperationAction::PowerOn | OperationAction::Resize));
    if let (Some(Server::Existing { id, .. }), Some(instance), Some((operation, entry))) = (&machine.server, instance.as_ref(), unresolved) {
        let held = state.servers.get(machine.id.name());
        identity(machine, held.and_then(record_identity), &instance.id)?;
        let native: Option<Receipt> = match entry.receipts().last() {
            Some(NativeReceipt::ProviderAllocation { identity, .. } | NativeReceipt::Machine { identity, .. }) if *identity == instance.id => native_receipt(Some(entry))?,
            Some(_) => return Err(unsupported(machine, "the live instance differs from the pending provider receipt")),
            None => None,
        };
        let postcondition = match operation.action {
            OperationAction::Adopt => true,
            OperationAction::PowerOff => instance.can_resize(&machine.capacity),
            OperationAction::PowerOn => instance.running(),
            OperationAction::Resize => instance.matches_size(&machine.capacity),
            _ => false,
        };
        let allocation = match operation.action {
            OperationAction::Adopt => Some(entry.request()),
            _ => held.and_then(|held| state.journal().get(held.operation.as_ref()?)).filter(|held| held.outcome() == Some(&OperationOutcome::Applied)).map(Operation::request),
        };
        let owned = match (allocation, postcondition) {
            (Some(allocation), true) => accounts.adopted(&machine.capacity, OwnedInstance { id, immutable_id: &instance.id, allocation: Some(allocation) }).await?,
            _ => false,
        };
        let status = match (owned, native) {
            (true, Some(receipt)) => accounts.change_status(&machine.capacity, &receipt).await?,
            (true, None) => Completion::Expired,
            (false, _) => Completion::Pending,
        };
        if status != Completion::Pending {
            let operation = operation.clone();
            lock.complete(state, &operation, NativeReceipt::Machine { identity: instance.id.clone(), action: None }, Timestamp::now()).await?;
        }
    }
    let connection = match (connection, provision, instance.as_ref()) {
        (Ok(Some(connection)), _, _) => {
            let name = machine.id.name();
            if !state.hosts.contains_key(name) {
                let accepted = enrolled(machine, state, &connection)?;
                state.hosts.insert(name.clone(), accepted);
                lock.save(state).await?;
            }
            initialized(machine, connection, state, lock).await.map(Some)
        }
        (Ok(None), Some(Provision::Initialize), Some(instance)) if machine.provisioning().is_some() && instance.running() => {
            let held = state.servers.get(machine.id.name()).ok_or_else(|| unsupported(machine, "there is no pending allocation to recover"))?;
            let request = Request::of(project, machine)?;
            match request.recover(accounts, state, held, None).await? {
                Some(receipt) => {
                    remember(state, lock, machine, &receipt, Some(instance)).await?;
                    let connection = access(machine, instance, names, state).await?.ok_or_else(|| unsupported(machine, "the SSH connection was not resolved"))?;
                    state.hosts.insert(machine.id.name().clone(), enrolled(machine, state, &connection)?);
                    lock.save(state).await?;
                    initialized(machine, connection, state, lock).await.map(Some)
                }
                None => Ok(None),
            }
        }
        (connection, _, _) => connection,
    };
    Ok(Access { instance, connection, provision })
}

fn unsupported_environment(work: &super::machine::Work<'_>, reason: &str) -> DeploymentError { DeploymentError::Unsupported { target: work.environment.id.name().clone(), reason: reason.to_owned() } }

async fn remember(state: &mut EnvironmentState, lock: &mut EnvironmentLock<'_>, machine: &Machine, receipt: &AllocationReceipt, observed: Option<&Instance>) -> Result<(), DeploymentError> {
    let record = state.servers.get_mut(machine.id.name()).ok_or_else(|| unsupported(machine, "the provider response has no recorded allocation"))?;
    let immutable = receipt.immutable_id();
    let id = receipt.id();
    if let Some(instance) = observed {
        identity(machine, immutable.as_deref(), &instance.id)?;
    }
    let native = observed.map(|instance| instance.id.as_str()).or(immutable.as_deref());
    if let Some(native) = native {
        identity(machine, record_identity(record), native)?;
    }
    if let Some(id) = &id {
        identity(machine, record.id.as_deref(), id)?;
    }
    record.immutable_id = native.map(str::to_owned).or_else(|| record.immutable_id.take());
    record.id = id.map(std::borrow::Cow::into_owned).or_else(|| record.id.take());
    match record.operation.clone() {
        Some(operation) => {
            let owner = state.journal().get(&operation).ok_or_else(|| StateError::Operation { id: Box::new(operation.clone()), issue: zirbana_state::error::JournalConflict::Missing })?.request();
            let observed = NativeReceipt::ProviderAllocation { identity: owner.to_string(), receipt: serde_json::to_value(receipt)? };
            Ok(lock.receive(state, &operation, observed).await?)
        }
        None => Ok(lock.save(state).await?),
    }
}

async fn boot(
    accounts: &Accounts<'_>,
    machine: &Machine,
    request: Option<&zirbana_vendors::compute::Allocation<'_>>,
    prior: Option<AllocationReceipt>,
    expected: Option<&str>,
) -> Result<Booted, DeploymentError> {
    let deadline = Instant::now() + FIRST_BOOT;
    let receipt = wait_for(machine, "provider allocation", deadline, async || {
        let receipt = match request {
            Some(request) => accounts.recover(&machine.capacity, request, prior.as_ref()).await?,
            None => prior.clone(),
        };
        Ok(receipt)
    })
    .await?;
    let instance = wait_for(machine, "running instance", deadline, async || {
        let Some(instance) = accounts.allocated(&machine.capacity, &receipt).await?.filter(Instance::running) else {
            return Ok(None);
        };
        identity(machine, expected, &instance.id)?;
        Ok(Some(instance))
    })
    .await?;
    Ok(Booted { receipt, instance })
}

async fn wait_for<T>(machine: &Machine, subject: impl core::fmt::Display, deadline: Instant, read: impl AsyncFn() -> Result<Option<T>, DeploymentError>) -> Result<T, DeploymentError> {
    let attempt = async || read().await?.ok_or(BootError::Pending);
    let retry = attempt.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| matches!(error, BootError::Pending));
    timeout_at(deadline, retry).await.map_err(|error| unsupported(machine, format!("{subject} {error}")))?.map_err(|error| match error {
        BootError::Rejected(source) => source,
        cause => unsupported(machine, cause.to_string()),
    })
}

async fn boot_login(accounts: &Accounts<'_>, machine: &Machine, instance: &Instance, reference: &str, value: &SecretString, trusted: Option<&PublicKey>) -> Result<Connection, DeploymentError> {
    let policy = machine.server_connection().ok_or_else(|| unsupported(machine, "the provider server has no SSH connection policy"))?;
    let deadline = Instant::now() + FIRST_BOOT;
    let host = match address(&policy, instance) {
        Some(ip) => ip,
        None =>
            wait_for(machine, "server SSH address", deadline, async || {
                let current = accounts.locate(&machine.capacity, reference).await?;
                identity(machine, Some(&instance.id), &current.id)?;
                Ok(address(&policy, &current))
            })
            .await?,
    }
    .to_string();
    let open = || Connection::open(&host, policy.port, policy.user.as_ref().as_ref(), value, trusted);
    let login = open.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| matches!(error, SshError::Login { .. } | SshError::Unreached { .. } | SshError::Ssh(_)));
    Ok(timeout_at(deadline, login).await.map_err(|error| unsupported(machine, format!("SSH after first boot {error}")))??)
}

pub(super) async fn initialized(machine: &Machine, connection: Connection, state: &mut EnvironmentState, lock: &mut EnvironmentLock<'_>) -> Result<Connection, DeploymentError> {
    let allocation = state.servers.get(machine.id.name());
    let operation = allocation.and_then(|held| held.operation.clone());
    let pending = machine.provisioning().is_some() && operation.as_ref().and_then(|id| state.journal().get(id)).and_then(Operation::outcome) != Some(&OperationOutcome::Applied);
    if !pending {
        return Ok(connection);
    }

    const INITIALIZATION: [&str; 3] = ["sh", "-c", "command -v cloud-init >/dev/null 2>&1 && exec cloud-init status --wait --long; exit 0"];
    let check = async |reached: &Connection| {
        let answer = reached.run(INITIALIZATION, &[], Privilege::Login).await?;
        match answer.status {
            0 | 2 => Ok(()),
            status =>
                Err(SshError::Exited { host: reached.host().to_owned(), command: INITIALIZATION[2].to_owned(), status, said: String::from_utf8_lossy_owned([answer.stdout, answer.stderr].concat()) }),
        }
    };
    let disconnected = |error: &SshError| matches!(error, SshError::Unreached { .. } | SshError::Ssh(_) | SshError::Unended { reason: Unended::Statusless, .. });
    let waiting = async {
        match check(&connection).await {
            Ok(()) => Ok(connection),
            Err(error) if disconnected(&error) => {
                let reconnect = async || {
                    let reached = connection.reconnect().await?;
                    check(&reached).await?;
                    Ok(reached)
                };
                reconnect.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(disconnected).await
            }
            Err(error) => Err(error),
        }
    };
    let ready = tokio::time::timeout(FIRST_BOOT, waiting).await.map_err(|error| unsupported(machine, format!("cloud-init {error}")))??;
    match operation {
        Some(operation) => lock.finish(state, &operation, OperationOutcome::Applied, Timestamp::now()).await?,
        None => {
            if let Some(allocation) = state.servers.get_mut(machine.id.name()) {
                allocation.action = None;
            }
            lock.save(state).await?;
        }
    }
    Ok(ready)
}
