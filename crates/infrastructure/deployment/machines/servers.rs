use core::time::Duration;

use futures::future::OptionFuture;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::machine::{Capacity, Connection, Machine, Reach, ServerConnection, Ssh, StorageDisposition};
use zirbana::names::Name;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{ObjectReference, Observation, Supplier};
use zirbana_compute::machines::{self, BootDisk, Change, NetworkAttachment, Power, PowerState};
use zirbana_machine::cloud_init::{CloudInit, wait};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Request;
use zirbana_ssh::{SshError, wait_for_login};

use crate::accounts::Accounts;
use crate::accounts::compute::{capabilities, kind, launch, provider, retention, size};
use crate::accounts::suppliers::{Identities, obtain, unsupported_by};
use crate::machines::aliases::Aliases;
use crate::machines::connections::Connections;
use crate::plan::inventory::Provision;
use crate::state::{OBJECT, Snapshot, object};
use crate::{DeploymentError, changes};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub(crate) struct Order {
    pub(crate) capacity: Capacity,
    #[serde(default)]
    origin: Origin,
    login: Option<ServerConnection>,
    boot: Option<zirbana::machine::BootDisk>,
}

impl From<&Machine> for Order {
    fn from(machine: &Machine) -> Self { Self { capacity: machine.capacity.clone(), origin: machine.origin.clone(), login: machine.server(), boot: machine.boot.clone() } }
}

impl Order {
    pub(crate) fn recorded(request: &Request<Address>) -> Result<Option<Self>, DeploymentError> { Ok(serde_path_to_error::deserialize(&request.work)?) }

    fn machine(self, declared: &Machine) -> Machine {
        let connection = match self.login {
            Some(ServerConnection { user, port, private }) => Connection { user: Some(user), port: Some(port), private, ..declared.connection.clone() },
            None => declared.connection.clone(),
        };
        Machine { capacity: self.capacity, connection, boot: self.boot, ..declared.clone() }
    }

    fn require(&self, declared: &Machine) -> Result<(), DeploymentError> {
        (self.capacity.provider_scope() == declared.capacity.provider_scope())
            .ok_or_else(|| unsupported(declared, format!("its server is recorded as {}, in another account or location than declared. Retire that server first", self.capacity)))?;
        let launches = match declared.reach() {
            Reach::Created(login) => launch(&self.capacity, &login).zip(launch(&declared.capacity, &login)),
            Reach::Direct(..) | Reach::Found(_) | Reach::Priced => None,
        };
        launches
            .is_none_or(|(ordered, next)| ordered.is_same(next.as_ref()))
            .ok_or_else(|| unsupported(declared, "its launch settings took effect when the server was ordered. Restore the recorded ones or declare another machine"))?;
        (self.boot == declared.boot).ok_or_else(|| unsupported(declared, "its boot disk was set when the server was ordered. Restore the recorded `boot` or declare another machine"))
    }
}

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
    let allocation = allocation(machine, state)?;
    match (machine.reach(), connections.server(machine, state.into()).await?) {
        (Reach::Direct(..), _) => Ok(Access { connection: connections.client(machine, state).await.map(Some), .. }),
        (Reach::Created(_) | Reach::Found(_) | Reach::Priced, None) => {
            let order = state.record(&(&machine.id).into()).and_then(|record| record.open());
            Ok(Access { connection: Ok(None), provision: Some(order.map_or(Provision::Allocate, |_| Provision::Initialize)), .. })
        }
        (Reach::Created(_) | Reach::Found(_) | Reach::Priced, Some(server)) => {
            let accepts_login = matches!(machine.origin, Origin::Existing(_)) || server.observed.power == PowerState::Running && !awaits_first_login(machine, state);
            let (provision, connection) = match outstanding(connections, machine, allocation.as_ref(), &server, state).await {
                Ok(provision) => (provision, OptionFuture::from(accepts_login.then(|| connections.open_server(machine, &server, state))).await.transpose()),
                Err(error) => (None, Err(error)),
            };
            Ok(Access { instance: Some(server), connection, provision })
        }
    }
}

fn allocation(machine: &Machine, state: &Snapshot) -> Result<Option<ObjectReference>, DeploymentError> {
    let address = Address::from(&machine.id);
    let allocation = state.acquired(&address, &machine.origin, provider(&machine.capacity))?;
    let request = allocation.as_ref().filter(|allocation| allocation.owner.is_some()).and_then(|_| state.record(&address)?.current.as_ref());
    request.map(Order::recorded).transpose()?.flatten().map_or(Ok(()), |order| order.require(machine))?;
    Ok(allocation)
}

fn awaits_first_login(machine: &Machine, state: &Snapshot) -> bool { matches!(machine.reach(), Reach::Created(_)) && !state.hosts.contains_key(machine.id.name()) }

