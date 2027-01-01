use itertools::Itertools;
use tokio::time::Instant;
use zirbana::errors::Site;
use zirbana::machine::{Capacity, Connection, Machine, Reach, Retirement, ServerConnection, Ssh, StorageDisposition};
use zirbana::names::Name;
use zirbana::reference::{Address, Origin};
use zirbana_accounts::{Location, ObjectReference, Observation, Provider, ProviderError, Refusal, Supplier};
use zirbana_compute::machines::{self, Change, Lifecycle, Power, PowerState};
use zirbana_compute::{Compute, LoginKey};
use zirbana_machine::cloud_init::{CloudInit, wait};
use zirbana_placement::inventory::FailureDomain;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::errors::{ChangeError, Fault};
use zirbana_provisioning::execution::{Finding, Step};
use zirbana_provisioning::outputs::Outputs;
use zirbana_ssh::{Client, SshError, wait_for_login};

use crate::accounts::Accounts;
use crate::accounts::compute::{SubnetAttachment, launch, machine_order, provider, retention, size};
use crate::changes::objects::{acquired, surviving};
use crate::changes::observation::{Field, ResourceObservation};
use crate::errors::refused;
use crate::machines::aliases::Aliases;
use crate::machines::hosts::Provision;
use crate::operator::Operator;
use crate::state::work::Infrastructure;
use crate::state::work::machines::MachineOrder;
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::{Identities, Snapshot};
use crate::{DeploymentError, during};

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
        self.connection?.ok_or_else(|| DeploymentError::refused(target, format!("its server takes no login yet. The next `apply` is to {}", provision.iter().format(""))))
    }
}

struct ServerOrder {
    name: String,
    order: machines::MachineOrder,
    login: ServerConnection,
}

impl ServerOrder {
    fn new(operator: &Operator<'_>, machine: &Machine, identities: Identities<'_>) -> Result<Self, DeploymentError> {
        let attachment = operator.topology(identities.state).attachment(&machine.id, identities)?;
        let declared = machine_order(machine, attachment).filter(|order| order.launch.is_some()).zip(machine.server());
        let (order, login) = declared.ok_or_else(|| unsupported(machine, "state the image a new server launches from, or the ID of an existing one as `existing` or `adopt`"))?;
        Ok(Self { name: format!("{}.{}", machine.id.name(), operator.project), order, login })
    }

