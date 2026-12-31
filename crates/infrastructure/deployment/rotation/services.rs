use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, RecordedName, Segment};
use zirbana_managed_databases::servers::AdministratorSource;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::Bindings;
use zirbana_placement::postgres::{EngineRole, engine_role, role_names};
use zirbana_placement::services::Hosting;
use zirbana_postgres::databases::ServerSpec;
use zirbana_postgres::roles::LoginState;

use super::{OpenRotation, Selection, is_silent, keeps};
use crate::DeploymentError;
use crate::containers::volumes::records::RecordedVolume;
use crate::definition::target::{Apps, placement};
use crate::errors::refused;
use crate::host::ownership::service_engine;
use crate::host::paths::EngineHome;
use crate::host::{Run, each};
use crate::operator::Claimed;
use crate::services::ServiceTarget;
use crate::services::credentials::Change;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::state::Snapshot;
use crate::state::generations::{GivenLogin, app_logins, login_roles, program_logins};
use crate::state::record::{self, Instance, InstanceRecord};
use crate::state::work::Work;
use crate::state::work::databases::Share;
use crate::state::work::rotation::{Client, Destination, Direction, Phase, Replacement, Service};

// --- [TYPES] ---------------------------------------------------------------------------

struct Request<'instance> {
    instance: &'instance Name,
    address: Address,
    engine: Option<ServiceEngine>,
    share: &'instance str,
    object: &'instance str,
    role: String,
    owners: BTreeSet<Address>,
    apps: Apps = BTreeSet::new(),
    workloads: BTreeSet<Address> = BTreeSet::new(),
}

impl<'instance> Request<'instance> {
    fn given<Machines>(GivenLogin { consumer, binding, role }: GivenLogin<'instance, Hosting<Machines>>) -> Self {
        let (instance, share) = (binding.instance, binding.share);
        let engine = match &instance.hosting {
            Hosting::Machines { engine, .. } => Some(*engine),
            Hosting::Provider { .. } if crate::services::hosted::managed(instance).is_some() => Some(ServiceEngine::Postgres),
            Hosting::Provider { .. } | Hosting::Unserved(_) => None,
        };
        let owners = BTreeSet::from([consumer, binding.principal.clone()]);
        Self { instance: instance.name(), address: instance.address(), engine, share: &share.native_name, object: share.object(), role, owners, .. }
    }

    fn recorded(instance: &'instance Name, held: &'instance Instance, state: &'instance Snapshot) -> impl Iterator<Item = Self> {
        held.ownership.as_deref().into_iter().flat_map(move |ownership| {
            let engine = ServiceEngine::from(&ownership.engine);
            let shares = ownership.shares.iter().flat_map(move |(share, owner)| {
                let work = state.work(owner);
                let origin = work.and_then(Work::of::<Share>).and_then(|share| share.origin.id());
                roles(engine, share, owner, work).map(move |(role, owners)| (share.as_str(), origin.unwrap_or(share), role, owners))
            });
            let readers = ownership.readers.iter().flat_map(move |(login, reader)| {
                let owners = BTreeSet::from([reader.owner.clone()]);
                login_roles(login, engine == ServiceEngine::Postgres).map(move |role| (login.as_str(), reader.object.as_str(), role, owners.clone()))
            });
            let recorded = shares.chain(readers).filter(move |(.., role, _)| held.shares.contains_key(role));
            recorded.map(move |(share, object, role, owners)| Self { instance, address: held.address(instance), engine: Some(engine), share, object, role, owners, .. })
        })
    }

    fn joined(self, other: Self) -> Self {
        let Self { owners, apps, workloads, .. } = other;
        Self { owners: self.owners.into_iter().chain(owners).collect(), apps: self.apps.into_iter().chain(apps).collect(), workloads: self.workloads.into_iter().chain(workloads).collect(), ..self }
    }

    fn is_revoked(&self, held: &Instance) -> bool {
        let alias = held.credentials.logins.get(&self.role).map(|login| login.object.as_str());
        [self.share, self.role.as_str()].into_iter().chain(alias).any(|name| held.credentials.revoked.contains(name))
    }

    fn selected_by(&self, address: &Address) -> bool {
        address.contains(&self.address)
            || self.owners.iter().any(|owner| address.contains(owner))
            || matches!(address.segments(), [Segment::App(name)] if self.apps.iter().any(|app| app.name() == name))
    }

