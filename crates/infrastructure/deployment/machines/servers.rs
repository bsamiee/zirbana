use std::collections::BTreeMap;

use futures::future::{OptionFuture, join_all};
use itertools::{Itertools, izip};
use serde_json::json;
use tokio::time::Instant;
use zirbana::machine::{Capacity, Connection, Machine, Reach, Retirement, ServerConnection, Ssh, StorageDisposition};
use zirbana::names::Name;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{Lookup, ObjectReference, Observation, ProviderError, Refusal, Supplier, is_same};
use zirbana_compute::machines::{self, BootDisk, Change, Lifecycle, NetworkAttachment, Power, PowerState};
use zirbana_machine::cloud_init::{CloudInit, wait};
use zirbana_provisioning::errors::{ChangeError, Fault};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::supplier;
use zirbana_ssh::{Client, wait_for_login};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::{kind, launch, provider, retention, size};
use crate::accounts::providers::Account;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::changes::{machine_address, operation_timeout};
use crate::errors::{refused, unsupported_by};
use crate::machines::aliases::Aliases;
use crate::machines::connections::Connections;
use crate::machines::hosts::Provision;
use crate::state::work::machines::{MachineOrder, RetiredMachine};
use crate::state::work::{Infrastructure, Resource, Settled, Supplied};
use crate::state::{Identities, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[expect(unevaluated_default_field_value, reason = "the default is the same for every connection")]
pub(crate) struct Access<Connection = Client> {
    pub(crate) instance: Option<Observation<machines::Machine>> = None,
    pub(crate) connection: Result<Option<Connection>, DeploymentError>,
    pub(crate) provision: Result<Option<Provision>, DeploymentError> = Ok(None),
}

impl Access {
    pub(crate) fn connected(self, target: &Name) -> Result<Client, DeploymentError> {
        let provision = self.provision?;
        self.connection?.ok_or_else(|| unsupported_by(target, format!("its server takes no login yet. The next `apply` is to {}", provision.iter().format(""))))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn is_ordered(machine: &Machine) -> bool { matches!((&machine.origin, machine.reach()), (Origin::Create, Reach::Created(_))) }

pub(crate) fn unsupported(machine: &Machine, reason: impl Into<String>) -> DeploymentError { unsupported_by(machine.id.name(), reason) }

// --- [OBSERVATION]

pub(crate) async fn observe(connections: &Connections<'_>, machine: &Machine, state: &Snapshot) -> Result<Access, DeploymentError> {
    let allocation = allocation(machine, state)?;
    match (machine.reach(), connections.server(machine, state.into()).await?) {
        (Reach::Direct(..), _) => Ok(Access { connection: connections.client(machine, state).await.map(Some), .. }),
        (Reach::Created(_) | Reach::Found(_) | Reach::Priced, None) => {
            let order = state.record(&(&machine.id).into()).and_then(|record| record.open());
            Ok(Access { connection: Ok(None), provision: Ok(Some(order.map_or(Provision::Allocate, |_| Provision::Initialize))), .. })
        }
        (Reach::Created(_) | Reach::Found(_) | Reach::Priced, Some(server)) => {
            let accepts_login = matches!(machine.origin, Origin::Existing(_)) || server.observed.power == PowerState::Running && !awaits_first_login(machine, state);
            let provision = outstanding(connections, machine, allocation.as_ref(), &server, state).await;
            let connection = match &provision {
                Ok(_) if accepts_login => connections.open_server(machine, &server, state).await.map(Some),
                Ok(_) | Err(_) => Ok(None),
            };
            Ok(Access { instance: Some(server), connection, provision })
        }
    }
}

pub(crate) async fn current(machines: &dyn Supplier<machines::Machine>, held: &ObjectReference) -> Result<Option<Observation<machines::Machine>>, DeploymentError> {
    Ok(machines.recorded(held).await?.filter(|found| found.observed.power != PowerState::Deleted))
}

fn allocation(machine: &Machine, state: &Snapshot) -> Result<Option<ObjectReference>, DeploymentError> {
    let address = Address::from(&machine.id);
    let allocation = state.acquired(&address, &machine.origin, provider(&machine.capacity))?;
    let is_managed = allocation.as_ref().is_some_and(|allocation| allocation.owner.is_some());
    state.work(&address).and_then(MachineOrder::work).filter(|_| is_managed).map_or(Ok(()), |order| order.require(machine))?;
    Ok(allocation)
}

fn awaits_first_login(machine: &Machine, state: &Snapshot) -> bool { matches!(machine.reach(), Reach::Created(_)) && !state.hosts.contains_key(machine.id.name()) }

async fn outstanding(
    connections: &Connections<'_>,
    machine: &Machine,
    allocation: Option<&ObjectReference>,
    server: &Observation<machines::Machine>,
    state: &Snapshot,
) -> Result<Option<Provision>, DeploymentError> {
    let provision = provision(machine, allocation.is_some(), server, state)?;
    let is_stopping = provision == Some(Provision::Resize) && server.observed.power != PowerState::Stopped;
    let sharing = is_stopping.then(async || {
        let object = allocation.cloned().unwrap_or_else(|| ObjectReference::new::<machines::Machine>(server.identity.clone(), None));
        Aliases::read(connections, state).await?.exclusive(machine.id.name(), &machine.capacity, &object)
    });
    OptionFuture::from(sharing).await.transpose().map(|_| provision)
}

fn provision(machine: &Machine, is_acquired: bool, server: &Observation<machines::Machine>, state: &Snapshot) -> Result<Option<Provision>, DeploymentError> {
    let Observation { identity, observed, .. } = server;
    let declared = size(&machine.capacity).zip(provider(&machine.capacity));
    let is_sized = declared.as_ref().is_some_and(|(size, provider)| size.matches(observed, *provider));
    let refusal = declared.and_then(|(size, provider)| {
        let stopped = Observation { observed: machines::Machine { power: PowerState::Stopped, ..observed.clone() }, ..server.clone() };
        <machines::Machine as zirbana_accounts::Resource>::compare(&stopped, &Change::Resize(&size), provider, ()).refusal
    });
    let mismatch = || format!("declared {}, found {observed}", machine.capacity);
    match (&machine.origin, observed.power) {
        (Origin::Existing(_), _) => is_sized.ok_or_else(|| unsupported(machine, mismatch())).map(|()| None),
        (_, PowerState::Deleting | PowerState::Deleted | PowerState::Unknown) => Err(unsupported(machine, format!("server {} is {}", identity.id, observed.state))),
        _ if let Some(refusal) = refusal => Err(unsupported(machine, format!("{}, and {refusal}. Declare the present size to keep the server", mismatch()))),
        (_, power) if !is_sized && power != PowerState::Stopped && observed.lifecycle.loses_data_when_stopped() => Err(unsupported(
            machine,
            format!("{}. Resizing stops server {}, which can discard its local storage. Stop it after preserving that data, or declare the present size", mismatch(), identity.id),
        )),
        _ if !is_sized => Ok(Some(Provision::Resize)),
        _ if !is_acquired => Ok(Some(Provision::Adopt)),
        (_, PowerState::Running) => Ok(awaits_first_login(machine, state).then_some(Provision::Initialize)),
        (_, PowerState::Starting | PowerState::Paused | PowerState::Stopping | PowerState::ShutDown | PowerState::Stopped | PowerState::Suspended) => Ok(Some(Provision::Start)),
    }
}

pub(crate) fn observation(machine: &Machine, server: &Observation<machines::Machine>, provision: Result<Option<Provision>, String>, state: &Snapshot) -> ResourceObservation {
    let Observation { identity, observed, .. } = server;
    let address = Address::from(&machine.id);
    let recorded = state.work(&address);
    let present = observed.size.as_deref().filter(|name| !name.is_empty());
    let capacities = |capacity: &Capacity| match size(capacity) {
        Some(machines::Size::Named(name)) => {
            let is_present = |present: &&str| provider(capacity).is_some_and(|provider| is_same(provider, present, &name));
            [Reading::known(present.filter(is_present).or(Some(name.as_str()))), Reading::Unknown, Reading::Unknown]
        }
        Some(machines::Size::Limits { cpus, memory_bytes }) => [Reading::Unknown, Reading::known(cpus), Reading::known(memory_bytes)],
        None => [Reading::Unknown, Reading::Unknown, Reading::Unknown],
    };
    let ordered = recorded.and_then(MachineOrder::work).map_or([Reading::Unknown, Reading::Unknown, Reading::Unknown], |order| capacities(&order.capacity));
    let current = [Reading::known(present), Reading::known(observed.hardware.vcpus), Reading::known(observed.hardware.memory_bytes)];
    let capacities =
        izip!(["size", "cpus", "memoryBytes"], capacities(&machine.capacity), ordered, current).filter_map(|(field, declared, ordered, current)| Field::compared(field, [declared, ordered, current]));
    let is_running = (observed.power != PowerState::Unknown).then_some(observed.power == PowerState::Running);
    let running = Field::compared("running", [json!(true).into(), Reading::known(recorded.map(|_| true)), Reading::known(is_running)]);
    let identity = Field::compared("identity", [Reading::Unknown, Reading::known(state.object(&address).map(|object| &object.identity)), json!(identity).into()]);
    let fields = capacities.chain(running).chain(identity).collect();
    ResourceObservation { fields: BTreeMap::from([(None, fields)]), ..provision.map_or_else(ObservedState::Unread, ObservedState::from).into() }
}

// --- [ORDERS]

impl MachineOrder {
    fn machine(&self, declared: &Machine) -> Machine {
        let connection = match self.login.clone() {
            Some(ServerConnection { user, port, private }) => Connection { user: Some(user), port: Some(port), private, ..declared.connection.clone() },
            None => declared.connection.clone(),
        };
        Machine { capacity: self.capacity.clone(), connection, boot: self.boot.clone(), ..declared.clone() }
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

pub(crate) async fn converge(
    connections: &Connections<'_>,
    declared: &Machine,
    object: Option<&str>,
    attachment: impl FnOnce(Identities<'_>) -> Result<Option<NetworkAttachment>, DeploymentError>,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
    state: &Snapshot,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let machine = &MachineOrder::work(&step.change.work).map_or_else(|| declared.clone(), |order| order.machine(declared));
    allocation(machine, state).map(drop)?;
    let account = connections.accounts(machine).await?.compute(&machine.capacity, machine.origin.id()).await?;
    let (machines, size) = (account.machines(), size(&machine.capacity).ok_or_else(|| unsupported(machine, "no provider supplies it"))?);
    let create = async |step: &mut Step<'_, _, _>| {
        let attachment = attachment(Identities::of(state, step))?;
        order(connections, machine, (&account, &size, attachment.as_ref()), object, step, state).await
    };
    let (held, server) = state.obtain(machines, &machine.origin, step, create).await?;
    let start = async |step: &mut Step<'_, _, _>| Ok::<_, DeploymentError>(step.change(machines, &held, Change::Power(Power::On), None).await.map(drop)?);
    match outstanding(connections, machine, Some(&held), &server, state).await? {
        Some(Provision::Resize) => {
            step.change(machines, &held, Change::Power(Power::Off), Some(Change::Power(Power::Cut))).await?;
            match step.change(machines, &held, Change::Resize(&size), None).await.map(drop).map_err(DeploymentError::from) {
                Err(unanswered) if step.request.outcome.is_none() => return Err(unanswered),
                resized => DeploymentError::cleaned(resized, start(step).await)?,
            }
        }
        Some(Provision::Start) => start(step).await?,
        Some(Provision::Allocate | Provision::Initialize | Provision::Adopt) | None => (),
    }
    Ok(MachineOrder::complete(Supplied::new(step.outputs_of::<MachineOrder>(), held, &machine.origin, ()), ()))
}

pub(crate) async fn reserve(
    connections: &Connections<'_>,
    machine: &Machine,
    (object, network): (Option<&str>, Option<&NetworkAttachment>),
    step: &mut Step<'_, Infrastructure, DeploymentError>,
    state: &Snapshot,
) -> Result<ObjectReference, DeploymentError> {
    let account = connections.accounts(machine).await?.compute(&machine.capacity, None).await?;
    let (machines, size) = (account.machines(), size(&machine.capacity).ok_or_else(|| unsupported(machine, "no provider supplies it"))?);
    let create = async |step: &mut Step<'_, _, _>| order(connections, machine, (&account, &size, network), object, step, state).await;
    let (held, server) = step.obtain(machines, supplier::Origin::Create, None, create).await?;
    if server.observed.power != PowerState::Running {
        step.change(machines, &held, Change::Power(Power::On), None).await?;
    }
    Ok(held)
}

async fn order(
    connections: &Connections<'_>,
    machine: &Machine,
    (account, size, network): (&Account, &machines::Size, Option<&NetworkAttachment>),
    object: Option<&str>,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
    state: &Snapshot,
) -> Result<(ObjectReference, Observation<machines::Machine>), DeploymentError> {
    let ordered = machine.server().and_then(|login| Some((launch(&machine.capacity, &login)?, login)));
    let (launch, login) = ordered.ok_or_else(|| unsupported(machine, "state the image a new server launches from, or the ID of an existing one as `existing` or `adopt`"))?;
    let (name, public_key) = (format!("{}.{}", machine.id.name(), connections.project), connections.public_key(machine, state).await?);
    let disk_kind = machine.boot.as_ref().and_then(|disk| disk.kind.as_ref()).map(kind);
    let request = machines::Request {
        name: &name,
        size,
        boot: BootDisk { bytes: machine.boot.as_ref().map(|disk| disk.size.0), kind: disk_kind.as_ref() },
        network,
        public_key: &public_key,
        port: Some(login.port).filter(|port| *port != Ssh::default_port()),
        launch: launch.as_ref(),
    };
    let (machines, orders) = (account.machines(), account.compute());
    if let Some(id) = object {
        let server = machines.read(Lookup::Id(id)).await?.ok_or_else(|| machines.provider().refuse(id, Refusal::Absent))?;
        orders.complete(&server, &request, step.request.id).await?;
    }
    let unanswered = match step.create(machines, request).await.map_err(DeploymentError::from) {
        Err(unanswered @ DeploymentError::Change(ChangeError { fault: Fault::Unresolved(_), .. })) => unanswered,
        answered => return answered,
    };
    let orphans = orders.orphans(&request).await?;
    let settle = format!("zirbana state settle {} {}", connections.environment.id.name(), step.request.id);
    let named = (!orphans.is_empty()).then(|| {
        let found = format!("has an order without an answer, and its account holds {}, which no order set up", orphans.iter().format(", "));
        let next = format!("Take the one of this order with `{settle} --id <ID>`. Set up or cancel any other at the supplier, then close the order with `{settle} --absent`");
        refused(&step.change.address, format!("{found}. {next}"))
    });
    Err(named.unwrap_or(unanswered))
}

pub(crate) async fn retire(
    accounts: &Accounts,
    capacity: &Capacity,
    storage: StorageDisposition,
    held: &ObjectReference,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let account = accounts.compute(capacity, Some(&held.identity.id)).await?;
    let machines = account.machines();
    let retired = |object: Option<&ObjectReference>| Retirement::complete(RetiredMachine { object: object.cloned() }, ());
    let Some(server) = current(machines, held).await? else { return Ok(retired(Some(held))) };
    if let Lifecycle::Persistent { .. } = server.observed.lifecycle {
        step.change(machines, held, Change::Power(Power::Off), Some(Change::Power(Power::Cut))).await?;
    }
    let retaining = step.change(machines, held, Change::Retain(retention(storage)), None).await.map(drop).map_err(DeploymentError::from);
    let is_kept = |failure: &DeploymentError| matches!(failure.find::<ProviderError>().and_then(ProviderError::refusal), Some(Refusal::Unsupported(_)));
    retaining.or_else(|failure| if is_kept(&failure) { Ok(()) } else { Err(failure) })?;
    step.remove(machines, held).await?;
    Ok(retired((server.observed.lifecycle != Lifecycle::Prepaid).then_some(held)))
}

pub(crate) async fn dismiss(accounts: &Accounts, capacity: &Capacity, successor: Option<&ObjectReference>, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
    let account = accounts.compute(capacity, None).await?;
    let machines = account.machines();
    let abandoned = step.abandoned(machines).await?;
    let recording = join_all(abandoned.iter().map(async |(owner, found)| machines.record(found, Some(*owner)).await)).await;
    let abandoned = recording.into_iter().collect::<Result<Vec<_>, _>>()?;
    for server in successor.into_iter().chain(&abandoned).unique_by(|server| server.identity.id.clone()) {
        retire(accounts, capacity, StorageDisposition::Delete, server, step).await?;
    }
    Ok(())
}

// --- [FIRST_LOGIN]

pub(crate) async fn first_login(connections: &Connections<'_>, machine: &Machine, identities: Identities<'_>) -> Result<Client, DeploymentError> {
    let is_booting = awaits_first_login(machine, identities.state);
    let limit = operation_timeout(&machine_address(machine.id.name(), Some(Segment::Runtime)));
    let deadline = Instant::now() + limit;
    let is_early = |error: &DeploymentError| match error {
        DeploymentError::Ssh(failure) if failure.is_login_refused() => is_booting,
        error => error.leaves(None).all(|(_, failure)| matches!(failure, DeploymentError::Ssh(failure) if failure.is_retryable())),
    };
    let unopened = |error: DeploymentError| match &error {
        early if is_booting && is_early(early) => error.during(format!("sign in to the new server of `{}`. Its console at the supplier shows what cloud-init could not set up", machine.id.name())),
        _ => error,
    };
    let client = Box::pin(wait_for_login(limit, || connections.open(machine, identities), is_early)).await.map_err(unopened)?;
    if !is_booting {
        return Ok(client);
    }
    let mut host = zirbana_machine::Machine::from(client.clone());
    match wait(&mut host, deadline.saturating_duration_since(Instant::now())).await? {
        CloudInit::Absent | CloudInit::Complete => (),
        CloudInit::Disabled { detail } => tracing::warn!(machine = %machine.id, %detail, "cloud-init is off, so the machine applied no user data"),
        CloudInit::Degraded { detail } => tracing::warn!(machine = %machine.id, %detail, "cloud-init completed with warnings"),
    }
    Ok(host.client().cloned().unwrap_or(client))
}
