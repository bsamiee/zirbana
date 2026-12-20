use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use jiff::Timestamp;
use russh::keys::{PrivateKey, PublicKey};
use secrecy::SecretString;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;
use zirbana_docker::project::Project;
use zirbana_document::application::machine_key;
use zirbana_document::machine::{Capacity, ExistingPolicy, Machine, Server, ServerConnection, Ssh};
use zirbana_document::names::Name;
use zirbana_machine::access::{CloudInit, wait_cloud_init};
use zirbana_ssh::connection::{Auth, Connect, Connection, HostTrust, private_key};
use zirbana_ssh::SshError;
use zirbana_state::unit::Revision;
use zirbana_state::environment::{Allocation, Claim, Snapshot};
use zirbana_state::error::StateFailure;
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::compute::lifecycle::{Change, Completion, OwnedInstance, Receipt};
use zirbana_vendors::compute::{AllocationReceipt, DropletLaunch, Instance};
use zirbana_vendors::network::Attachment;

use crate::inventory::Provision;
use crate::{DeploymentError, DriverError};
use crate::report::Plan;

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
        state: &Snapshot,
        operation: &OperationId,
        attachment: Option<&'request Attachment>,
    ) -> Result<zirbana_vendors::compute::Allocation<'request>, DeploymentError> {
        let intent = state.journal().require(operation)?;
        Ok(zirbana_vendors::compute::Allocation { name: &self.label, identity: intent.request(), settings: self.settings, attachment })
    }

    async fn legacy(&self, accounts: &Accounts, allocation: Option<&Allocation>) -> Result<Option<DropletLaunch>, DeploymentError> {
        let (Capacity::Digitalocean(capacity), Server::Droplet { image, vpc, subnet, ipv6 }) = (&self.machine.capacity, self.settings) else {
            return allocation.is_none().then_some(None).ok_or_else(|| unsupported(self.machine, "the recorded allocation is missing provider ownership evidence"));
        };
        let region = capacity.region.as_deref().ok_or_else(|| unsupported(self.machine, "choose a region for the Droplet"))?;
        let tag = format!("{}:{}", zirbana_document::host::paths::RESOURCE_PREFIX.trim_end_matches('.'), hex::encode(Hash::hash(self.label.as_bytes())));
        let registered = accounts.scope(self.machine.capacity.credential_scope()).droplet_by_tag(&self.label, &tag).await?;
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

    async fn recover(&self, accounts: &Accounts, state: &Snapshot, held: &Allocation, attachment: Option<&Attachment>) -> Result<Option<AllocationReceipt>, DeploymentError> {
        verify_scope(&self.machine.capacity, Some(held))?;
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

    async fn launch(
        self,
        accounts: &Accounts,
        claim: &mut Claim<'_>,
        attachment: Option<&'declaration Attachment>,
        key: Arc<PrivateKey>,
        receipt: Option<AllocationReceipt>,
    ) -> Result<Launch<'declaration>, DeploymentError> {
        let machine = self.machine;
        let held = claim.state().servers.get(machine.id.name()).ok_or_else(|| unsupported(machine, "there is no pending allocation to recover"))?;
        let expected = record_identity(held).map(str::to_owned);
        let provider = held.operation.as_ref().map(|operation| self.provider_request(claim.state(), operation, attachment)).transpose()?;
        let attempt = provider.as_ref().map(|request| request.identity);
        if let Some(receipt) = &receipt {
            remember(claim, machine, receipt, None).await?;
        }
        let receipt = match (provider, receipt) {
            (Some(request), Some(receipt @ AllocationReceipt::Hostinger(_))) => {
                let public = key.public_key().to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
                claim.require_current().await?;
                let updated = accounts.finish_setup(&machine.capacity, &request, &receipt, &public).await?;
                if let Some(updated) = &updated {
                    remember(claim, machine, updated, None).await?;
                }
                let current = updated.unwrap_or(receipt);
                if let AllocationReceipt::Hostinger(purchase) = &current
                    && purchase.pending_payment && !purchase.setup_started
                {
                    let order = purchase.order.as_ref().and_then(|order| order.id).map_or_else(|| request.identity.to_string(), |id| id.to_string());
                    return Err(unsupported(machine, format!("Hostinger order {order} is awaiting payment or VPS assignment. Run apply or state repair again after activation")));
                }
                Some(current)
            }
            (_, receipt) => receipt,
        };
        Ok(Launch { request: self, attachment, attempt, receipt, expected, key })
    }
}