    fn issue(self, state: &Snapshot, active: &BTreeSet<(&Name, &Address)>) -> Result<(Name, [Client; 1]), DeploymentError> {
        let dormant = self.apps.is_empty() && self.workloads.is_empty() && self.owners.iter().all(|owner| !active.contains(&(self.instance, owner)));
        let Self { instance, address, engine, object, role, owners, .. } = self;
        let held = state.services.stored(instance)?;
        (engine.is_some() && held.instance.engine().map(ServiceEngine::from) == engine).ok_or_else(|| refused(&address, "its recorded engine and its running declaration differ"))?;
        (!held.instance.credentials.passing.contains_key(&role)).ok_or_else(|| refused(&address, "a login of it still passes to another app. Run `apply` first"))?;
        let unrecorded = held.missing(format!("login of `{role}`"));
        Ok((instance.clone(), [Client { owners, dormant, ..Client::new(held.instance, role, object).ok_or(unrecorded)? }]))
    }
}

#[derive(Default)]
struct Logins {
    apps: Apps,
    workloads: BTreeSet<Address>,
    clients: BTreeMap<Name, Vec<Client>>,
    kept: BTreeMap<Address, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

fn roles<'share>(engine: ServiceEngine, share: &str, owner: &'share Address, work: Option<&'share Work>) -> impl Iterator<Item = (String, BTreeSet<Address>)> {
    let is_database = engine == ServiceEngine::Postgres;
    let direct = login_roles(share, is_database).chain(is_database.then(|| engine_role(share, EngineRole::Migrator))).map(move |role| (role, BTreeSet::from([owner.clone()])));
    let messages = work.and_then(Work::of::<Share>).into_iter().flat_map(|share| share.kind.messages());
    let senders = messages.flat_map(|message| message.delivery.senders().map(move |(address, sender)| (sender.role.clone(), BTreeSet::from([address.clone(), message.name.clone()]))));
    direct.chain(senders)
}

const fn supported(engine: ServiceEngine) -> bool { matches!(engine, ServiceEngine::Postgres | ServiceEngine::Valkey | ServiceEngine::Redis | ServiceEngine::Seaweedfs | ServiceEngine::Rustfs) }

