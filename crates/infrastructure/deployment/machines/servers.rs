use core::{iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use backon::{ExponentialBuilder, Retryable};
use futures::future::OptionFuture;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana::machine::{Capacity, Connection, Machine, Reach, Ssh, StorageDisposition};
use zirbana::names::{Name, UserName};
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{Lookup, Observation, Recorded, Refusal, Supplier};
use zirbana_compute::machines::{self, BootDisk, Change, Power, PowerState};
use zirbana_machine::cloud_init::{CloudInit, wait};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_ssh::SshError;
use zirbana_state::StateFailure;

use crate::accounts::Accounts;
use crate::accounts::compute::{kind, launch, provider, retention, size};
use crate::inventory::Provision;
use crate::machines::connections::{Connections, login};
use crate::network::Topology;
use crate::state::{Claim, OBJECT, Snapshot, object};
use crate::suppliers::{Identities, obtain, unsupported_by};
use crate::{DeploymentError, changes};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SCOPE: &str = "scope";

// --- [TYPES] ---------------------------------------------------------------------------

#[expect(unevaluated_default_field_value, reason = "the default is the same for every connection")]
pub(crate) struct Access<Connection = zirbana_ssh::Client> {
    pub(crate) instance: Option<Observation<machines::Machine>> = None,
    pub(crate) connection: Result<Option<Connection>, DeploymentError>,
    pub(crate) provision: Option<Provision> = None,
}

impl Access {
    pub(crate) fn connected(self, target: &Name) -> Result<zirbana_ssh::Client, DeploymentError> {
        self.connection?.ok_or_else(|| unsupported_by(target, format!("its server takes no login yet. The next `apply` is to {}", self.provision.iter().format(""))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

pub(crate) async fn observe(connections: &Connections<'_>, machine: &Machine, state: &Snapshot) -> Result<Access, DeploymentError> {
    let held = allocated(machine, state)?;
    match (&machine.capacity, held.as_ref().map(|held| held.identity.id.as_str()).or(machine.origin.id())) {
        (Capacity::Ssh(_), _) => Ok(Access { connection: connections.open(machine, state.into()).await.map(Some), .. }),
        (_, None) => {
            let is_sent = state.record(&(&machine.id).into()).and_then(|record| record.open()).is_some_and(|request| request.receipt.is_some());
            Ok(Access { connection: Ok(None), provision: Some(if is_sent { Provision::Initialize } else { Provision::Allocate }), .. })
        }
        (capacity, Some(id)) => {
            let instance = located(connections.accounts(machine).await?, capacity, id, held.as_ref()).await?;
            let provision = match outstanding(machine, held.as_ref(), &instance, state) {
                Ok(provision) => provision,
                Err(error) => return Ok(Access { instance: Some(instance), connection: Err(error), .. }),
            };
            let is_open = matches!(machine.origin, Origin::Existing(_)) || instance.observed.power == PowerState::Running && !awaits_first_login(machine, state);
            let connection = OptionFuture::from(is_open.then(|| connections.open_instance(machine, &instance, state.into()))).await.transpose();
            Ok(Access { instance: Some(instance), connection, provision })
        }
    }
}

pub(crate) async fn located(accounts: &Accounts, capacity: &Capacity, id: &str, held: Option<&Recorded>) -> Result<Observation<machines::Machine>, DeploymentError> {
    let account = accounts.compute(capacity, None).await?;
    let machines = account.machines();
    Ok(match held {
        Some(held) => machines.require(held).await?,
        None => machines.read(Lookup::Id(id)).await?.ok_or_else(|| machines.provider().refuse(id, Refusal::Absent))?,
    })
}

fn allocated(machine: &Machine, state: &Snapshot) -> Result<Option<Recorded>, DeploymentError> {
    let address = Address::from(&machine.id);
    let held = state.acquired(&address, &machine.origin, provider(&machine.capacity))?;
    let managed = held.as_ref().filter(|held| held.owner.is_some()).and_then(|_| state.record(&address)?.standing.as_ref().map(|request| &request.work));
    managed.and_then(|work| work.get("capacity")).map(serde_path_to_error::deserialize).transpose()?.map_or(Ok(()), |recorded| retains(machine, &recorded))?;
    let boot = managed.and_then(|work| work.get("boot")).map(serde_path_to_error::deserialize).transpose()?.flatten();
    (managed.is_none() || machine.boot == boot).ok_or_else(|| unsupported(machine, "its boot disk was set when the server was ordered. Restore the recorded `boot` or declare another machine"))?;
    Ok(held)
}

fn retains(machine: &Machine, recorded: &Capacity) -> Result<(), DeploymentError> {
    let is_here = recorded.provider_scope() == machine.capacity.provider_scope();
    is_here.ok_or_else(|| unsupported(machine, format!("its server is recorded as {recorded}, in another account or location than declared. Retire that server first")))?;
    let Reach::Created(login) = machine.reach() else { return Ok(()) };
    let Some(former) = launch(recorded, &login) else { return Ok(()) };
    let is_kept = |next: &Capacity| launch(next, &login).is_some_and(|next| next.is_same(former.as_ref()));
    let stated = |capacity: &Capacity| BTreeMap::<String, BTreeMap<String, Value>>::deserialize(serde_json::to_value(capacity)?);
    let (held, wanted) = (stated(recorded)?, stated(&machine.capacity)?);
    let fixed = iter::zip(&held, &wanted).flat_map(|((kind, held), (_, wanted))| {
        held.keys().chain(wanted.keys()).unique().filter_map(move |option| {
            let changed = held.iter().filter(|(name, _)| *name != option).chain(wanted.get_key_value(option)).collect::<BTreeMap<_, _>>();
            let changed = Capacity::deserialize(json!({ kind.as_str(): changed }));
            changed.map(|changed| (!is_kept(&changed)).then_some(option)).transpose()
        })
    });
    let fixed = fixed.collect::<Result<Vec<_>, _>>()?;
    fixed.is_empty().ok_or_else(|| {
        unsupported(machine, format!("{} took effect when its server was ordered and cannot change on it. Restore the former value or declare another machine", fixed.iter().format(", ")))
    })
}

fn awaits_first_login(machine: &Machine, state: &Snapshot) -> bool { matches!(machine.reach(), Reach::Created(_)) && !state.hosts.contains_key(machine.id.name()) }

fn outstanding(machine: &Machine, held: Option<&Recorded>, Observation { identity, observed, .. }: &Observation<machines::Machine>, state: &Snapshot) -> Result<Option<Provision>, DeploymentError> {
    let is_sized = size(&machine.capacity).zip(provider(&machine.capacity)).is_some_and(|(size, provider)| size.matches(observed, provider));
    match (&machine.origin, is_sized, observed.power) {
        (Origin::Existing(_), true, _) => Ok(None),
        (Origin::Existing(_), false, _) => Err(unsupported(machine, format!("declared {}, found {observed}", machine.capacity))),
        (_, _, PowerState::Deleting | PowerState::Deleted | PowerState::Unknown) => Err(unsupported(machine, format!("server {} is {}", identity.id, observed.state))),
        (_, false, _) if matches!(machine.capacity, Capacity::Hostinger(_)) =>
            Err(unsupported(machine, format!("declared {}, found {observed}. Its provider sells another size as an order of its own. Place it there, or declare the present size", machine.capacity))),
        (_, false, _) => Ok(Some(Provision::Resize)),
        (_, true, _) if held.is_none() => Ok(Some(Provision::Adopt)),
        (_, true, PowerState::Running) => Ok(awaits_first_login(machine, state).then_some(Provision::Initialize)),
        (_, true, PowerState::Starting | PowerState::Stopping | PowerState::Halted | PowerState::Stopped | PowerState::Suspended) => Ok(Some(Provision::Start)),
    }
}

pub(crate) fn unsupported(machine: &Machine, reason: impl Into<String>) -> DeploymentError { unsupported_by(machine.id.name(), reason) }

pub(crate) fn provider_scope(capacity: &Capacity) -> Result<Value, serde_json::Error> { serde_json::to_value(capacity.provider_scope()) }

// --- [LIFECYCLE]

pub(crate) fn work(machine: &Machine) -> Result<Value, serde_json::Error> {
    let login = login(machine).ok().map(|login| (login.user, login.port, login.private));
    Ok(json!({
        "capacity": serde_json::to_value(&machine.capacity)?,
        "origin": serde_json::to_value(&machine.origin)?,
        "login": serde_json::to_value(login)?,
        "boot": serde_json::to_value(&machine.boot)?,
    }))
}

pub(crate) async fn converge(
    connections: &Connections<'_>,
    machine: &Machine,
    topology: &Topology<'_>,
    step: &mut Step<'_, Address, DeploymentError>,
    state: &Snapshot,
) -> Result<Outputs, DeploymentError> {
    let ordered = step.request.work.get("capacity").map(serde_path_to_error::deserialize).transpose()?;
    let boot = step.request.work.get("boot").map(serde_path_to_error::deserialize).transpose()?.flatten();
    let entered = step.request.work.get("login").map(serde_path_to_error::deserialize::<_, Option<(UserName, NonZero<u16>, Option<bool>)>>).transpose()?.flatten();
    let connection = entered.map_or_else(|| machine.connection.clone(), |(user, port, private)| Connection { user: Some(user), port: Some(port), private, ..machine.connection.clone() });
    let machine = &Machine { capacity: ordered.unwrap_or_else(|| machine.capacity.clone()), connection, boot, ..machine.clone() };
    let held = allocated(machine, state)?;
    let account = connections.accounts(machine).await?.compute(&machine.capacity, machine.origin.id()).await?;
    let (machines, size) = (account.machines(), size(&machine.capacity).ok_or_else(|| unsupported(machine, "no provider supplies it"))?);
    let create = async |ordering: &mut Step<'_, Address, DeploymentError>| {
        let (attachment, login) = (topology.attachment(&machine.id, Identities::of(state, ordering))?, login(machine)?);
        let launch = launch(&machine.capacity, &login);
        let launch = launch.ok_or_else(|| unsupported(machine, "state the image a new server launches from, or the ID of an existing one as `existing` or `adopt`"))?;
        let public = connections.public_key(machine, state).await?;
        let label = format!("{}.{}", machine.id.name(), connections.project);
        let disk_kind = machine.boot.as_ref().and_then(|disk| disk.kind.as_ref()).map(kind);
        let request = machines::Request {
            name: &label,
            size: &size,
            boot: BootDisk { bytes: machine.boot.as_ref().map(|disk| disk.size.0), kind: disk_kind.as_ref() },
            network: attachment.as_ref(),
            public_key: &public,
            port: Some(login.port).filter(|port| *port != Ssh::default_port()),
            launch: launch.as_ref(),
        };
        Ok(ordering.create(machines, request).await?)
    };
    let (held, found) = obtain(machines, &machine.origin, held, step, create).await?;
    let is_resizing = step.supplier_call()?.is_some_and(|call| call > usize::from(held.owner == Some(step.request.id)));
    let due = if is_resizing { Some(Provision::Resize) } else { outstanding(machine, Some(&held), &found, state)? };
    match due {
        Some(Provision::Resize) => {
            step.change(machines, &held, Change::Power(Power::Off), Some(Change::Power(Power::Cut))).await?;
            match step.change(machines, &held, Change::Resize(&size), None).await.map(drop).map_err(DeploymentError::from) {
                Err(unsettled) if step.request.outcome.is_none() => return Err(unsettled),
                resized => {
                    let started = step.change(machines, &held, Change::Power(Power::On), None).await;
                    DeploymentError::cleaned(resized, started.map(drop).map_err(DeploymentError::from))?;
                }
            }
        }
        Some(Provision::Start) => drop(step.change(machines, &held, Change::Power(Power::On), None).await?),
        Some(Provision::Allocate | Provision::Initialize | Provision::Adopt) | None => (),
    }
    Ok(object(step, &held, &machine.origin)?.with(SCOPE, &machine.capacity.provider_scope())?)
}

pub(crate) async fn retire(accounts: &Accounts, capacity: &Capacity, storage: StorageDisposition, held: &Recorded, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let account = accounts.compute(capacity, Some(&held.identity.id)).await?;
    let machines = account.machines();
    let found = standing(machines, held).await?;
    if let Some(found) = &found {
        if found.observed.removal == machines::Removal::Stopped {
            step.change(machines, held, Change::Power(Power::Off), Some(Change::Power(Power::Cut))).await?;
        }
        step.change(machines, held, Change::Retain(retention(storage)), None).await?;
        step.remove(machines, held).await?;
    }
    Ok(match found {
        Some(found) if found.observed.removal == machines::Removal::TermEnd => Outputs::default(),
        _ => Outputs::default().with(OBJECT, held)?,
    })
}

pub(crate) async fn standing(machines: &dyn Supplier<machines::Machine>, held: &Recorded) -> Result<Option<Observation<machines::Machine>>, DeploymentError> {
    Ok(machines.recorded(held).await?.filter(|found| found.observed.power != PowerState::Deleted))
}

pub(crate) async fn record_host(claim: &Claim, name: &Name, host_key: String) -> Result<(), StateFailure> { claim.update(|state| Ok(state.hosts.insert(name.clone(), host_key))).await.map(drop) }

// --- [FIRST_LOGIN]

pub(crate) async fn first_login(connections: &Connections<'_>, machine: &Machine, identities: Identities<'_>) -> Result<zirbana_ssh::Client, DeploymentError> {
    let is_booting = awaits_first_login(machine, identities.state);
    let end = Instant::now() + changes::operation_timeout(&changes::machine_address(machine.id.name(), Some(Segment::Runtime)));
    let is_early = |error: &DeploymentError| match error {
        DeploymentError::Ssh(SshError::Login { partial: false, .. }) => is_booting,
        DeploymentError::Ssh(error) => error.is_retryable(),
        _ => false,
    };
    let opened = (|| connections.open(machine, identities))
        .retry(ExponentialBuilder::default().with_jitter().with_max_delay(Duration::from_secs(15)).without_max_times())
        .when(is_early)
        .adjust(|_, wait| Some(wait?.min(end.saturating_duration_since(Instant::now()))).filter(|left| !left.is_zero()))
        .notify(|error, _| tracing::debug!(machine = %machine.id, %error, "the server does not accept a login yet"));
    Box::pin(opened).await
}

pub(crate) async fn initialized(machine: &Machine, connection: zirbana_ssh::Client, state: &Snapshot, within: Duration) -> Result<zirbana_ssh::Client, DeploymentError> {
    if !awaits_first_login(machine, state) {
        return Ok(connection);
    }
    let mut host = zirbana_machine::Machine::from(connection);
    match wait(&mut host, within).await? {
        CloudInit::Absent | CloudInit::Complete => (),
        CloudInit::Disabled { detail } => tracing::warn!(machine = %machine.id, %detail, "cloud-init is off, so the machine applied no user data"),
        CloudInit::Degraded { detail } => tracing::warn!(machine = %machine.id, %detail, "cloud-init completed with warnings"),
    }
    Ok(host.into_client()?)
}
