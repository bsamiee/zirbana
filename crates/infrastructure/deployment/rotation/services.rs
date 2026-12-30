use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::{Either, Itertools};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::ExposeSecret;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Origin, RecordedName, Segment};
use zirbana::resource::connection::Property;
use zirbana::values::View;
use zirbana_accounts::ObjectReference;
use zirbana_docker::{Docker, containers::names};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::roles::PoolerChanges;
use zirbana_valkey::Changes;

use super::{Change, OutOfService};
use crate::DeploymentError;
use crate::containers::volumes::records::RecordedVolume;
use crate::definition::target::{Apps, placement};
use crate::definition::values::Values;
use crate::errors::refused;
use crate::host::Run;
use crate::host::ownership::service_engine;
use crate::host::paths::EngineHome;
use crate::operator::Operator;
use crate::releases::rollback;
use crate::services::hosted::Opened;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::{Administration, Place, ServiceTarget, object_storage, routers, valkey};
use crate::state::generations::{login_roles, referenced_logins};
use crate::state::record::{self, InstanceRecord, draw};
use crate::state::work::databases::{Database, Share};
use crate::state::work::rotation::{Administrator, Client, Destination, Direction, PasswordChange, PostgresLogin, Replacement, Service};
use crate::state::work::workloads::Generation;
use crate::state::work::{Resource, Work};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

impl Service {
    fn require_current(&self, state: &Snapshot, recorded: Direction) -> Result<(), DeploymentError> {
        let stored = state.services.stored(&self.instance)?;
        let matches = ServiceEngine::from(&stored.ownership()?.engine) == self.engine && self.clients.iter().all(|client| client.is_recorded(stored.instance, recorded));
        matches.ok_or_else(|| refused(&self.address, "its recorded login or engine changed during rotation"))
    }

    pub(super) async fn on_machine(
        &self,
        run: &Run,
        operator: &Operator<'_>,
        claim: &Claim,
        (docker, machine): (&Docker, &Id<{ Kind::Machine }>),
        (change, recorded): (Change, Direction),
    ) -> Result<(), DeploymentError> {
        let state = claim.with_current_writers().await?;
        self.require_current(&state, recorded)?;
        let stored = state.writer(&self.instance)?;
        (stored.machine == Some(machine))
            .ok_or_else(|| refused(&self.address, format!("{machine} stopped writing meanwhile. Run the rotation again, and it goes on at the server that writes now")))?;
        let target = ServiceTarget { docker, project: &operator.project, stored, bound: run.parallel };
        let isolated = change == Change::End(Direction::Back) || self.clients.iter().all(|client| client.dormant);
        claim.admit().await?;
        Box::pin(target.rotating(run, &state, isolated, async |server| {
            let administrator = OptionFuture::from(self.administrator.as_ref().map(|admin| admin.change((operator, &state), server, claim, change)));
            let clients = async {
                for client in &self.clients {
                    claim.admit().await?;
                    client.change_service((operator, &state), server, change).await?;
                }
                Ok::<_, DeploymentError>(())
            };
            match change {
                Change::Issue => {
                    administrator.await.transpose()?;
                    clients.await
                }
                Change::End(_) => {
                    clients.await?;
                    administrator.await.transpose().map(drop)
                }
            }
        }))
        .await?;
        Ok(())
    }