impl Selection<'_> {
    fn logins(&self) -> Result<Logins, DeploymentError> {
        let Self { state, requested, .. } = *self;
        let intended = self.operator.restored(state)?;
        let operator = self.operator.with_document(&intended.document)?;
        let running = (!state.is_stopped()).then_some(state);
        let placement = running.map(|state| placement(operator.document, operator.environment, &state.native())).transpose()?;
        let instances = placement.as_ref().map_or_default(|intent| intent.resources.instances.as_slice());
        let (view, values, bindings, released) = (operator.view, operator.values(), Bindings::new(instances), running.map_or_default(Snapshot::running));

        let apps = operator.document.apps.iter().filter(|app| released.contains_key(app.id.name()));
        let given = apps.flat_map(|app| app_logins(values, &bindings, app).map_ok(move |login| Request { apps: BTreeSet::from([app.id.clone()]), ..Request::given(login) }));
        let given = given.collect::<Result<Vec<_>, _>>()?;
        let is_workload = |address: &Address| matches!(address.kind(), Kind::Container | Kind::Daemon) && state.work(address).is_some();
        let workloads = values.programs().filter(|program| running.is_some() && is_workload(program.owner()));
        let workloads = workloads.flat_map(|program| {
            let workload = program.owner().clone();
            program_logins(view, &bindings, &program).map(|login| Request { workloads: BTreeSet::from([workload.clone()]), ..Request::given(login) }).collect::<Vec<_>>()
        });
        let recorded = state.services.instances.iter().flat_map(|(RecordedName(instance), held)| Request::recorded(instance, held, state));
        let requests = given.into_iter().chain(workloads).chain(recorded).filter(|request| state.services.instances.get(request.instance).is_none_or(|held| !request.is_revoked(held)));
        let requests = grouped::<_, _, Vec<_>>(requests.map(|request| ((request.instance, request.role.clone()), [request])));
        let requests = requests.into_values().filter_map(|requests| requests.into_iter().reduce(Request::joined));

        let selected = requests.filter(|request| requested.is_empty() || requested.iter().any(|address| request.selected_by(address)));
        let (ready, unavailable): (Vec<_>, Vec<_>) = selected.partition_map(|request| {
            let exemption = || self.exemption(state.writer(request.instance).ok()?.machine?);
            let refusal = if request.engine.is_some_and(supported) { exemption() } else { Some("this supplier has no managed rotation operation".to_owned()) };
            match refusal {
                None => Either::Left(request),
                Some(reason) => Either::Right((request, reason)),
            }
        });
        let unsupported = unavailable.iter().flat_map(|(request, reason)| {
            let explicit = requested.iter().filter(move |address| request.selected_by(address));
            iter::chain(requested.is_empty().then_some(&request.address), explicit).map(move |address| (address.clone(), reason.clone()))
        });
        let foreign = view.apps().flat_map(|app| app.resources.keys().filter_map(move |key| Some((app.address(key)?, view.endpoint(app, key)?.1))));
        let foreign = foreign
            .filter(|(address, _)| requested.iter().any(|wanted| wanted.contains(address)))
            .map(|(address, endpoint)| (address, format!("its login belongs to `{}`, who runs the server", endpoint.owner)));
        let active = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), &share.owner))).collect::<BTreeSet<_>>();
        Ok(Logins {
            apps: ready.iter().flat_map(|request| &request.apps).cloned().collect(),
            workloads: ready.iter().flat_map(|request| &request.workloads).cloned().collect(),
            clients: ready.into_iter().map(|request| request.issue(state, &active)).collect::<Result<Vec<_>, _>>().map(grouped)?,
            kept: unsupported.chain(foreign).collect(),
        })
    }

    pub(super) async fn services(&self) -> Result<(Vec<Service>, Apps, BTreeSet<Address>, BTreeMap<Address, String>), DeploymentError> {
        let is_consumer = |address: &Address| !matches!(address.segments(), [Segment::Machine(_)] | [Segment::Instance(_), Segment::Runtime]);
        let reads_clients = self.requested.is_empty() || self.requested.iter().any(is_consumer);
        let Logins { mut clients, apps, workloads, mut kept } = if reads_clients { self.logins()? } else { Logins::default() };
        let recorded = self.state.services.instances.iter().filter(|(_, instance)| instance.engine().is_some());
        let recorded = recorded.map(|(name, instance)| (InstanceRecord { name, instance }, instance.address(name).child(Segment::Runtime), clients.remove::<Name>(name).unwrap_or_default()));
        let preparing = each(recorded.collect::<Vec<_>>(), self.operator.run.parallel, async |(stored, address, clients)| {
            let prepared = self.prepare(stored, &address, clients).await?;
            Ok::<_, DeploymentError>((prepared, address))
        });
        let mut services = Vec::new();
        for ((service, reason), address) in DeploymentError::collected(preparing.await)? {
            services.extend(service);
            kept.extend(reason.map(|reason| (address, reason)));
        }
        Ok((services, apps, workloads, kept))
    }

    async fn prepare(&self, stored: InstanceRecord<'_>, address: &Address, clients: Vec<Client>) -> Result<(Option<Service>, Option<String>), DeploymentError> {
        let Self { operator, state, requested, .. } = *self;
        let (hosted, ownership) = (state.hosted_server(address), stored.ownership()?);
        let is_requested = supported((&ownership.engine).into()) && self.includes(address);
        let has_login = is_requested && stored.instance.secrets.contains_key(&Generated::Password);
        let unrecorded = match (hosted, &ownership.engine) {
            (Some(configuration), _) if is_requested && !has_login =>
                Some(format!("state holds no administrator password for {}. Where the supplier issues that login, rotate it there", configuration.provider)),
            (None, record::Engine::ObjectStorage(_)) if is_requested && clients.is_empty() && !requested.is_empty() =>
                Some("its root login stands in its container alone, and a new container draws another".to_owned()),
            _ => None,
        };
        if !has_login && clients.is_empty() {
            return Ok((None, unrecorded));
        }

        let is_used = clients.iter().any(|client| !client.dormant);
        let member = state.writer(stored.name).ok().and_then(|member| Some((member, member.machine?)));
        let (destination, is_reached) = match (hosted, member) {
            (Some(configuration), _) => {
                let server = state.object(address).cloned().ok_or_else(|| refused(address, "its managed PostgreSQL server is absent"))?;
                let collector = configuration.collector(operator.environment).filter(|_| operator.environment.is_observed() && is_used).cloned();
                (Destination::Hosted { server: Box::new(server), collector }, true)
            }
            (None, Some((_, machine))) if let Some(reason) = self.exemption(machine) => return Ok((None, Some(reason))),
            (None, member) => {
                let keeps_data = stored.instance.keeps_data();
                (member.is_some() || !keeps_data || clients.is_empty()).ok_or_else(|| refused(address, "the recorded service has no machine or supplier"))?;
                let is_running = match member {
                    Some((member, machine)) if is_used || !keeps_data => match operator.docker(operator.require(machine)?, state).await {
                        Err(error) if is_silent(&error) => return Ok((None, Some(keeps("silent")))),
                        docker => ServiceTarget { docker: &docker?, stored: member }.running(state).await?,
                    },
                    _ => false,
                };
                (is_running || !is_used).ok_or_else(|| refused(address, "programs use it, and no running container serves it"))?;
                let is_startable = state.is_stopped() && matches!(ownership.engine, record::Engine::KeyValue(_));
                let destination = member.filter(|_| is_running || keeps_data).map_or(Destination::Dormant, |(_, machine)| Destination::Machine(machine.clone()));
                let is_reached = is_startable || matches!(destination, Destination::Machine(_));
                (destination, is_reached)
            }
        };
        let administrator = if has_login && is_reached { Replacement::administrator(stored, hosted.is_some())? } else { None };
        let unreached = (has_login && !is_reached).then(|| "the administrator has no recorded machine or running server".to_owned());
        let has_relays = administrator.is_some() && matches!((&destination, &ownership.engine), (Destination::Machine(_), record::Engine::Postgres(_)));
        let relays = ownership.shares.keys().filter(|_| has_relays).filter_map(|database| Client::new(stored.instance, engine_role(database, EngineRole::Mover), database));
        let clients = clients.into_iter().chain(relays.map(|relay| Client { owners: BTreeSet::from([address.clone()]), ..relay })).collect::<Vec<_>>();
        let is_changing = administrator.is_some() || !clients.is_empty();
        let service = Service { instance: stored.name.clone().into(), address: address.clone(), destination, administrator, clients };
        Ok((is_changing.then_some(service), unrecorded.or(unreached)))
    }
}