struct Launch<'declaration> {
    request: Request<'declaration>,
    attachment: Option<&'declaration Attachment>,
    attempt: Option<Uuid>,
    receipt: Option<AllocationReceipt>,
    expected: Option<String>,
    key: Arc<PrivateKey>,
}

impl Launch<'_> {
    async fn boot(self, accounts: &Accounts, deadline: Instant) -> Result<Booted, DeploymentError> {
        let machine = self.request.machine;
        let provider = self.attempt.map(|identity| zirbana_vendors::compute::Allocation {
            name: &self.request.label, settings: self.request.settings, identity, attachment: self.attachment,
        });
        let (receipt, instance) = wait_for(machine, "running instance", deadline, async || {
            let receipt = match &provider {
                Some(request) => accounts.recover(&machine.capacity, request, self.receipt.as_ref()).await?,
                None => self.receipt.clone(),
            };
            let Some(receipt) = receipt else { return Ok(None) };
            let Some(instance) = accounts.allocated(&machine.capacity, &receipt).await?.filter(Instance::running) else { return Ok(None) };
            identity(machine, self.expected.as_deref(), &instance.id)?;
            Ok(Some((receipt, instance)))
        }).await?;
        Ok(Booted { receipt, instance, key: self.key })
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
    key: Arc<PrivateKey>,
    receipt: AllocationReceipt,
    instance: Instance,
}

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(crate) async fn observe(project: &Project, machine: &Machine, accounts: &Accounts, names: &BTreeMap<String, SecretString>, state: &Snapshot) -> Result<Access, DeploymentError> {
    let held = state.servers.get(machine.id.name());
    match (&machine.capacity, &machine.server, held) {
        (Capacity::Ssh(ssh), None, None) => {
            let Ssh { host, port, user } = ssh;
            let connection = async {
                let options = login(host.as_ref(), *port, user.as_ref(), key(names, machine)?, known(machine, state)?);
                Ok(Some(Connection::open(options).await?))
            }.await;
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

async fn access(machine: &Machine, instance: &Instance, names: &BTreeMap<String, SecretString>, state: &Snapshot) -> Result<Option<Connection>, DeploymentError> {
    instance.running().then_some(()).ok_or_else(|| unsupported(machine, format!("server {} is {}", instance.id, instance.state)))?;
    let policy = machine.server_connection().ok_or_else(|| unsupported(machine, "the provider server has no SSH connection policy"))?;
    let settings = address(&policy, instance).ok_or_else(|| unsupported(machine, format!("server {} has no {} address", instance.id, if policy.private { "private" } else { "public" })))?;
    let options = login(settings.to_string(), policy.port, policy.user.as_ref().as_ref(), key(names, machine)?, known(machine, state)?);
    Ok(Some(Connection::open(options).await?))
}

fn address(policy: &ServerConnection<'_>, instance: &Instance) -> Option<IpAddr> {
    let named = if policy.private { &instance.private } else { &instance.public };
    named.iter().copied().min()
}

fn unsupported(machine: &Machine, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: machine.id.name().clone(), reason: reason.into() } }

fn login(host: impl Into<Arc<str>>, port: NonZero<u16>, user: &str, key: Arc<PrivateKey>, trusted: Option<PublicKey>) -> Connect {
    Connect::new(host.into(), port, user.into(), Auth::Key(key), trusted.map_or(HostTrust::FirstUse, HostTrust::Pinned))
}

fn key(names: &BTreeMap<String, SecretString>, machine: &Machine) -> Result<Arc<PrivateKey>, DeploymentError> {
    let name = machine_key(&machine.id);
    let value = names.get(name.as_ref()).ok_or_else(|| unsupported(machine, format!("{name} is unavailable")))?;
    Ok(Arc::new(private_key(value, None)?))
}

fn known(machine: &Machine, state: &Snapshot) -> Result<Option<PublicKey>, DeploymentError> {
    state.hosts.get(machine.id.name()).map(|line| PublicKey::from_openssh(line)).transpose().map_err(|error| unsupported(machine, error.to_string()))
}

pub(crate) fn enrolled(machine: &Machine, state: &Snapshot, connection: &Connection) -> Result<String, DeploymentError> {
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
        .ok_or_else(|| zirbana_vendors::VendorsError::Capacity { target: capacity.to_string(), reason: "the account or provider location differs from the recorded server".to_owned() }.into())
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
    accounts: &Accounts,
    names: &BTreeMap<String, SecretString>,
    claim: &mut Claim<'_>,
    deadline: Instant,
) -> Result<String, DeploymentError> {
    let Some(Server::Existing { id, policy: ExistingPolicy::Adopt | ExistingPolicy::Resize, .. }) = &machine.server else {
        return Err(unsupported(machine, "provider adoption requires an explicit existing server and adoption policy"));
    };
    let current = accounts.locate(&machine.capacity, id).await?;
    let connection = access(machine, &current, names, claim.state()).await?.ok_or_else(|| unsupported(machine, "the SSH connection was not resolved"))?;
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
    claim: &mut Claim<'_>,
    deadline: Instant,
) -> Result<OwnedInstance<'native>, DeploymentError> {
    let name = machine.id.name();
    let held = claim.state().servers.get(name);
    verify_scope(&machine.capacity, held)?;
    identity(machine, held.and_then(record_identity), immutable)?;
    let operation =
        held.and_then(|allocation| allocation.operation.clone()).unwrap_or_else(|| OperationId { revision, target: OperationTarget::Machine(machine.id.clone()), action: OperationAction::Adopt });
    let request = held.map_or_else(|| reference.to_owned(), |prior| prior.request.clone());
    match operation.action {
        OperationAction::Adopt => {
            let allocation = Allocation { request, scope: provider_scope(&machine.capacity)?, id: Some(reference.to_owned()), immutable_id: Some(immutable.to_owned()), action: None, operation: Some(operation.clone()) };
            let owner = claim.update(|state| {
                state.servers.insert(name.clone(), allocation);
                state.journal_mut().intend(&operation, Timestamp::now(), Some(machine.id.clone()))
            }).await?;
            let target = OwnedInstance { id: reference, immutable_id: immutable, allocation: Some(owner) };
            lifecycle(accounts, machine, target, &operation, claim, deadline, Change::Adopt, async || Ok(accounts.adopted(&machine.capacity, target).await?)).await?;
            Ok(target)
        }
        _ => {
            let prior = claim.state()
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
    accounts: &Accounts,
    machine: &Machine,
    reference: &str,
    expected: &Instance,
    policy: ExistingPolicy,
    cached: Option<Connection>,
    revision: Revision,
    claim: &mut Claim<'_>,
) -> Result<Connection, DeploymentError> {
    let name = machine.id.name();
    let held = claim.state().servers.get(name);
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
        ExistingPolicy::Adopt | ExistingPolicy::Resize => Some(adopt_existing(machine, revision, accounts, reference, immutable, claim, work.deadline).await?),
        ExistingPolicy::Observe => {
            let scope = provider_scope(&machine.capacity)?;
            let request = held.map_or_else(|| reference.to_owned(), |prior| prior.request.clone());
            let operation = held.and_then(|allocation| allocation.operation.clone());
            claim.update(|state| {
                state.servers.insert(name.clone(), Allocation { request, scope, id: Some(reference.to_owned()), immutable_id: Some(immutable.to_owned()), action: None, operation });
                Ok::<_, StateFailure>(())
            }).await?;
            None
        }
    };
    let current = match (policy, owning, may_resize, observed.running()) {
        (ExistingPolicy::Resize, Some(target), true, _) | (ExistingPolicy::Resize, Some(target), false, false) => {
            let at = |action| OperationId { revision, target: OperationTarget::Machine(machine.id.clone()), action };
            if may_resize {
                let stopped = &at(OperationAction::PowerOff);
                lifecycle(accounts, machine, target, stopped, claim, work.deadline, Change::Power(false), async || Ok(read(immutable).await?.can_resize(&machine.capacity))).await?;
                let resize = &at(OperationAction::Resize);
                lifecycle(accounts, machine, target, resize, claim, work.deadline, Change::Resize, async || Ok(read(immutable).await?.matches_size(&machine.capacity))).await?;
            }
            let started = &at(OperationAction::PowerOn);
            lifecycle(accounts, machine, target, started, claim, work.deadline, Change::Power(true), async || Ok(read(immutable).await?.running())).await?;
            Some(read(immutable).await?)
        }
        _ => None,
    };
    let current = assets(work, accounts, machine, current.as_ref().unwrap_or(&observed), revision, claim).await?.or(current);
    let connection = match (current, cached) {
        (None, Some(connection)) => connection,
        (current, _) => {
            let current = current.as_ref().unwrap_or(&observed);
            access(machine, current, work.secrets, claim.state()).await?.ok_or_else(|| unsupported(machine, "the SSH connection was not resolved"))?
        }
    };
    record_host(claim, name, enrolled(machine, claim.state(), &connection)?).await?;
    Ok(connection)
}

async fn assets(
    work: &super::machine::Work<'_>,
    accounts: &Accounts,
    machine: &Machine,
    instance: &Instance,
    revision: Revision,
    claim: &mut Claim<'_>,
) -> Result<Option<Instance>, DeploymentError> {
    let changed = crate::storage::reconcile_machine(work.environment, machine, instance, accounts, claim, (revision, work.deadline)).await?;
    if !changed {
        return Ok(None);
    }
    let reference = claim.state().servers.get(machine.id.name()).and_then(|record| record.id.as_deref()).ok_or_else(|| unsupported(machine, "the asset target has no provider reference"))?;
    let current = accounts.locate(&machine.capacity, reference).await?;
    identity(machine, Some(&instance.id), &current.id)?;
    Ok(Some(current))
}

async fn lifecycle(
    accounts: &Accounts,
    machine: &Machine,
    target: OwnedInstance<'_>,
    operation: &OperationId,
    claim: &mut Claim<'_>,
    deadline: Instant,
    change: Change,
    reached: impl AsyncFn() -> Result<bool, DeploymentError>,
) -> Result<(), DeploymentError> {
    let prior = claim.state().journal().get(operation);
    match prior.and_then(Operation::outcome) {
        Some(OperationOutcome::Rejected { reason }) => return Err(unsupported(machine, reason.clone())),
        Some(OperationOutcome::Applied) => return Ok(()),
        None => {}
    }
    let receipt: Option<Receipt> = native_receipt(prior)?;
    let prior = prior.is_some();
    let request = claim.intend(operation, Timestamp::now(), Some(machine.id.clone())).await?;
    let native = match (receipt, reached().await?) {
        (Some(receipt), _) => Some(receipt),
        (None, true) => None,
        (None, false) if !prior || change == Change::Adopt => {
            claim.require_current().await?;
            let dispatched = accounts.change(&machine.capacity, target, change, request).await;
            let receipt = match dispatched {
                Ok(receipt) => receipt,
                Err(error) if error.rejected() => {
                    claim.finish(operation, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now()).await?;
                    return Err(error.into());
                }
                Err(error) => return Err(error.into()),
            };
            let observed =
                receipt.as_ref().map(|receipt| serde_json::to_value(receipt).map(|receipt| NativeReceipt::ProviderAllocation { identity: target.immutable_id.to_owned(), receipt })).transpose()?;
            if let Some(observed) = observed {
                claim.receive(operation, observed).await?;
            }
            receipt
        }
        (None, false) => None,
    };
    wait_for(machine, operation, deadline, async || {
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
    Ok(claim.complete(operation, NativeReceipt::Machine { identity: target.immutable_id.to_owned(), action: None }, Timestamp::now()).await?)
}

// --- [ALLOCATION] ----------------------------------------------------------------------

pub(super) async fn provision(
    work: &super::machine::Work<'_>,
    plan: &Plan,
    attachments: &BTreeMap<Name, Attachment>,
    machines: &mut BTreeMap<Name, Connection>,
    claim: &mut Claim<'_>,
) -> Result<Vec<(Name, DeploymentError)>, DeploymentError> {
    let accounts = Accounts::new(work.secrets, work.native);
    let revision = claim.state().pending().map(|pending| pending.revision).ok_or_else(|| unsupported_environment(work, "machine allocation requires a recorded release identity"))?;
    let mut failures = Vec::new();
    let mut launches = Vec::new();
    for machine in &work.environment.machines {
        let name = machine.id.name();
        let result = async {
            let held = claim.state().servers.get(name);
            match (&machine.server, held, machines.get(name)) {
                (None, Some(_), _) => Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")),
                (Some(Server::Existing { id, policy, .. }), _, _) => {
                    let native = plan.server(name).ok_or_else(|| unsupported(machine, "the provider instance was not resolved"))?;
                    let connection = existing(work, &accounts, machine, id, native, *policy, machines.remove(name), revision, claim).await?;
                    machines.insert(name.clone(), connection);
                    Ok(None)
                }
                (None, None, Some(ssh)) => {
                    record_host(claim, name, enrolled(machine, claim.state(), ssh)?).await?;
                    Ok(None)
                }
                (Some(_), Some(_), Some(ssh)) => {
                    let observed = plan.server(name).ok_or_else(|| unsupported(machine, "the provider instance was not resolved"))?;
                    let ready = match assets(work, &accounts, machine, observed, revision, claim).await? {
                        Some(instance) => access(machine, &instance, work.secrets, claim.state()).await?.ok_or_else(|| unsupported(machine, "the SSH connection was not resolved"))?,
                        None => ssh.clone(),
                    };
                    record_host(claim, name, enrolled(machine, claim.state(), &ready)?).await?;
                    machines.insert(name.clone(), ready);
                    Ok(None)
                }
                (None, _, None) => Err(unsupported(machine, "the SSH connection was not resolved")),
                (Some(_), Some(held), None) => {
                    let request = Request::of(work.project, machine)?;
                    let receipt = request.recover(&accounts, claim.state(), held, attachments.get(name)).await?;
                    if let Some(receipt) = &receipt {
                        let planned = plan.server(name).map(|instance| instance.id.as_str());
                        receipt.immutable_id().as_deref().map(|native| identity(machine, planned, native)).transpose()?;
                    }
                    request.launch(&accounts, claim, attachments.get(name), key(work.secrets, machine)?, receipt).await.map(Some)
                }
                (Some(_), None, _) => {
                    let operation = OperationId { revision, target: OperationTarget::Machine(machine.id.clone()), action: OperationAction::Create };
                    if let Some(OperationOutcome::Rejected { reason }) = claim.state().journal().get(&operation).and_then(Operation::outcome) {
                        return Err(unsupported(machine, reason.clone()));
                    }
                    let request = Request::of(work.project, machine)?;
                    request.legacy(&accounts, None).await?;
                    let configured = key(work.secrets, machine)?;
                    let public = configured.public_key().to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
                    let allocation =
                        Allocation { request: request.fingerprint()?, scope: provider_scope(&machine.capacity)?, id: None, immutable_id: None, action: None, operation: Some(operation.clone()) };
                    claim.update(|state| {
                        state.servers.insert(name.clone(), allocation);
                        state.journal_mut().intend(&operation, Timestamp::now(), Some(machine.id.clone()))
                    }).await?;
                    claim.require_current().await?;
                    let submitted = accounts.allocate(&machine.capacity, &request.provider_request(claim.state(), &operation, attachments.get(name))?, &public).await;
                    let receipt = match submitted {
                        Ok(receipt) => receipt,
                        Err(error) if error.rejected() => {
                            claim.update(|state| {
                                state.servers.remove(name);
                                state.journal_mut().finish(&operation, OperationOutcome::Rejected { reason: error.to_string() }, Timestamp::now())
                            }).await?;
                            return Err(error.into());
                        }
                        Err(error) => return Err(error.into()),
                    };
                    request.launch(&accounts, claim, attachments.get(name), configured, Some(receipt)).await.map(Some)
                }
            }
        }
        .await;
        match result {
            Ok(Some(launch)) => launches.push(launch),
            Ok(None) => {}
            Err(error @ DeploymentError::Store(_)) => return Err(error),
            Err(error) => {
                machines.remove(name);
                failures.push((name.clone(), error));
            }
        }
    }

    let boots = stream::iter(launches)
        .map(async |launch| (launch.request.machine, launch.boot(&accounts, work.deadline).await))
        .buffer_unordered(work.bound.get());
    let mut boots = core::pin::pin!(boots);
    let mut logins = Vec::new();
    while let Some((machine, result)) = boots.next().await {
        let name = machine.id.name();
        let result = async {
            let Booted { receipt, instance, key } = result?;
            remember(claim, machine, &receipt, Some(&instance)).await?;
            let instance = assets(work, &accounts, machine, &instance, revision, claim).await?.unwrap_or(instance);
            let reference = receipt.id().ok_or_else(|| unsupported(machine, "the provider did not return an instance reference"))?.into_owned();
            Ok::<_, DeploymentError>((instance, reference, key))
        }
        .await;
        match result {
            Ok((instance, reference, configured)) => {
                let trusted = known(machine, claim.state());
                let accounts = &accounts;
                logins.push(async move {
                    let connected = async { boot_login(accounts, machine, &instance, &reference, configured, trusted?, work.deadline).await }.await;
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
        match result.and_then(|connection| enrolled(machine, claim.state(), &connection).map(|key| (connection, key))) {
            Ok((connection, key)) => {
                record_host(claim, name, key).await?;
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
    accounts: &Accounts,
    names: &BTreeMap<String, SecretString>,
    claim: &mut Claim<'_>,
    deadline: Instant,
) -> Result<Access, DeploymentError> {
    let name = machine.id.name();
    if machine.provisioning().is_some() && let Some(held) = claim.state().servers.get(name) {
        let pending = match &held.operation {
            Some(id) => claim.state().journal().require(id)?.outcome().is_none(),
            None => held.action.is_some() || !claim.state().hosts.contains_key(name),
        };
        if pending {
            let request = Request::of(project, machine)?;
            let receipt = request.recover(accounts, claim.state(), held, None).await?;
            let launch = request.launch(accounts, claim, None, key(names, machine)?, receipt).await?;
            let Booted { receipt, instance, key } = launch.boot(accounts, deadline).await?;
            remember(claim, machine, &receipt, Some(&instance)).await?;
            let reference = receipt.id().ok_or_else(|| unsupported(machine, "the provider did not return an instance reference"))?;
            let connection = boot_login(accounts, machine, &instance, &reference, key, known(machine, claim.state())?, deadline).await?;
            record_host(claim, name, enrolled(machine, claim.state(), &connection)?).await?;
            let ready = initialized(machine, connection, claim, deadline).await?;
            return Ok(Access { instance: Some(instance), connection: Ok(Some(ready)), provision: None });
        }
    }
    let Access { instance, connection, provision } = observe(project, machine, accounts, names, claim.state()).await?;
    let target = OperationTarget::Machine(machine.id.clone());
    let unresolved =
        claim.state().journal().unsettled().find(|(id, _)| id.target == target && matches!(id.action, OperationAction::Adopt | OperationAction::PowerOff | OperationAction::PowerOn | OperationAction::Resize));
    if let (Some(Server::Existing { id, .. }), Some(instance), Some((operation, entry))) = (&machine.server, instance.as_ref(), unresolved) {
        let held = claim.state().servers.get(machine.id.name());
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
            _ => held.and_then(|held| claim.state().journal().get(held.operation.as_ref()?)).filter(|held| held.outcome() == Some(&OperationOutcome::Applied)).map(Operation::request),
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
            claim.complete(&operation, NativeReceipt::Machine { identity: instance.id.clone(), action: None }, Timestamp::now()).await?;
        }
    }
    if let Ok(Some(connected)) = &connection && !claim.state().hosts.contains_key(name) {
        record_host(claim, name, enrolled(machine, claim.state(), connected)?).await?;
    }
    Ok(Access { instance, connection, provision })
}

fn unsupported_environment(work: &super::machine::Work<'_>, reason: &str) -> DeploymentError { DeploymentError::Unsupported { target: work.environment.id.name().clone(), reason: reason.to_owned() } }

async fn record_host(claim: &mut Claim<'_>, name: &Name, host_key: String) -> Result<(), StateFailure> {
    claim.update(|state| {
        state.hosts.insert(name.clone(), host_key);
        Ok(())
    }).await
}

async fn remember(claim: &mut Claim<'_>, machine: &Machine, receipt: &AllocationReceipt, observed: Option<&Instance>) -> Result<(), DeploymentError> {
    claim.update(|state| {
        let record = state.servers.get_mut(machine.id.name()).ok_or_else(|| unsupported(machine, "the provider response has no recorded allocation"))?;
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
            let observed = NativeReceipt::ProviderAllocation { identity: owner.to_string(), receipt: serde_json::to_value(receipt)? };
            state.journal_mut().receive(&operation, observed)?;
        }
        Ok(())
    }).await
}

async fn wait_for<T>(machine: &Machine, subject: impl core::fmt::Display, deadline: Instant, read: impl AsyncFn() -> Result<Option<T>, DeploymentError>) -> Result<T, DeploymentError> {
    let attempt = async || read().await?.ok_or(BootError::Pending);
    let retry = attempt.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| matches!(error, BootError::Pending));
    timeout_at(deadline, retry).await.map_err(|error| unsupported(machine, format!("{subject} {error}")))?.map_err(|error| match error {
        BootError::Rejected(source) => source,
        cause => unsupported(machine, cause.to_string()),
    })
}

async fn boot_login(accounts: &Accounts, machine: &Machine, instance: &Instance, reference: &str, value: Arc<PrivateKey>, trusted: Option<PublicKey>, deadline: Instant) -> Result<Connection, DeploymentError> {
    let policy = machine.server_connection().ok_or_else(|| unsupported(machine, "the provider server has no SSH connection policy"))?;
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
    let options = login(host, policy.port, policy.user.as_ref().as_ref(), value, trusted);
    let open = || Connection::open(options.clone());
    let login = open.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| error.is_boot_transient() || matches!(error, SshError::Login { partial: false, .. }));
    Ok(timeout_at(deadline, login).await.map_err(|error| unsupported(machine, format!("SSH after first boot {error}")))??)
}

pub(super) async fn initialized(machine: &Machine, mut connection: Connection, claim: &mut Claim<'_>, deadline: Instant) -> Result<Connection, DeploymentError> {
    let allocation = claim.state().servers.get(machine.id.name());
    let operation = allocation.and_then(|held| held.operation.clone());
    let pending = machine.provisioning().is_some() && operation.as_ref().and_then(|id| claim.state().journal().get(id)).and_then(Operation::outcome) != Some(&OperationOutcome::Applied);
    if !pending {
        return Ok(connection);
    }

    let status = wait_cloud_init(&mut connection, deadline.saturating_duration_since(Instant::now())).await.map_err(DriverError::from)?;
    if let CloudInit::Degraded { detail } = status {
        tracing::warn!(machine = %machine.id, %detail, "cloud-init completed with warnings");
    }
    match operation {
        Some(operation) => claim.finish(&operation, OperationOutcome::Applied, Timestamp::now()).await?,
        None => {
            claim.update(|state| {
                if let Some(allocation) = state.servers.get_mut(machine.id.name()) {
                    allocation.action = None;
                }
                Ok::<_, StateFailure>(())
            }).await?;
        }
    }
    Ok(connection)
}