    pub(super) async fn hosted(
        &self,
        run: &Run,
        (operator, named): (&Operator<'_>, &Environment),
        claim: &Claim,
        server: &ObjectReference,
        password: Option<&PasswordChange>,
        change: Change,
    ) -> Result<(), DeploymentError> {
        let state = claim.state();
        self.require_current(&state, change.recorded())?;
        let address = &self.address;
        let recorded = state.object(address).filter(|held| *held == server).ok_or_else(|| refused(address, "its recorded PostgreSQL server changed during rotation"))?;
        let password = password.filter(|_| change == Change::End(Direction::Forward));
        if password.is_none() && self.clients.is_empty() {
            return Ok(());
        }
        let opening = async || Opened::of(operator, &state, address, Some(recorded)).await?.ok_or_else(|| refused(address, "the recorded PostgreSQL server is absent"));
        let opened = run.bounded(opening).await?;
        claim.admit().await?;
        if let Some(PasswordChange { former, next }) = password {
            let mut unchanged = Snapshot::clone(&state);
            unchanged.services.instances.get_mut(&self.instance).into_iter().for_each(|held| drop(held.secrets.insert(Generated::Password, former.clone())));
            Box::pin(opened.administer(&unchanged, run.parallel, Some(run), async |postgres, access| {
                access.login.is_none().ok_or_else(|| refused(address, "the provider supplies its administrator login"))?;
                Ok(postgres.change_password(next).await?)
            }))
            .await?;
        }
        if self.clients.is_empty() {
            return Ok(());
        }
        let candidates = (change != Change::Issue).then(|| placement(operator.document, named, &state.native())).transpose()?;
        let instances = candidates.as_ref().map_or_default(|candidates| candidates.resources.instances.as_slice());
        let instance = instances.iter().find(|instance| *instance.name() == *self.instance);
        let exchange = OptionFuture::from(instance.map(|_| Box::pin(MessageExchange::read(operator, run, instances, (&state, claim.into()), |_| true)))).await.unwrap_or_default();
        let sizes = Box::pin(opened.administer(&state, run.parallel, Some(run), async |postgres, _| {
            for client in &self.clients {
                claim.admit().await?;
                client.postgres(async |changes| Ok(postgres.follow(changes).await?), &postgres, change).await?;
            }
            match instance {
                Some(instance) => opened.pool_sizes(&postgres, (instance, &exchange), &state).await,
                None => Ok(BTreeMap::new()),
            }
        }))
        .await?;
        if let Change::End(direction) = change {
            run.bounded(async || opened.join_pools(&replaced(&self.clients, direction), &sizes).await).await?;
        }
        Ok(())
    }
}

impl Client {
    pub(crate) async fn end_former(&self, serving: (&Operator<'_>, &Snapshot), target: ServiceTarget<'_>) -> Result<(), DeploymentError> {
        self.change_service(serving, target, Change::End(Direction::Forward)).await
    }

    pub(crate) async fn succeed(&self, serving: (&Operator<'_>, &Snapshot), target: ServiceTarget<'_>) -> Result<(), DeploymentError> {
        self.change_service(serving, target, Change::Issue).await?;
        self.end_former(serving, target).await
    }

    async fn change_service(&self, (operator, state): (&Operator<'_>, &Snapshot), target: ServiceTarget<'_>, change: Change) -> Result<(), DeploymentError> {
        match (&self.replacement, change) {
            (Replacement::Postgres(_) | Replacement::Migrator { .. }, _) => {
                let server = target.postgres()?;
                self.postgres(async |changes| routers::follow(operator, (state, *target.stored), &server, changes).await, &server, change).await
            }
            (Replacement::Valkey { .. }, Change::Issue) if self.dormant => Ok(()),
            (Replacement::Valkey { next, .. }, Change::Issue) => valkey::issue(target, &self.role, (&next.user, &next.password)).await,
            (Replacement::Valkey { former, next }, Change::End(direction)) => {
                let (current, ending) = direction.current_and_ending(former, next);
                if !self.dormant {
                    valkey::sign_in(target, (&current.user, &current.password)).await?;
                }
                valkey::change(target, &Changes { users: [(ending.user.as_str(), None)].into(), .. }).await
            }
            (Replacement::Bucket { former, next }, Change::Issue) => object_storage::rotate(target, (&self.role, &self.object), next.access(), Some(former.id.expose_secret()), self.dormant).await,
            (Replacement::Bucket { former, next }, Change::End(direction)) => {
                let (current, _) = direction.current_and_ending(former, next);
                object_storage::rotate(target, (&self.role, &self.object), current.access(), None, self.dormant).await
            }
        }
    }

    async fn postgres(&self, follow: impl AsyncFnOnce(PoolerChanges) -> Result<(), DeploymentError>, server: &zirbana_postgres::Server<'_>, change: Change) -> Result<(), DeploymentError> {
        let changes = match (&self.replacement, change, self.dormant) {
            (Replacement::Postgres(login), Change::Issue, false) => server.issue(&login.next.issued(&self.role)).await?,
            (Replacement::Postgres(login), Change::End(Direction::Forward), dormant) => server.retire_login_pair(&self.role, &login.former.user, (!dormant).then_some(&login.standby)).await?,
            (Replacement::Postgres(login), Change::End(Direction::Back), _) => server.remove_login(&login.next.user).await?,
            (Replacement::Migrator { next, .. }, Change::End(Direction::Forward), dormant) => server.retire_login(&self.role, (!dormant).then_some(next)).await?,
            (..) => return Ok(()),
        };
        follow(changes).await
    }
}

pub(crate) async fn end_former_logins(server: &Administration<'_>, (instance, exchange): (&Instance<Hosting>, &MessageExchange), state: &Snapshot, clients: &[Client]) -> Result<(), DeploymentError> {
    for client in clients {
        client.postgres(async |changes| Ok(server.follow(changes).await?), server, Change::End(Direction::Forward)).await?;
    }
    let Place::Supplier(opened) = server.place else { return Ok(()) };
    let sizes = opened.pool_sizes(server, (instance, exchange), state).await?;
    opened.join_pools(&replaced(clients, Direction::Forward), &sizes).await
}

fn replaced(clients: &[Client], direction: Direction) -> Vec<(&str, &str, &str)> {
    let replaced = clients.iter().filter_map(|client| match &client.replacement {
        Replacement::Postgres(PostgresLogin { former, next, .. }) => {
            let (current, ending) = direction.current_and_ending(former, next);
            Some((client.role.as_str(), ending.user.as_str(), current.user.as_str()))
        }
        Replacement::Valkey { .. } | Replacement::Bucket { .. } | Replacement::Migrator { .. } => None,
    });
    replaced.collect()
}

struct Request<'instance> {
    instance: &'instance Name,
    address: Address,
    engine: Option<ServiceEngine>,
    object: String,
    logical: String,
    owners: BTreeSet<Address> = BTreeSet::new(),
    apps: Apps = BTreeSet::new(),
    workloads: BTreeSet<Address> = BTreeSet::new(),
    migrator: bool = false,
}

impl Request<'_> {
    fn selected_by(&self, address: &Address) -> bool {
        address.contains(&self.address)
            || self.owners.iter().any(|owner| address.contains(owner))
            || matches!(address.segments(), [Segment::App(name)] if self.apps.iter().any(|app| app.name() == name))
    }

    fn issue(self, state: &Snapshot, dormant: bool) -> Result<Client, DeploymentError> {
        let Self { instance, address, engine, object, logical, owners, migrator, .. } = self;
        let held = state.services.stored(instance)?;
        (engine.is_some() && held.instance.engine().map(ServiceEngine::from) == engine).ok_or_else(|| refused(&address, "its recorded engine and its running declaration differ"))?;
        (!held.instance.credentials.passing.contains_key(&logical)).ok_or_else(|| refused(&address, "a login of it still passes to another app. Run `apply` first"))?;
        let replacement = Replacement::new(held.instance, &logical, &object, migrator).ok_or_else(|| held.missing(format!("login of `{logical}`")))?;
        let generation = held.instance.credentials.generations.get(&logical).copied();
        Ok(Client { owners, object, role: logical, dormant, replacement, generation })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Usage {
    Unrelated,
    Current,
    Former,
}

impl Usage {
    pub(super) fn of(credentials: &BTreeSet<Generation>, state: &Snapshot, services: &[Service]) -> Self {
        let mut selected = credentials.iter().filter(|login| services.iter().any(|service| service.holds(login)));
        let current = |login: &Generation| *login == state.generation(&login.instance, login.role.clone());
        match selected.next() {
            None => Self::Unrelated,
            Some(first) if current(first) && selected.all(current) => Self::Current,
            Some(_) => Self::Former,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

fn clients(
    (document, recorded): (&Document, &Environment),
    (state, away): (&Snapshot, &OutOfService),
    selected: &BTreeSet<Address>,
) -> Result<(BTreeMap<Name, Vec<Client>>, Apps, BTreeSet<Address>, BTreeMap<Address, String>), DeploymentError> {
    let running = (!state.is_stopped()).then_some(state);
    let apps = running.map_or_default(Snapshot::running);
    let restored = (!apps.is_empty()).then(|| rollback::declared(document, recorded.id.name(), state, &apps, None)).transpose()?;
    let document = restored.as_ref().map_or(document, |(document, _)| document);
    let named = crate::definition::target::environment(document, recorded.id.name())?;
    let placement = running.map(|snapshot| placement(document, named, &snapshot.native())).transpose()?;
    let (view, bindings) = (View { document, environment: Some(named) }, Bindings::new(placement.iter().flat_map(|intent| &intent.resources.instances)));
    let mut requests = BTreeMap::new();
    for app in document.apps.iter().filter(|app| apps.contains_key(app.id.name())) {
        for (key, connection, binding) in bindings.resolve(view, app) {
            let Binding::Service(bound) = binding? else { continue };
            let owner = connection.request.address(&app.id, key);
            let instance = bound.instance.name();
            let supplied = match &bound.instance.hosting {
                Hosting::Machines { engine, .. } => Some(*engine),
                Hosting::Provider { .. } if crate::services::hosted::managed(bound.instance).is_some() => Some(ServiceEngine::Postgres),
                Hosting::Provider { .. } | Hosting::Unserved(_) => None,
            };
            let reads = connection.fields.iter().any(|field| field.property == Property::ReadUrl);
            let held = state.services.instances.get(instance);
            for logical in login_roles(bound.login, reads).filter(|role| held.is_none_or(|stored| granted(stored, &bound.share.native_name, role))) {
                let request = requests.entry((instance, logical.clone())).or_insert_with(|| Request {
                    instance,
                    address: bound.instance.address(),
                    engine: supplied,
                    object: bound.share.object().to_owned(),
                    logical,
                    ..
                });
                request.owners.extend([owner.clone(), bound.principal.clone()]);
                request.apps.insert(app.id.clone());
            }
        }
    }
    for (RecordedName(instance), held) in &state.services.instances {
        let Some(ownership) = &held.ownership else { continue };
        let address = held.address(instance);
        for (logical, owner) in ownership.shares.iter().filter(|(name, _)| !held.credentials.revoked.contains(*name)) {
            let work = state.record(owner).and_then(|record| record.current.as_ref()).map(|standing| &standing.work);
            let origin = match work {
                Some(Work::Database(Database { origin, .. }) | Work::Share(Share { origin, .. })) => Some(origin),
                _ => None,
            };
            let roles = roles((&ownership.engine).into(), logical, owner, work);
            for (role, migrator, principal, message) in roles.filter(|(role, ..)| held.shares.contains_key(role) && granted(held, logical, role)) {
                let request = requests.entry((instance, role.clone())).or_insert_with(|| Request {
                    instance,
                    address: address.clone(),
                    engine: Some((&ownership.engine).into()),
                    object: origin.and_then(Origin::id).unwrap_or(logical).to_owned(),
                    logical: role,
                    migrator,
                    ..
                });
                request.owners.extend(iter::once(principal).chain(message).cloned());
            }
        }
    }
    let secrets = BTreeMap::new();
    for program in placement.iter().flat_map(|_| Values { document, environment: Some(named), secrets: &secrets }.programs()) {
        let consumer = program.owner();
        let root = Address::from(consumer.root().clone());
        let app = root.root().try_as_app_ref().and_then(|name| document.app(name)).filter(|app| apps.contains_key(app.id.name()));
        let workload = matches!(root.kind(), Kind::Container | Kind::Daemon) && state.record(&root).is_some_and(|record| record.current.is_some());
        if app.is_none() && !workload {
            continue;
        }
        for (instance, _, role) in referenced_logins(view, &bindings, program.fields()) {
            let Some(request) = requests.get_mut(&(instance, role)) else { continue };
            request.apps.extend(app.map(|app| app.id.clone()));
            request.workloads.extend(workload.then(|| root.clone()));
            request.owners.insert(consumer.clone());
        }
    }
    let requests = requests.into_values().filter(|request| selected.is_empty() || selected.iter().any(|address| request.selected_by(address)));
    let (ready, unavailable): (Vec<_>, Vec<_>) = requests.partition_map(|request| {
        let exemption = || state.writer(request.instance).ok()?.machine.and_then(|machine| away.exemption(machine.name()));
        let refusal = if request.engine.is_some_and(supported) { exemption() } else { Some("this supplier has no managed rotation operation".to_owned()) };
        match refusal {
            None => Either::Left(request),
            Some(reason) => Either::Right((request, reason)),
        }
    });
    let unsupported = unavailable.iter().flat_map(|(request, reason)| {
        let explicit = selected.iter().filter(move |address| request.selected_by(address));
        iter::chain(selected.is_empty().then_some(&request.address), explicit).map(move |address| (address.clone(), reason.clone()))
    });
    let foreign = view.apps().flat_map(|app| app.resources.keys().filter_map(move |key| Some((app.address(key)?, view.endpoint(app, key)?.1))));
    let foreign = foreign
        .filter(|(address, _)| selected.iter().any(|wanted| wanted.contains(address)))
        .map(|(address, endpoint)| (address, format!("its login belongs to `{}`, who runs the server", endpoint.owner)));
    let unsupported = unsupported.chain(foreign).collect::<BTreeMap<_, _>>();
    let affected_apps = ready.iter().flat_map(|request| request.apps.iter().cloned()).collect::<Apps>();
    let workloads = ready.iter().flat_map(|request| request.workloads.iter().cloned()).collect::<BTreeSet<_>>();
    let active = placement.iter().flat_map(|intent| &intent.resources.instances).flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), &share.owner))).collect::<BTreeSet<_>>();
    let mut instances = BTreeMap::<_, Vec<_>>::new();
    for request in ready {
        let dormant = request.apps.is_empty() && request.workloads.is_empty() && request.owners.iter().all(|owner| !active.contains(&(request.instance, owner)));
        instances.entry(request.instance.clone()).or_default().push(request.issue(state, dormant)?);
    }
    Ok((instances, affected_apps, workloads, unsupported))
}

fn roles<'share>(engine: ServiceEngine, logical: &str, owner: &'share Address, work: Option<&'share Work>) -> impl Iterator<Item = (String, bool, &'share Address, Option<&'share Address>)> {
    let is_database = engine == ServiceEngine::Postgres;
    let direct = login_roles(logical, is_database).map(move |role| (role, false, owner, None));
    let migrator = is_database.then(|| (engine_role(logical, EngineRole::Migrator), true, owner, None));
    let messages = work.and_then(Database::work).into_iter().flat_map(|database| &database.messages);
    let senders = messages.flat_map(|message| message.delivery.senders().map(move |(address, sender)| (sender.role.clone(), false, address, Some(&message.name))));
    direct.chain(migrator).chain(senders)
}

fn granted(held: &record::Instance, share: &str, principal: &str) -> bool {
    let credentials = &held.credentials;
    let alias = credentials.logins.get(principal).map(|login| login.object.as_str());
    [share, principal].into_iter().chain(alias).all(|name| !credentials.revoked.contains(name))
}

const fn supported(engine: ServiceEngine) -> bool { matches!(engine, ServiceEngine::Postgres | ServiceEngine::Valkey | ServiceEngine::Redis | ServiceEngine::Seaweedfs | ServiceEngine::Rustfs) }

pub(super) async fn discover(
    run: &Run,
    operator: &Operator<'_>,
    (document, recorded): (&Document, &Environment),
    (state, away): (&Snapshot, &OutOfService),
    selected: &BTreeSet<Address>,
) -> Result<(Vec<Service>, Apps, BTreeSet<Address>, BTreeMap<Address, String>), DeploymentError> {
    let consumers = selected.is_empty() || selected.iter().any(|address| !matches!(address.segments(), [Segment::Machine(_)] | [Segment::Instance(_), Segment::Runtime]));
    let (mut by_instance, affected_apps, workloads, mut unsupported) = consumers.then(|| clients((document, recorded), (state, away), selected)).transpose()?.unwrap_or_default();
    let instances = state
        .services
        .instances
        .iter()
        .filter_map(|(name, instance)| {
            let address = instance.address(name).child(Segment::Runtime);
            let engine = ServiceEngine::from(instance.engine()?);
            let requested = supported(engine) && (selected.is_empty() || selected.iter().any(|wanted| wanted.contains(&address)));
            let roles = by_instance.remove::<Name>(name).unwrap_or_default();
            (requested || !roles.is_empty()).then_some((InstanceRecord { name, instance }, engine, address, requested, roles))
        })
        .collect::<Vec<_>>();
    let unlocated = instances
        .iter()
        .filter(|(stored, _, _, _, clients)| !stored.instance.keeps_data() && (!clients.is_empty() || !stored.instance.members.is_empty()))
        .map(|(stored, ..)| stored.name.clone())
        .collect::<BTreeSet<_>>();
    let found = OptionFuture::from((!unlocated.is_empty()).then(|| locations(run, operator, recorded, (state, away), &unlocated))).await.transpose()?.unwrap_or_default();
    let preparing = instances.into_iter().map(|(stored, engine, address, requested, clients)| {
        let name = stored.name;
        let managed = (engine == ServiceEngine::Postgres).then(|| state.hosted_server(&address)).flatten();
        let local = requested && !stored.instance.secrets.is_empty();
        let retained = state.writer(name).ok().filter(|_| stored.instance.keeps_data());
        let location = retained.and_then(|server| server.machine).map(Id::name).or_else(|| found.get(name));
        let (destination, administrator, skipped) = match (managed, location) {
            (Some(configuration), _) => {
                let (password, skipped) = match requested.then(|| stored.instance.secrets.get(&Generated::Password)) {
                    None => (None, None),
                    Some(None) => (None, Some(format!("state holds no administrator password for {}. Where the supplier issues that login, rotate it there", configuration.provider))),
                    Some(Some(former)) => (Some(PasswordChange { former: former.clone(), next: draw(Generated::Password, &mut UnwrapErr(SysRng)) }), None),
                };
                if clients.is_empty() && password.is_none() {
                    return Ok((None, skipped.map(|reason| (address, reason))));
                }
                let observing = recorded.is_observed() && clients.iter().any(|client| !client.dormant);
                let collector = configuration.collector(recorded).filter(|_| observing).cloned();
                let server = state.object(&address).cloned().ok_or_else(|| refused(&address, "its managed PostgreSQL server is absent"))?;
                (Destination::Hosted { server: Box::new(server), collector, password }, None, skipped)
            }
            (None, Some(machine)) if let Some(reason) = away.exemption(machine) => return Ok((None, Some((address, reason)))),
            (None, Some(machine)) => (Destination::Machine(machine.clone().try_into()?), local.then(|| Administrator::prepare(stored, engine)).transpose()?, None),
            (None, None) if let Some(reason) = away.0.keys().find_map(|machine| away.exemption(machine.name())).filter(|_| clients.iter().any(|client| !client.dormant)) =>
                return Ok((None, Some((address, reason)))),
            (None, None) => {
                let ephemeral = !stored.instance.keeps_data();
                (clients.is_empty() || ephemeral && clients.iter().all(|client| client.dormant)).ok_or_else(|| refused(&address, "the recorded service has no machine or supplier"))?;
                let stopped = ephemeral && state.is_stopped() && matches!(engine, ServiceEngine::Valkey | ServiceEngine::Redis);
                let skipped = (local && !stopped).then(|| "the administrator has no recorded machine or running server".to_owned());
                (Destination::Dormant, (local && stopped).then(|| Administrator::prepare(stored, engine)).transpose()?, skipped)
            }
        };
        let skipped = skipped.map(|reason| (address.clone(), reason));
        let service = Service { instance: name.clone().into(), address, destination, administrator, engine, clients };
        Ok::<_, DeploymentError>((Some(service), skipped))
    });
    let prepared = preparing.collect::<Result<Vec<_>, _>>()?;
    let (services, skipped): (Vec<_>, Vec<_>) = prepared.into_iter().unzip();
    unsupported.extend(skipped.into_iter().flatten());
    let services = services.into_iter().flatten().filter(|service| service.owners().next().is_some()).collect::<Vec<_>>();
    let connections = operator.connections(recorded);
    let used = services.iter().filter(|service| service.clients.iter().any(|client| !client.dormant));
    let used = used.filter_map(|service| Some((service, service.machine()?)));
    let answering = stream::iter(used).map(async |(service, name)| {
        let machine = recorded.machines.iter().find(|machine| machine.id == *name).ok_or_else(|| refused(&service.address, "has no machine in the recorded declaration"))?;
        let docker = connections.docker(machine, state).await?;
        let target = ServiceTarget { docker: &docker, project: &operator.project, stored: state.writer(&service.instance)?, bound: run.parallel };
        target.running(state).await?.ok_or_else(|| refused(&service.address, "programs use it, and no running container serves it"))
    });
    answering.buffered(run.parallel.get()).try_collect::<Vec<()>>().await?;
    Ok((services, affected_apps, workloads, unsupported))
}

// --- [SERVERS]

async fn locations(run: &Run, operator: &Operator<'_>, named: &Environment, (state, away): (&Snapshot, &OutOfService), instances: &BTreeSet<Name>) -> Result<BTreeMap<Name, Name>, DeploymentError> {
    let connections = operator.connections(named);
    let units = instances.iter().map(|name| (operator.project.container_name(name), name)).collect::<BTreeMap<_, _>>();
    let machines = named.machines.iter().filter(|machine| state.hosts.contains_key(&machine.id) && !away.holds(&machine.id));
    let listed = stream::iter(machines).map(async |machine| {
        let docker = connections.docker(machine, state).await?;
        let seen = docker.project_containers(&operator.project).await?;
        let own = seen.iter().filter(|held| held.state == Some(bollard::models::ContainerSummaryStateEnum::RUNNING));
        let located = own.filter_map(|held| {
            let name = *units.get(names(held).next()?)?;
            Some((name.clone(), machine.id.name().clone()))
        });
        Ok::<_, DeploymentError>(located.collect::<Vec<_>>())
    });
    let copies = listed.buffered(run.parallel.get()).try_collect::<Vec<_>>().await?.into_iter().flatten().into_group_map();
    copies
        .into_iter()
        .map(|(name, observed)| {
            let machine =
                observed.into_iter().exactly_one().map_err(|_| DeploymentError::Unsupported { target: name.clone(), reason: "its service is running on more than one machine".to_owned() })?;
            Ok((name, machine))
        })
        .collect()
}

impl ServiceTarget<'_> {
    async fn rotating(self, run: &Run, state: &Snapshot, isolated: bool, change: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let live = run.bounded(async || self.running(state).await).await?;
        match (live, isolated, self.stored.instance.keeps_data()) {
            (true, ..) => run.bounded(async || change(self).await).await,
            (false, true, true) => {
                let occupants = run.bounded(async || self.occupants().await).await?;
                (!occupants.is_running()).ok_or_else(|| refused(&state.services.address(self.stored.name), "another container is using its volume"))?;
                self.reached(&occupants, async |server| run.bounded(async || change(server).await).await).await
            }
            (false, true, false) => Ok(()),
            (false, false, _) => Err(refused(&state.services.address(self.stored.name), format!("no running service container owns {}", self.container()))),
        }
    }