// --- [SERVERS]

impl Service {
    pub(super) async fn change(&self, claimed: &Claimed<'_>, on: Option<&Id<{ Kind::Machine }>>, change: Change, phase: Phase, rotation: Uuid) -> Result<(), DeploymentError> {
        if matches!(self.destination, Destination::Dormant) {
            return Ok(());
        }
        let (run, claim, state) = (claimed.run, claimed.claim, claimed.claim.with_current_writers().await?);
        let is_settled = self.is_settled(state.services.stored(&self.instance)?.instance, phase, rotation);
        is_settled.ok_or_else(|| refused(&self.address, "its recorded login or engine changed during rotation"))?;
        if let Destination::Hosted { server, .. } = &self.destination {
            (state.object(&self.address) == Some(&**server)).ok_or_else(|| refused(&self.address, "its recorded PostgreSQL server changed during rotation"))?;
            return self.change_hosted(claimed, &state, change).await;
        }
        let stored = state.writer(&self.instance)?;
        let machine = stored.machine.filter(|machine| Some(*machine) == on);
        let machine = machine.ok_or_else(|| refused(&self.address, "its server stopped writing meanwhile. Run the rotation again, and it goes on at the server that writes now"))?;
        let docker = claim.fenced(run.bounded(async || claimed.docker(claimed.require(machine)?, &state).await).await?);
        let target = ServiceTarget { docker: &docker, stored };
        let is_isolated = change == Change::End(Direction::Back) || !self.is_used();
        claim.admit().await?;
        let changing = target.rotating(run, &state, is_isolated, async |server| {
            let administrator = || OptionFuture::from(self.administrator.as_ref().map(|login| server.change_administrator(login, change)));
            let clients = async |unused: &BTreeSet<String>| {
                for client in self.clients.iter().filter(|client| !unused.contains(&client.role)) {
                    claim.admit().await?;
                    client.change(claimed, &state, server, change).await?;
                }
                Ok::<_, DeploymentError>(())
            };
            match change {
                Change::Issue => {
                    administrator().await.transpose()?;
                    clients(&self.drop_unused_relays(claimed, server).await?).await
                }
                Change::End(_) => {
                    clients(&BTreeSet::new()).await?;
                    administrator().await.transpose().map(drop)
                }
            }
        });
        Box::pin(changing).await
    }