    fn request<'order>(&'order self, public: &'order str) -> machines::Request<'order> {
        let Self { name, order, login } = self;
        let port = Some(login.port).filter(|port| *port != Ssh::default_port());
        machines::Request { name, order, login: LoginKey { user: login.user.as_ref(), public }, port }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn is_ordered(machine: &Machine) -> bool { matches!(machine.reach(), Reach::Created(_)) }
pub(crate) fn unsupported(machine: &Machine, reason: impl core::fmt::Display) -> DeploymentError { DeploymentError::refused(machine.id.name(), reason) }

// --- [LOCATION]

pub(crate) fn failure_domain(machine: &Machine, location: Option<&Location>) -> Option<FailureDomain> {
    let supplied = || {
        let (provider, location) = provider(&machine.capacity).zip(location)?;
        let is_exact = location.zone.is_some() || !matches!(provider, Provider::Aws | Provider::Azure | Provider::Google);
        let place = [&location.region, &location.zone].into_iter().flatten().join("/");
        (is_exact && !place.is_empty()).then(|| FailureDomain::Supplied { provider: provider.to_string(), location: place })
    };
    machine.site.clone().map(FailureDomain::Site).or_else(supplied)
}

impl Snapshot {
    pub(crate) fn failure_domain(&self, machine: &Machine) -> Option<FailureDomain> {
        failure_domain(machine, self.server(&machine.id).and_then(|object| object.scope.as_ref()).map(|scope| &scope.location))
    }
}

// --- [OBSERVATION]

impl Operator<'_> {
    pub(crate) async fn access(&self, machine: &Machine, state: &Snapshot) -> Result<Access, DeploymentError> {
        let allocation = allocation(machine, state)?;
        match (machine.reach(), self.server(machine, state.into()).await?) {
            (Reach::Direct(..), _) => Ok(Access { connection: self.client(machine, state).await.map(Some), .. }),
            (Reach::Created(_) | Reach::Found(_) | Reach::Priced, None) => {
                let provision = match state.open(&(&machine.id).into()) {
                    Some(_) => Ok(Provision::Initialize),
                    None => self.review_order(machine, state).await.map(|()| Provision::Allocate),
                };
                Ok(Access { connection: Ok(None), provision: provision.map(Some), .. })
            }
            (Reach::Created(_) | Reach::Found(_) | Reach::Priced, Some(server)) => {
                let accepts_login = matches!(machine.origin, Origin::Existing(_)) || server.observed.power == PowerState::Running && !awaits_first_login(machine, state);
                let provision = self.outstanding(machine, allocation.as_ref(), &server, state).await;
                let connection = match &provision {
                    Ok(_) if accepts_login => self.open_server(machine, &server, state).await.map(Some),
                    Ok(_) | Err(_) => Ok(None),
                };
                Ok(Access { instance: Some(server), connection, provision })
            }
        }
    }

    async fn review_order(&self, machine: &Machine, state: &Snapshot) -> Result<(), DeploymentError> {
        if !is_ordered(machine) {
            return Ok(());
        }
        let order = ServerOrder::new(self, machine, state.into())?;
        let Ok(account) = self.accounts.compute(&machine.capacity, None).await else { return Ok(()) };
        account.machines().review(&order.request("")).map_err(|refusal| Site::from(&machine.id).refuse(refusal.to_string()).into())
    }

    async fn outstanding(&self, machine: &Machine, allocation: Option<&ObjectReference>, server: &Observation<machines::Machine>, state: &Snapshot) -> Result<Option<Provision>, DeploymentError> {
        let provision = provision(machine, allocation, server, state)?;
        if provision == Some(Provision::Resize) && server.observed.power != PowerState::Stopped {
            let object = allocation.cloned().unwrap_or_else(|| ObjectReference::new::<machines::Machine>(server.identity.clone(), None));
            let stopping = self.require_stoppable(machine, Some(server), &object, state).await;
            stopping.map_err(during(format_args!("resize `{}` from {} to {}, as its `capacity` declares", machine.id.name(), server.observed, machine.capacity)))?;
        }
        Ok(provision)
    }

    pub(super) async fn require_stoppable(&self, machine: &Machine, server: Option<&Observation<machines::Machine>>, object: &ObjectReference, state: &Snapshot) -> Result<(), DeploymentError> {
        let loses_data = server.is_some_and(|server| server.observed.lifecycle.loses_data_when_stopped());
        (!loses_data).ok_or_else(|| unsupported(machine, format!("stopping server {} can discard its local storage. Stop it after preserving that data", object.identity.id)))?;
        Aliases::read(self, state).await?.exclusive(machine.id.name(), &machine.capacity, object)
    }
}

pub(crate) async fn current(machines: &dyn Supplier<machines::Machine>, held: &ObjectReference) -> Result<Option<Observation<machines::Machine>>, DeploymentError> {
    Ok(machines.recorded(held).await?.filter(|found| found.observed.power != PowerState::Deleted))
}

pub(crate) fn observation(machine: &Machine, server: &Observation<machines::Machine>, provision: Result<Option<Provision>, String>, state: &Snapshot) -> ResourceObservation {
    let Observation { identity, observed, .. } = server;
    let address = Address::from(&machine.id);
    let recorded = state.work_of::<MachineOrder>(&address);
    let present = observed.size.as_deref().filter(|name| !name.is_empty());
    let sizes = |capacity: &Capacity| match size(capacity) {
        Some(machines::Size::Named(name)) => (Some(present.filter(|present| present.eq_ignore_ascii_case(&name)).map_or(name.clone(), str::to_owned)), None, None),
        Some(machines::Size::Limits { cpus, memory_bytes }) => (None, cpus, memory_bytes),
        None => (None, None, None),
    };
    let ((size, cpus, memory), (ordered_size, ordered_cpus, ordered_memory)) = (sizes(&machine.capacity), recorded.map_or_default(|order| sizes(&order.capacity)));
    let is_running = (observed.power != PowerState::Unknown).then_some(observed.power == PowerState::Running);
    let fields = [
        Field::of("size", size, ordered_size, present),
        Field::of("cpus", cpus, ordered_cpus, observed.hardware.vcpus),
        Field::of("memoryBytes", memory, ordered_memory, observed.hardware.memory_bytes),
        Field::of("running", true, recorded.map(|_| true), is_running),
        Field::of("identity", (), state.object(&address).map(|object| &object.identity), identity),
    ];
    ResourceObservation::from(provision.map_or_else(ObservedState::Unread, Provision::state)).with_fields(fields.into_iter().flatten())
}

fn allocation(machine: &Machine, state: &Snapshot) -> Result<Option<ObjectReference>, DeploymentError> {
    let allocation = Identities::from(state).server(machine)?;
    let is_managed = allocation.as_ref().is_some_and(|allocation| allocation.owner.is_some());
    state.work_of::<MachineOrder>(&(&machine.id).into()).filter(|_| is_managed).map_or(Ok(()), |order| order.require(machine))?;
    Ok(allocation)
}

fn awaits_first_login(machine: &Machine, state: &Snapshot) -> bool { is_ordered(machine) && !state.hosts.contains_key(machine.id.name()) }

fn provision(machine: &Machine, allocation: Option<&ObjectReference>, server: &Observation<machines::Machine>, state: &Snapshot) -> Result<Option<Provision>, DeploymentError> {
    let Observation { identity, observed, .. } = server;
    let fit = size(&machine.capacity).map_or(Ok(false), |size| size.fits(observed));
    let mismatch = || format!("declared {}, found {observed}", machine.capacity);
    match (&machine.origin, observed.power, fit) {
        (Origin::Existing(_), _, Ok(true)) => Ok(None),
        (Origin::Existing(_), _, Ok(false) | Err(_)) => Err(unsupported(machine, mismatch())),
        (_, PowerState::Deleting | PowerState::Deleted | PowerState::Unknown, _) => Err(unsupported(machine, format!("server {} is {}", identity.id, observed.state))),
        (.., Err(refusal)) => Err(unsupported(machine, format!("{}, and {refusal}. Declare the present size to keep the server", mismatch()))),
        (.., Ok(false)) => Ok(Some(Provision::Resize)),
        (.., Ok(true)) if allocation.is_none() => Ok(Some(Provision::Adopt)),
        (_, PowerState::Running, Ok(true)) => Ok(awaits_first_login(machine, state).then_some(Provision::Initialize)),
        (_, PowerState::Starting | PowerState::Paused | PowerState::Stopping | PowerState::ShutDown | PowerState::Stopped | PowerState::Suspended, Ok(true)) => Ok(Some(Provision::Start)),
    }
}

// --- [ORDERS]

impl Operator<'_> {
    pub(crate) async fn converge_server(&self, declared: &Machine, step: &mut Step<'_, Infrastructure>, state: &Snapshot) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let machine = &step.change.work_of::<MachineOrder>().map_or_else(|| declared.clone(), |order| order.machine(declared));
        allocation(machine, state).map(drop)?;
        let object = self.supply_server(machine, step, state).await?;
        Ok(acquired::<MachineOrder, _>(step, object, &machine.origin, ()))
    }