    async fn running(self, state: &Snapshot) -> Result<bool, DeploymentError> {
        let (unit, name, engine) = (self.container(), self.stored.name, ServiceEngine::from(&self.stored.ownership()?.engine));
        let address = state.services.address(name);
        let container = self.docker.container(&unit).await?;
        if let Some(held) = &container {
            let owner = held.labels();
            let ours = self.project.owns(owner) && service_engine(owner) == Some(engine);
            ours.ok_or_else(|| refused(&address, format!("container {unit} belongs to another service")))?;
        }
        let running = container.as_ref().filter(|held| held.is_running());
        let live = running.is_some_and(|held| !Self::is_isolated(self.project, name, held.labels()));
        let Some(retained) = state.member_volume(self.stored) else {
            return (!self.stored.instance.keeps_data()).then_some(live).ok_or_else(|| refused(&address, "the service has no recorded data volume"));
        };
        let volume = RecordedVolume::of(state, retained)?.observe(self.project, self.docker, EngineHome::System).await?;
        let volume = volume.ok_or_else(|| refused(&address, format!("volume {} is absent", retained.name())))?.name;
        (self.volume() == volume).ok_or_else(|| refused(&address, format!("volume {volume} no longer belongs to this service")))?;
        let mounted = running.is_none_or(|held| held.inspection.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&volume)));
        mounted.then_some(live).ok_or_else(|| refused(&address, format!("container {unit} no longer mounts volume {volume}")))
    }
}