    async fn change_hosted(&self, claimed: &Claimed<'_>, state: &Snapshot, change: Change) -> Result<(), DeploymentError> {
        if let (Some(Replacement { former, next }), Change::End(Direction::Forward)) = (&self.administrator, change) {
            let mut unchanged = state.clone();
            unchanged.services.instances.get_mut(&self.instance).into_iter().for_each(|held| drop(held.secrets.insert(Generated::Password, former.password.clone())));
            claimed.claim.admit().await?;
            let changing = claimed.administer((&unchanged).into(), &self.instance, async |server| {
                let is_ours = server.hosted.is_some_and(|hosted| hosted.service.capabilities().administrator == AdministratorSource::Caller);
                is_ours.ok_or_else(|| refused(&self.address, "the provider supplies its administrator login"))?;
                Ok(server.change_password(&next.password).await?)
            });
            Box::pin(changing).await?;
        }
        if self.clients.is_empty() {
            return Ok(());
        }
        let placed = match change {
            Change::Issue => None,
            Change::End(_) => Some(placement(claimed.document, claimed.environment, &state.native())?),
        };
        let instances = placed.as_ref().map_or_default(|placed| placed.resources.instances.as_slice());
        let instance = instances.iter().find(|instance| *instance.name() == *self.instance);
        let exchange = OptionFuture::from(instance.map(|_| Box::pin(MessageExchange::read(claimed, instances, claimed.claim.into(), |_| true)))).await.unwrap_or_default();
        let changing =
            claimed.administer(claimed.claim.into(), &self.instance, async |server| server.change_logins(claimed.claim, &self.clients, change, instance.map(|instance| (instance, &exchange))).await);
        Box::pin(changing).await
    }

    async fn drop_unused_relays(&self, claimed: &Claimed<'_>, target: ServiceTarget<'_>) -> Result<BTreeSet<String>, DeploymentError> {
        let relays = self.clients.iter().filter(|client| client.is_relay()).filter_map(|client| Some((client, client.login()?))).collect::<Vec<_>>();
        if relays.is_empty() {
            return Ok(BTreeSet::new());
        }
        let recorded = relays.iter().map(|(client, login)| {
            let mut roles = role_names(&client.object);
            roles.additional.extend([login.former.user.clone(), login.next.user.clone()]);
            (client.object.clone(), roles)
        });
        let live = target.postgres()?.observe(&ServerSpec { recorded: &recorded.collect::<Vec<_>>(), .. }).await?;
        DeploymentError::all(live.unread.into_values().map(DeploymentError::from))?;
        let unused = relays.into_iter().filter_map(|(client, login)| {
            let [principal, former, next] = [&client.role, &login.former.user, &login.next.user].map(|user| live.roles.get(user));
            let is_managed = [principal, former, next].into_iter().flatten().all(Result::is_ok);
            let is_active = [former, next].into_iter().flatten().flatten().any(|role| role.login == LoginState::Active);
            let is_used = is_managed && is_active && principal.is_some() && live.databases.contains_key(&client.object);
            (!is_used).then(|| (client.role.clone(), (!is_managed).then_some(client.object.as_str())))
        });
        let unused = unused.collect::<BTreeMap<_, _>>();
        let external = unused.values().flatten().join(", ");
        let revising = OpenRotation::revise(claimed.claim, |rotation| {
            rotation.credentials.services.iter_mut().filter(|service| service.instance == self.instance).for_each(|service| service.clients.retain(|client| !unused.contains_key(&client.role)));
            rotation.progress.unsupported.extend((!external.is_empty()).then(|| (self.address.clone(), format!("the relay logins for {external} are no longer managed"))));
        });
        revising.await?;
        Ok(unused.into_keys().collect())
    }
}

impl ServiceTarget<'_> {
    async fn rotating(self, run: &Run, state: &Snapshot, is_isolated: bool, change: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let is_running = run.bounded(async || self.running(state).await).await?;
        match (is_running, is_isolated, self.stored.instance.keeps_data()) {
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
            let ours = self.docker.project.owns(owner) && service_engine(owner) == Some(engine);
            ours.ok_or_else(|| refused(&address, format!("container {unit} belongs to another service")))?;
        }
        let running = container.as_ref().filter(|held| held.is_running());
        let live = running.is_some_and(|held| !Self::is_isolated(&self.docker.project, name, held.labels()));
        let Some(retained) = state.member_volume(self.stored) else {
            return (!self.stored.instance.keeps_data()).then_some(live).ok_or_else(|| refused(&address, "the service has no recorded data volume"));
        };
        let volume = RecordedVolume::of(state, retained)?.observe(self.docker, EngineHome::System).await?;
        let volume = volume.ok_or_else(|| refused(&address, format!("volume {} is absent", retained.name())))?.name;
        (self.volume() == volume).ok_or_else(|| refused(&address, format!("volume {volume} no longer belongs to this service")))?;
        let mounted = running.is_none_or(|held| held.volumes().any(|held| held == volume));
        mounted.then_some(live).ok_or_else(|| refused(&address, format!("container {unit} no longer mounts volume {volume}")))
    }
}