    pub(crate) async fn supply_server(&self, machine: &Machine, step: &mut Step<'_, Infrastructure>, state: &Snapshot) -> Result<ObjectReference, DeploymentError> {
        let account = self.accounts.compute(&machine.capacity, machine.origin.id()).await?;
        let machines = account.machines();
        let create = async |step: &mut Step<'_, _>| self.order(machine, &*account, step, state).await;
        let (held, server) = state.obtain(machines, &machine.origin, step, create, |_| Ok(None)).await?;
        match self.outstanding(machine, Some(&held), &server, state).await? {
            Some(Provision::Resize) => {
                let size = size(&machine.capacity).ok_or_else(|| unsupported(machine, "no provider supplies it"))?;
                switch(machines, &held, Power::Off, step).await?;
                match step.change(machines, &held, Change::Resize(&size), None).await.map(drop) {
                    Err(unanswered) if step.request.is_open() => return Err(unanswered),
                    resized => DeploymentError::cleaned(resized, switch(machines, &held, Power::On, step).await)?,
                }
            }
            Some(Provision::Start) => switch(machines, &held, Power::On, step).await?,
            Some(Provision::Allocate | Provision::Initialize | Provision::Adopt) | None => (),
        }
        Ok(held)
    }

    pub(crate) async fn first_login(&self, machine: &Machine, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        let is_booting = awaits_first_login(machine, identities.state);
        let limit = operation_timeout(&Address::from(StepKind::Runtime(machine.id.name())));
        let deadline = Instant::now() + limit;
        let is_early = |error: &DeploymentError| match error.only::<SshError>() {
            Some(failure) if failure.is_login_refused() => is_booting,
            Some(_) | None => error.causes().all(|cause| cause.exact().is_some_and(SshError::is_retryable)),
        };
        let unopened = |error: DeploymentError| match &error {
            early if is_booting && is_early(early) => error.during(format!("sign in to the new server of `{}`. Its console at the supplier shows what cloud-init could not set up", machine.id.name())),
            _ => error,
        };
        let client = Box::pin(wait_for_login(limit, || self.open(machine, identities), is_early)).await.map_err(unopened)?;
        if !is_booting {
            return Ok(client);
        }
        match wait(&client.clone().into(), deadline.saturating_duration_since(Instant::now())).await? {
            CloudInit::Absent | CloudInit::Complete => (),
            CloudInit::Disabled { detail } => tracing::warn!(machine = %machine.id, %detail, "cloud-init is off, so the machine applied no user data"),
            CloudInit::Degraded { detail } => tracing::warn!(machine = %machine.id, %detail, "cloud-init completed with warnings"),
        }
        Ok(client.current().await?)
    }

