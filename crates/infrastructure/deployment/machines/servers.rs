use core::time::Duration;

use backon::{ExponentialBuilder, Retryable};
use serde_json::Value;
use zirbana::machine::{Capacity, Machine, Retirement};
use zirbana::names::Name;
use zirbana::reference::{Address, Origin};
use zirbana_accounts::{Identity, Lookup, Observation, Provider, Recorded, Supplier};
use zirbana_compute::machines::{self, BootDisk, Change, NetworkAttachment, Power, PowerState};
use zirbana_machine::cloud_init::{CloudInit, wait};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_ssh::SshError;
use zirbana_state::StateFailure;

use crate::DeploymentError;
use crate::accounts::compute::{ComputeAccount, is_ordered, launch, provider, retention, size};
use crate::accounts::{AccountError, Accounts};
use crate::inventory::Provision;
use crate::machines::connections::{Connections, address, login_key};
use crate::state::{Claim, Snapshot, object};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SCOPE: &str = "scope";

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, thiserror::Error)]
enum BootError {
    #[error("the server does not answer yet")]
    Early,
    #[error(transparent)]
    Refused(#[from] DeploymentError),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

pub(crate) async fn observe(connections: &Connections<'_>, machine: &Machine, state: &Snapshot) -> Result<Access, DeploymentError> {
    let (held, accounts) = (allocated(machine, state)?, connections.accounts);
    match (&machine.capacity, &machine.origin, held) {
        (Capacity::Ssh(_), _, None) => Ok(Access { instance: None, connection: connections.open(machine, state).await.map(Some), provision: None }),
        (Capacity::Ssh(_), _, Some(_)) => Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")),
        (_, origin @ (Origin::Existing(id) | Origin::Adopt(id)), held) => {
            let instance = located(accounts, &machine.capacity, id).await?;
            let (is_managed, is_sized) = (matches!(origin, Origin::Adopt(_)), fits(&machine.capacity, &instance));
            (is_managed || is_sized).ok_or_else(|| unsupported(machine, format!("declared {}, found {}", machine.capacity, instance.observed)))?;
            held.as_ref().map_or(Ok(()), |held| same(machine, held, &instance))?;
            let provision = match (is_sized, held) {
                _ if !is_managed => None,
                (false, _) => Some(Provision::Resize),
                (true, None) => Some(Provision::Adopt),
                (true, Some(_)) => (!is_running(&instance)).then_some(Provision::Initialize),
            };
            let connection = if is_managed && !is_running(&instance) { Ok(None) } else { connections.open_instance(machine, &instance, state).await.map(Some) };
            Ok(Access { instance: Some(instance), connection, provision })
        }
        (_, Origin::Create, None) => {
            launches(machine)?;
            let is_sent = state.record(&(&machine.id).into()).and_then(|record| record.open()).is_some_and(|request| request.receipt.is_some());
            Ok(Access { instance: None, connection: Ok(None), provision: Some(if is_sent { Provision::Initialize } else { Provision::Allocate }) })
        }
        (_, Origin::Create, Some(held)) => {
            let instance = compute(accounts, machine).await?.machines().require(&held).await?;
            let is_initialized = state.contents.hosts.contains_key(machine.id.name());
            let connection = if is_initialized { connections.open_instance(machine, &instance, state).await.map(Some) } else { Ok(None) };
            Ok(Access { instance: Some(instance), connection, provision: (!is_initialized).then_some(Provision::Initialize) })
        }
    }
}

pub(crate) async fn located(accounts: &Accounts, capacity: &Capacity, id: &str) -> Result<Observation<machines::Machine>, DeploymentError> {
    let account = accounts.compute(capacity, None).await?;
    account.machines().read(Lookup::Id(id)).await?.ok_or_else(|| AccountError::Unavailable { target: capacity.to_string(), missing: "the recorded machine" }.into())
}

fn allocated(machine: &Machine, state: &Snapshot) -> Result<Option<Recorded>, DeploymentError> {
    let address = Address::from(&machine.id);
    let scope = state.output::<Value>(&address, SCOPE)?;
    let is_here = scope.is_none_or(|scope| provider_scope(&machine.capacity).is_ok_and(|declared| declared == scope));
    is_here.ok_or_else(|| AccountError::Unavailable { target: machine.capacity.to_string(), missing: "the account or location of the recorded server" })?;
    state.held(&address)
}

async fn compute(accounts: &Accounts, machine: &Machine) -> Result<ComputeAccount, AccountError> { accounts.compute(&machine.capacity, machine.origin.id()).await }

fn launches(machine: &Machine) -> Result<(), DeploymentError> {
    machine.capacity.launches().ok_or_else(|| unsupported(machine, "state the image a new server launches from, or the ID of an existing one as `existing` or `adopt`"))
}

fn same(machine: &Machine, held: &Recorded, found: &Observation<machines::Machine>) -> Result<(), DeploymentError> {
    let provider = provider(&machine.capacity).unwrap_or(Provider::Aws);
    found.is(provider, &held.identity).ok_or_else(|| unsupported(machine, format!("the provider instance changed to {}", found.identity.immutable)))
}

fn fits(capacity: &Capacity, instance: &Observation<machines::Machine>) -> bool { size(capacity).zip(provider(capacity)).is_some_and(|(size, provider)| size.matches(&instance.observed, provider)) }

fn is_running(instance: &Observation<machines::Machine>) -> bool { instance.observed.power == PowerState::Running }

pub(crate) fn unsupported(machine: &Machine, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: machine.id.name().clone(), reason: reason.into() } }

pub(crate) fn provider_scope(capacity: &Capacity) -> Result<Value, serde_json::Error> { serde_json::to_value(capacity.provider_scope()) }

// --- [LIFECYCLE]

pub(crate) fn work(machine: &Machine) -> Result<Value, serde_json::Error> {
    let login = machine.server_connection().map(|login| (login.user, login.private));
    Ok(serde_json::json!({ "capacity": serde_json::to_value(&machine.capacity)?, "origin": serde_json::to_value(&machine.origin)?, "login": serde_json::to_value(login)? }))
}

pub(crate) async fn converge(
    connections: &Connections<'_>,
    machine: &Machine,
    attachment: Option<&NetworkAttachment>,
    step: &mut Step<'_, Address, DeploymentError>,
    state: &Snapshot,
) -> Result<Outputs, DeploymentError> {
    let held = allocated(machine, state)?;
    if matches!(machine.capacity, Capacity::Ssh(_)) {
        return if held.is_some() { Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")) } else { Ok(Outputs::default()) };
    }
    let account = compute(connections.accounts, machine).await?;
    let machines = account.machines();
    let held = match (&machine.origin, held) {
        (Origin::Existing(id), _) => Recorded { identity: located(connections.accounts, &machine.capacity, id).await?.identity, owner: None },
        (Origin::Adopt(id), held) => {
            let adopted = usize::from(held.is_none());
            let held = match held {
                Some(held) => held,
                None => {
                    let found = located(connections.accounts, &machine.capacity, id).await?;
                    Recorded { identity: step.adopt(machines, &found.identity).await?.identity, owner: Some(step.request.id) }
                }
            };
            let found = machines.require(&held).await?;
            let size = size(&machine.capacity).filter(|_| !fits(&machine.capacity, &found) || step.reached() > adopted);
            if let Some(size) = &size {
                (!is_ordered(&machine.capacity)).ok_or_else(|| unsupported(machine, "this provider needs a separate resize or billing request"))?;
                step.change(machines, &held, Change::Power(Power::Off), Some(Change::Power(Power::Cut))).await?;
                step.change(machines, &held, Change::Resize(size), None).await?;
            }
            if size.is_some() || !is_running(&found) {
                step.change(machines, &held, Change::Power(Power::On), None).await?;
            }
            held
        }
        (Origin::Create, Some(held)) => {
            machines.require(&held).await?;
            held
        }
        (Origin::Create, None) => {
            launches(machine)?;
            let public = login_key(&connections.login(machine).await?).to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
            let label = format!("{}.{}", machine.id.name(), connections.project);
            let (size, launch) = size(&machine.capacity)
                .zip(machine.server_connection().and_then(|login| launch(&machine.capacity, &login)))
                .ok_or_else(|| unsupported(machine, "there is no server creation request"))?;
            let request = machines::Request { name: &label, size: &size, boot: BootDisk::default(), network: attachment, public_key: &public, launch: &launch };
            Recorded { identity: step.create(machines, request).await?.identity, owner: Some(step.request.id) }
        }
    };
    Ok(object(&held)?.with(SCOPE, &provider_scope(&machine.capacity)?)?)
}

pub(crate) async fn retire(accounts: &Accounts, request: &Retirement, held: &Recorded, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let account = accounts.compute(&request.capacity, None).await?;
    let machines = account.machines();
    if standing(machines, held).await?.is_some() {
        step.change(machines, held, Change::Power(Power::Off), Some(Change::Power(Power::Cut))).await?;
        step.change(machines, held, Change::Retain(retention(request.storage)), None).await?;
    }
    step.remove(machines, held).await?;
    Ok(Outputs::default())
}

pub(crate) async fn standing(machines: &dyn Supplier<machines::Machine>, held: &Recorded) -> Result<Option<Observation<machines::Machine>>, DeploymentError> {
    let found = machines.read(Lookup::Id(&held.identity.id)).await?.filter(|found| found.observed.power != PowerState::Deleted);
    let is_same = found.as_ref().is_none_or(|found| found.is(machines.provider(), &held.identity));
    Ok(is_same.then_some(found).ok_or_else(|| AccountError::Unavailable { target: held.identity.id.clone(), missing: "the recorded machine" })?)
}

pub(crate) async fn record_host(claim: &Claim, name: &Name, host_key: String) -> Result<(), StateFailure> {
    claim
        .update(|state| {
            state.contents.hosts.insert(name.clone(), host_key);
            Ok(())
        })
        .await
}

// --- [FIRST_LOGIN]

async fn answered<T>(read: impl AsyncFn() -> Result<T, BootError>) -> Result<T, DeploymentError> {
    let retry = (async || read().await).retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(|error| matches!(error, BootError::Early));
    retry.await.map_err(|error| match error {
        BootError::Refused(source) => source,
        BootError::Early => DeploymentError::Reported(error.to_string()),
    })
}

pub(crate) async fn first_login(connections: &Connections<'_>, machine: &Machine, state: &Snapshot) -> Result<zirbana_ssh::Client, DeploymentError> {
    let policy = machine.server_connection().ok_or_else(|| unsupported(machine, "the provider server has no SSH connection policy"))?;
    let held = allocated(machine, state)?.ok_or_else(|| unsupported(machine, "the server is awaiting provisioning"))?;
    let Identity { id, .. } = &held.identity;
    let addressed = answered(async || {
        let current = located(connections.accounts, &machine.capacity, id).await?;
        same(machine, &held, &current)?;
        address(&policy, &current.observed).map(|_| current).ok_or(BootError::Early)
    })
    .await?;
    let is_early = |error: &DeploymentError| matches!(error, DeploymentError::Ssh(error) if error.is_retryable() || matches!(error, SshError::Login { partial: false, .. }));
    Box::pin(answered(async || match connections.open_instance(machine, &addressed, state).await {
        Err(error) if is_early(&error) => {
            tracing::debug!(machine = %machine.id, %error, "the server does not accept a login yet");
            Err(BootError::Early)
        }
        opened => Ok(opened?),
    }))
    .await
}

pub(crate) async fn initialized(machine: &Machine, connection: zirbana_ssh::Client, state: &Snapshot, within: Duration) -> Result<zirbana_ssh::Client, DeploymentError> {
    if !machine.capacity.launches() || state.contents.hosts.contains_key(machine.id.name()) {
        return Ok(connection);
    }
    let mut host = zirbana_machine::Machine::from(connection);
    if let CloudInit::Degraded { detail } = wait(&mut host, within).await? {
        tracing::warn!(machine = %machine.id, %detail, "cloud-init completed with warnings");
    }
    Ok(host.into_client().ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotConnected))?)
}