async fn outstanding(
    connections: &Connections<'_>,
    machine: &Machine,
    allocation: Option<&ObjectReference>,
    Observation { identity, observed, .. }: &Observation<machines::Machine>,
    state: &Snapshot,
) -> Result<Option<Provision>, DeploymentError> {
    let is_sized = size(&machine.capacity).zip(provider(&machine.capacity)).is_some_and(|(size, provider)| size.matches(observed, provider));
    match (&machine.origin, is_sized, observed.power) {
        (Origin::Existing(_), true, _) => Ok(None),
        (Origin::Existing(_), false, _) => Err(unsupported(machine, format!("declared {}, found {observed}", machine.capacity))),
        (_, _, PowerState::Deleting | PowerState::Deleted | PowerState::Unknown) => Err(unsupported(machine, format!("server {} is {}", identity.id, observed.state))),
        (_, false, _) if observed.size.is_none() => Err(unsupported(
            machine,
            format!("declared {}, found {observed}. Its provider did not report the present size, so the two cannot be compared. Repeat the command once it does", machine.capacity),
        )),
        (_, false, _) if capabilities(&machine.capacity).is_some_and(|supplier| !supplier.resizes) =>
            Err(unsupported(machine, format!("declared {}, found {observed}. Its provider sells another size as an order of its own. Place it there, or declare the present size", machine.capacity))),
        (_, false, PowerState::Stopped) => Ok(Some(Provision::Resize)),
        (_, false, _) if observed.ephemeral_data => Err(unsupported(
            machine,
            format!(
                "declared {}, found {observed}. Resizing stops server {}, which can discard its local storage. Stop it after preserving that data, or declare the present size",
                machine.capacity, identity.id
            ),
        )),
        (_, false, _) => {
            let object = allocation.cloned().unwrap_or_else(|| ObjectReference { identity: identity.clone(), owner: None, account: None, scope: None });
            Aliases::read(connections, state).await?.exclusive(machine.id.name(), &machine.capacity, &object)?;
            Ok(Some(Provision::Resize))
        }
        (_, true, _) if allocation.is_none() => Ok(Some(Provision::Adopt)),
        (_, true, PowerState::Running) => Ok(awaits_first_login(machine, state).then_some(Provision::Initialize)),
        (_, true, PowerState::Starting | PowerState::Stopping | PowerState::Halted | PowerState::Stopped | PowerState::Suspended) => Ok(Some(Provision::Start)),
    }
}

pub(crate) fn unsupported(machine: &Machine, reason: impl Into<String>) -> DeploymentError { unsupported_by(machine.id.name(), reason) }

// --- [LIFECYCLE]

pub(crate) async fn converge(
    connections: &Connections<'_>,
    machine: &Machine,
    attachment: impl FnOnce(Identities<'_>) -> Result<Option<NetworkAttachment>, DeploymentError>,
    step: &mut Step<'_, Address, DeploymentError>,
    state: &Snapshot,
) -> Result<Outputs, DeploymentError> {
    let machine = &Order::recorded(&step.request)?.map_or_else(|| machine.clone(), |order| order.machine(machine));
    let allocation = allocation(machine, state)?;
    let account = connections.accounts(machine).await?.compute(&machine.capacity, machine.origin.id()).await?;
    let (machines, size) = (account.machines(), size(&machine.capacity).ok_or_else(|| unsupported(machine, "no provider supplies it"))?);
    let create = async |ordering: &mut Step<'_, Address, DeploymentError>| {
        let attachment = attachment(Identities::of(state, ordering))?;
        let ordered = machine.server().and_then(|login| Some((launch(&machine.capacity, &login)?, login)));
        let (launch, login) = ordered.ok_or_else(|| unsupported(machine, "state the image a new server launches from, or the ID of an existing one as `existing` or `adopt`"))?;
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
    let (held, server) = obtain(machines, &machine.origin, allocation, step, create).await?;
    let ordering = usize::from(held.owner == Some(step.request.id));
    let due = match step.supplier_call()? {
        Some(call) if call > ordering => Some(Provision::Resize),
        Some(_) | None => outstanding(connections, machine, Some(&held), &server, state).await?,
    };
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
    object(step, &held, &machine.origin)
}

pub(crate) async fn retire(
    accounts: &Accounts,
    capacity: &Capacity,
    storage: StorageDisposition,
    held: &ObjectReference,
    step: &mut Step<'_, Address, DeploymentError>,
) -> Result<Outputs, DeploymentError> {
    let account = accounts.compute(capacity, Some(&held.identity.id)).await?;
    let machines = account.machines();
    let removed = Outputs::default().with(OBJECT, held)?;
    let Some(server) = current(machines, held).await? else { return Ok(removed) };
    if server.observed.removal == machines::Removal::Stopped {
        step.change(machines, held, Change::Power(Power::Off), Some(Change::Power(Power::Cut))).await?;
    }
    step.change(machines, held, Change::Retain(retention(storage)), None).await?;
    step.remove(machines, held).await?;
    Ok(match server.observed.removal {
        machines::Removal::TermEnd => Outputs::default(),
        machines::Removal::Stopped | machines::Removal::Running => removed,
    })
}

pub(crate) async fn current(machines: &dyn Supplier<machines::Machine>, held: &ObjectReference) -> Result<Option<Observation<machines::Machine>>, DeploymentError> {
    Ok(machines.recorded(held).await?.filter(|found| found.observed.power != PowerState::Deleted))
}

// --- [FIRST_LOGIN]

pub(crate) async fn first_login(connections: &Connections<'_>, machine: &Machine, identities: Identities<'_>) -> Result<zirbana_ssh::Client, DeploymentError> {
    let is_booting = awaits_first_login(machine, identities.state);
    let limit = changes::operation_timeout(&changes::machine_address(machine.id.name(), Some(Segment::Runtime)));
    let is_early = |error: &DeploymentError| {
        let cause: &DeploymentError = if let DeploymentError::Shared(cause) = error { cause } else { error };
        match cause {
            DeploymentError::Ssh(SshError::Login { partial: false, .. }) => is_booting,
            DeploymentError::Ssh(failure) => failure.is_retryable(),
            _ => false,
        }
    };
    Box::pin(wait_for_login(limit, || connections.open(machine, identities), is_early)).await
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