    async fn order(
        &self,
        machine: &Machine,
        account: &dyn Compute,
        step: &mut Step<'_, Infrastructure>,
        state: &Snapshot,
    ) -> Result<(ObjectReference, Observation<machines::Machine>), DeploymentError> {
        let (order, public_key) = (ServerOrder::new(self, machine, Identities::of(state, step))?, self.public_key(machine, state).await?);
        let request = order.request(&public_key);
        let machines = account.machines();
        if let Some(Finding::Object(id)) = step.finding() {
            account.set_up(id, &request, step.request.id).await?;
        }
        let unanswered = match step.create(machines, request).await {
            Err(unanswered) if matches!(unanswered.only::<ChangeError<Address>>(), Some(ChangeError { fault: Fault::Unresolved(_), .. })) => unanswered,
            answered => return answered,
        };
        let orphans = account.orphans(&request).await?;
        let settle = format!("zirbana state settle {} {}", self.name(), step.request.id);
        let named = (!orphans.is_empty()).then(|| {
            let found = format!("has an order without an answer, and its account holds {}, which no order set up", orphans.iter().format(", "));
            let next = format!("Take the one of this order with `{settle} --id <ID>`. Set up or cancel any other at the supplier, then close the order with `{settle} --absent`");
            refused(&step.change.address, format!("{found}. {next}"))
        });
        Err(named.unwrap_or(unanswered))
    }
}

pub(crate) async fn switch(machines: &dyn Supplier<machines::Machine>, held: &ObjectReference, power: Power, step: &mut Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
    step.change(machines, held, Change::Power(power), power.forced().map(Change::Power)).await.map(drop)
}

pub(crate) async fn retire(
    accounts: &Accounts,
    capacity: &Capacity,
    storage: StorageDisposition,
    held: &ObjectReference,
    step: &mut Step<'_, Infrastructure>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let account = accounts.compute(capacity, Some(&held.identity.id)).await?;
    let machines = account.machines();
    let retired = |object: Option<&ObjectReference>| Outputs::of::<Retirement>(object.cloned());
    let Some(server) = surviving(current(machines, held).await, Some(&*step.request))? else { return Ok(retired(Some(held))) };
    if let Lifecycle::Persistent { .. } = server.observed.lifecycle {
        switch(machines, held, Power::Off, step).await?;
    }
    let retaining = step.change(machines, held, Change::Retain(retention(storage)), None).await.map(drop);
    let is_kept = |failure: &DeploymentError| matches!(failure.find::<ProviderError>().and_then(ProviderError::refusal), Some(Refusal::Unsupported(_)));
    retaining.or_else(|failure| if is_kept(&failure) { Ok(()) } else { Err(failure) })?;
    step.remove(machines, held).await?;
    Ok(retired((!matches!(server.observed.lifecycle, Lifecycle::Prepaid { .. })).then_some(held)))
}

pub(crate) async fn dismiss(accounts: &Accounts, capacity: &Capacity, successor: Option<&ObjectReference>, step: &mut Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
    let account = accounts.compute(capacity, None).await?;
    let machines = account.machines();
    let abandoned = step.abandoned(machines).await?;
    for server in successor.into_iter().chain(abandoned.iter().map(|(object, _)| object)).unique_by(|server| server.identity.id.clone()) {
        retire(accounts, capacity, StorageDisposition::Delete, server, step).await?;
    }
    Ok(())
}

impl MachineOrder {
    fn machine(&self, declared: &Machine) -> Machine {
        let connection = match self.login.clone() {
            Some(ServerConnection { user, port, private }) => Connection { user: Some(user), port: Some(port), private, ..declared.connection.clone() },
            None => declared.connection.clone(),
        };
        Machine { capacity: self.capacity.clone(), connection, boot: self.boot.clone(), ..declared.clone() }
    }

    fn require(&self, declared: &Machine) -> Result<(), DeploymentError> {
        self.capacity
            .shares_location(&declared.capacity)
            .ok_or_else(|| unsupported(declared, format!("its server is recorded as {}, in another account or location than declared. Retire that server first", self.capacity)))?;
        let launches = match declared.reach() {
            Reach::Created(login) => launch(&self.capacity, &login, SubnetAttachment { .. }).zip(launch(&declared.capacity, &login, SubnetAttachment { .. })),
            Reach::Direct(..) | Reach::Found(_) | Reach::Priced => None,
        };
        launches
            .is_none_or(|(launch, next)| launch.is_same(next.as_ref()))
            .ok_or_else(|| unsupported(declared, "its launch settings took effect when the server was ordered. Restore the recorded ones or declare another machine"))?;
        (self.boot == declared.boot).ok_or_else(|| unsupported(declared, "its boot disk was set when the server was ordered. Restore the recorded `boot` or declare another machine"))
    }
}
