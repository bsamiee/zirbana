use core::cmp::Ordering;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, RecordedName, Segment};
use zirbana_managed_databases::servers::AdministratorSource;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::Bindings;
use zirbana_placement::postgres::{EngineRole, role_names};
use zirbana_postgres::databases::ServerSpec;
use zirbana_postgres::roles::LoginState;

use super::{OpenRotation, Selection, is_silent, keeps};
use crate::DeploymentError;
use crate::containers::volumes::records::RecordedVolume;
use crate::errors::refused;
use crate::host::ownership::service_engine;
use crate::host::paths::EngineHome;
use crate::host::{Run, each};
use crate::operator::Claimed;
use crate::services::ServiceTarget;
use crate::services::credentials::Change;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::state::Snapshot;
use crate::state::generations::{GivenLogin, app_logins, program_logins};
use crate::state::logins::{Credential, Direction, Login, Phase, Renewal};
use crate::state::record::{self, Instance, InstanceRecord};
use crate::state::work::databases::Share;
use crate::state::work::servers::HostedServer;

// --- [TYPES] ---------------------------------------------------------------------------

struct Client {
    owners: BTreeSet<Address>,
    is_dormant: bool = false,
}

struct Request<'instance> {
    instance: &'instance Name,
    address: Address,
    role: String,
    owners: BTreeSet<Address>,
    programs: BTreeSet<Address> = BTreeSet::new(),
}

impl<'instance> Request<'instance> {
    fn given<P>(GivenLogin { consumer, binding, role }: GivenLogin<'instance, P>, program: Address) -> Self {
        let owners = BTreeSet::from([consumer, binding.principal.clone()]);
        Self { instance: binding.instance.name(), address: binding.instance.address(), role, owners, programs: BTreeSet::from([program]) }
    }

    fn recorded(instance: &'instance Name, held: &'instance Instance, state: &'instance Snapshot) -> impl Iterator<Item = Self> {
        let relays = held.engine_roles(EngineRole::Mover);
        let direct =
            held.ownership.iter().flat_map(|ownership| ownership.logins()).flat_map(move |(share, owner)| held.roles(share).into_iter().map(move |role| (role, BTreeSet::from([owner.clone()]))));
        let messages = held.owners().filter_map(move |owner| state.work_of::<Share>(owner)).flat_map(|share| share.kind.messages());
        let senders = messages.flat_map(|message| message.delivery.senders().map(move |(address, sender)| (sender.role.clone(), BTreeSet::from([address.clone(), message.name.clone()]))));
        let recorded = direct.chain(senders).filter(move |(role, _)| held.logins.contains_key(role) && !relays.contains(role));
        recorded.map(move |(role, owners)| Self { instance, address: held.address(instance), role, owners, .. })
    }

    fn compare(&self, other: &Self) -> Ordering { (self.instance, &self.role).cmp(&(other.instance, &other.role)) }

    fn joined(self, Self { owners, programs, .. }: Self) -> Self {
        Self { owners: self.owners.into_iter().chain(owners).collect(), programs: self.programs.into_iter().chain(programs).collect(), ..self }
    }

    fn selected_by(&self, address: &Address) -> bool { address.contains(&self.address) || self.owners.iter().any(|owner| address.contains(owner)) || self.programs.contains(address) }

    fn recorded_login<'state>(&self, state: &'state Snapshot) -> Option<&'state Login> { state.services.instances.get(self.instance)?.logins.get(&self.role) }

    fn issue(self, state: &Snapshot, active: &BTreeSet<(&Name, &Address)>) -> Result<(Name, [(String, Client); 1]), DeploymentError> {
        let is_dormant = self.programs.is_empty() && self.owners.iter().all(|owner| !active.contains(&(self.instance, owner)));
        self.recorded_login(state).is_none_or(|login| login.next.is_none()).ok_or_else(|| refused(&self.address, "a login of it still passes to another app. Run `apply` first"))?;
        Ok((self.instance.clone(), [(self.role, Client { owners: self.owners, is_dormant })]))
    }
}

#[derive(Default)]
struct Logins {
    programs: BTreeSet<Address>,
    clients: BTreeMap<Name, BTreeMap<String, Client>>,
    kept: BTreeMap<Address, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

fn issued(login: &Login) -> impl Iterator<Item = &str> { iter::once(&login.credential).chain(login.next.as_ref().map(|next| &next.credential)).filter_map(Credential::user) }

impl Selection<'_> {
    fn logins(&self) -> Result<Logins, DeploymentError> {
        let Self { state, requested, .. } = *self;
        let intended = self.operator.restored(state)?;
        let operator = self.operator.with_document(&intended.document)?;
        let running = (!state.is_stopped()).then_some(state);
        let placement = running.map(|state| state.intent(&operator)).transpose()?;
        let instances = placement.as_ref().map_or_default(|intent| intent.resources.instances.as_slice());
        let (view, values, bindings, released) = (&operator.view, operator.values(), Bindings::new(instances), running.map_or_default(Snapshot::running));

        let apps = operator.document.apps.iter().filter(|app| released.contains_key(app.id.name()));
        let given = apps.flat_map(|app| app_logins(values, &bindings, app).map_ok(move |login| Request::given(login, Address::from(&app.id))));
        let given = given.collect::<Result<Vec<_>, _>>()?;
        let is_workload = |address: &Address| matches!(address.kind(), Kind::Container | Kind::Daemon) && state.work(address).is_some();
        let workloads = values.programs().filter(|program| running.is_some() && is_workload(program.owner()));
        let workloads = workloads.flat_map(|program| program_logins(view, &bindings, &program).map(|login| Request::given(login, program.owner().clone())).collect::<Vec<_>>());
        let recorded = state.services.instances.iter().flat_map(|(RecordedName(instance), held)| Request::recorded(instance, held, state));
        let requests = given.into_iter().chain(workloads).chain(recorded).filter(|request| state.services.instances.get(request.instance).is_none_or(|held| !held.is_revoked(&request.role)));
        let requests = requests.into_grouping_map_by(|request| (request.instance, request.role.clone())).reduce(|former, _, next| former.joined(next));

        let selected = requests.into_values().sorted_by(Request::compare).filter(|request| requested.is_empty() || requested.iter().any(|address| request.selected_by(address)));
        let (ready, unavailable): (Vec<_>, Vec<_>) = selected.partition_map(|request| {
            let exemption = || self.exemption(state.writing_machine(request.instance)?);
            let refusal = if request.recorded_login(state).is_some() { exemption() } else { Some("state holds no login of it. Where its supplier issues that login, rotate it there".to_owned()) };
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
            programs: ready.iter().flat_map(|request| &request.programs).cloned().collect(),
            clients: ready.into_iter().map(|request| request.issue(state, &active)).collect::<Result<Vec<_>, _>>().map(grouped)?,
            kept: unsupported.chain(foreign).collect(),
        })
    }

    pub(super) async fn services(&self, rotation: Uuid) -> Result<(BTreeMap<RecordedName, Instance>, BTreeSet<Address>, BTreeMap<Address, String>), DeploymentError> {
        let is_consumer = |address: &Address| !matches!(address.segments(), [Segment::Machine(_)] | [Segment::Instance(_), Segment::Runtime]);
        let reads_clients = self.requested.is_empty() || self.requested.iter().any(is_consumer);
        let Logins { mut clients, programs, mut kept } = if reads_clients { self.logins()? } else { Logins::default() };
        let recorded = self.state.services.instances.iter().filter(|(_, instance)| instance.engine().is_some());
        let recorded = recorded.map(|(name, instance)| (InstanceRecord { name, instance }, instance.address(name).child(Segment::Runtime), clients.remove::<Name>(name).unwrap_or_default()));
        let preparing = each(recorded.collect::<Vec<_>>(), self.operator.run.parallel, async |(stored, address, clients)| {
            let (renewed, reason) = self.prepare(rotation, stored, &address, clients).await?;
            Ok::<_, DeploymentError>((renewed.map(|renewed| (stored.name.clone().into(), renewed)), reason.map(|reason| (address, reason))))
        });
        let (renewed, unrenewed): (Vec<_>, Vec<_>) = DeploymentError::collected::<_, Vec<_>>(preparing.await)?.into_iter().unzip();
        kept.extend(unrenewed.into_iter().flatten());
        Ok((renewed.into_iter().flatten().collect(), programs, kept))
    }

    async fn prepare(&self, rotation: Uuid, stored: InstanceRecord<'_>, address: &Address, clients: BTreeMap<String, Client>) -> Result<(Option<Instance>, Option<String>), DeploymentError> {
        let Self { operator, state, requested, .. } = *self;
        let (hosted, ownership) = (state.hosted_server(address), stored.ownership()?);
        let is_requested = self.includes(address);
        let has_login = is_requested && stored.instance.administrator.is_some();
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

        let is_used = clients.values().any(|client| !client.is_dormant);
        let member = state.writer(stored.name).ok().and_then(|member| Some((member, member.machine?)));
        let (is_served, is_reached) = match (hosted, member) {
            (Some(_), _) => {
                state.object(address).ok_or_else(|| refused(address, "its managed PostgreSQL server is absent"))?;
                (false, true)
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
                let is_served = member.is_some() && (is_running || keeps_data);
                (is_served, is_startable || is_served)
            }
        };
        let has_administrator = has_login && is_reached;
        let unreached = (has_login && !is_reached).then(|| "the administrator has no recorded machine or running server".to_owned());
        let managed = || Client { owners: BTreeSet::from([address.clone()]), .. };
        let [relays, migrators] = [EngineRole::Mover, EngineRole::Migrator].map(|role| stored.instance.engine_roles(role));
        let relays = relays.into_iter().filter(|_| has_administrator && is_served).map(|relay| (relay, managed()));
        let mut clients = clients.into_iter().chain(relays).collect::<BTreeMap<_, _>>();
        let mut renewed = stored.instance.clone();
        let own = renewed.logins.iter_mut().filter_map(|(role, login)| Some((login, migrators.contains(role), clients.remove(role)?)));
        let administrator = renewed.administrator.iter_mut().filter(|_| has_administrator).map(|login| (login, hosted.is_some(), managed()));
        own.chain(administrator).for_each(|(login, keeps_user, Client { owners, is_dormant })| {
            let user = login.credential.user().filter(|_| keeps_user).map(str::to_owned);
            login.renew(user, |credential| Renewal { credential, generation: rotation, phase: Phase::Issuing, is_dormant, owners });
        });
        let is_changing = renewed.rotating_mut().next().is_some();
        Ok((is_changing.then_some(renewed), unrecorded.or(unreached)))
    }
}

// --- [SERVERS]

#[derive(Clone, Copy, derive_more::Deref)]
pub(super) struct RotatingServer<'state> {
    #[deref]
    stored: InstanceRecord<'state>,
    state: &'state Snapshot,
}

impl Snapshot {
    pub(super) fn rotating_servers(&self) -> impl Iterator<Item = RotatingServer<'_>> {
        let servers = self.services.instances.iter().map(|(name, instance)| RotatingServer { stored: InstanceRecord { name, instance }, state: self });
        servers.filter(|server| server.renews_administrator() || server.instance.rotating().next().is_some())
    }

    pub(super) fn settle_rotation(&mut self, server: &Name) { self.services.instances.get_mut(server).into_iter().flat_map(Instance::rotating_mut).for_each(Login::settle); }
}

impl<'state> RotatingServer<'state> {
    pub(super) fn runtime(self) -> Address { self.instance.address(self.name).child(Segment::Runtime) }

    fn hosted(self) -> Option<&'state HostedServer> { self.state.hosted_server(&self.runtime()) }

    pub(super) fn writer(self) -> Option<&'state Id<{ Kind::Machine }>> { self.state.writing_machine(self.name).filter(|_| self.hosted().is_none()) }

    pub(super) fn hosts(self, environment: &'state Environment) -> impl Iterator<Item = &'state Id<{ Kind::Machine }>> {
        let members = self.state.services.members(self.name).filter_map(|server| server.machine).filter(move |_| self.hosted().is_none());
        let collector = self.hosted().filter(|_| environment.is_observed() && self.is_used()).and_then(|hosted| hosted.collector(environment));
        let relays = self.state.relays_to(self.name).filter(move |_| self.instance.rotating_relays().next().is_some());
        chain!(members, collector, relays).unique()
    }

    fn is_used(self) -> bool {
        let relays = self.instance.engine_roles(EngineRole::Mover);
        self.instance.rotating().any(|(role, login)| !relays.contains(role) && login.next.as_ref().is_some_and(|next| !next.is_dormant))
    }

    pub(super) fn renews_administrator(self) -> bool { self.instance.administrator.as_ref().is_some_and(Login::is_rotating) }

    pub(super) fn is_administered(self) -> bool { self.hosted().is_some() || self.renews_administrator() }

    pub(super) async fn change(self, claimed: &Claimed<'_>, on: Option<&Id<{ Kind::Machine }>>, change: Change, direction: Direction) -> Result<(), DeploymentError> {
        let (run, claim, state) = (claimed.run, claimed.claim, claimed.claim.with_current_writers().await?);
        let Some(on) = on else { return if self.hosted().is_some() { self.change_hosted(claimed, &state, change).await } else { Ok(()) } };
        let stored = state.writer(self.name)?;
        let machine = stored.machine.filter(|machine| *machine == on);
        let machine = machine.ok_or_else(|| refused(&self.runtime(), "its server stopped writing meanwhile. Run the rotation again, and it goes on at the server that writes now"))?;
        let docker = claim.fenced(run.bounded(async || claimed.docker(claimed.require(machine)?, &state).await).await?);
        let target = ServiceTarget { docker: &docker, stored };
        let is_isolated = (change, direction) == (Change::End, Direction::Back) || !self.is_used();
        claim.admit().await?;
        let changing = target.rotating(run, &state, is_isolated, async |server| {
            let clients = async || server.change_logins(&claimed.context(), stored.instance.rotating().map(|(role, _)| role), change).await;
            match change {
                Change::Issue => {
                    server.change_administrator(change).await?;
                    self.drop_unused_relays(claimed, server).await?;
                    clients().await
                }
                Change::End => {
                    clients().await?;
                    server.change_administrator(change).await
                }
            }
        });
        Box::pin(changing).await
    }

    async fn change_hosted(self, claimed: &Claimed<'_>, state: &Snapshot, change: Change) -> Result<(), DeploymentError> {
        let held = state.services.stored(self.name)?.instance;
        let renewed = held.administrator.as_ref().and_then(|login| login.next.as_ref()).filter(|next| (change, next.phase.direction()) == (Change::End, Direction::Forward));
        if let Some(Renewal { credential: Credential::Password(next), .. }) = renewed {
            let mut unchanged = state.clone();
            unchanged.services.instances.get_mut(self.name).and_then(|held| held.administrator.as_mut()).into_iter().for_each(|login| login.next = None);
            claimed.claim.admit().await?;
            let changing = claimed.administer((&unchanged).into(), self.name, async |server| {
                let is_ours = server.hosted.is_some_and(|hosted| hosted.service.capabilities().administrator == AdministratorSource::Caller);
                is_ours.ok_or_else(|| refused(&self.runtime(), "the provider supplies its administrator login"))?;
                Ok(server.change_password(&next.password).await?)
            });
            Box::pin(changing).await?;
        }
        let roles = held.rotating().map(|(role, _)| role).collect::<Vec<_>>();
        if roles.is_empty() {
            return Ok(());
        }
        let placed = match change {
            Change::Issue => None,
            Change::End => Some(state.intent(claimed)?),
        };
        let instances = placed.as_ref().map_or_default(|placed| placed.resources.instances.as_slice());
        let instance = instances.iter().find(|instance| instance.name() == self.name);
        let exchange = OptionFuture::from(instance.map(|_| Box::pin(MessageExchange::read(claimed, instances, claimed.claim.into(), |_| true)))).await.unwrap_or_default();
        let serving = instance.map(|instance| (instance.shares.as_slice(), &exchange));
        let context = claimed.context();
        let changing = claimed.administer(claimed.claim.into(), self.name, async |server| server.change_logins(&context, self.name, &roles, change, serving).await);
        Box::pin(changing).await
    }

    async fn drop_unused_relays(self, claimed: &Claimed<'_>, target: ServiceTarget<'_>) -> Result<(), DeploymentError> {
        let relays = target.stored.instance.rotating_relays().collect::<Vec<_>>();
        if relays.is_empty() {
            return Ok(());
        }
        let recorded = relays.iter().map(|(role, login)| {
            let mut roles = role_names(&login.object);
            roles.additional.extend(issued(login).chain([*role]).map(str::to_owned));
            (login.object.clone(), roles)
        });
        let live = target.postgres()?.observe(&ServerSpec { recorded: &recorded.collect::<Vec<_>>(), .. }).await?;
        DeploymentError::all(live.unread.into_values().map(DeploymentError::from))?;
        let unused = relays.into_iter().filter_map(|(role, login)| {
            let (principal, users) = (live.roles.get(role), issued(login).filter_map(|user| live.roles.get(user)).collect::<Vec<_>>());
            let is_managed = users.iter().copied().chain(principal).all(Result::is_ok);
            let is_active = users.into_iter().flatten().any(|role| role.login == LoginState::Active);
            let is_used = is_managed && is_active && principal.is_some() && live.databases.contains_key(&login.object);
            (!is_used).then(|| (role, (!is_managed).then_some(login.object.as_str())))
        });
        let unused = unused.collect::<BTreeMap<_, _>>();
        let external = unused.values().flatten().join(", ");
        let revising = OpenRotation::revise(claimed.claim, |_, rotation| {
            rotation.progress.unsupported.extend((!external.is_empty()).then(|| (self.runtime(), format!("the relay logins for {external} are no longer managed"))));
        });
        revising.await?;
        Ok(claimed.claim.settle_logins(self.name, unused.keys()).await?)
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
        let volume = RecordedVolume::of(state, retained, None)?.observe(self.docker, EngineHome::System).await?;
        let volume = volume.ok_or_else(|| refused(&address, format!("volume {} is absent", retained.name())))?.name;
        (self.volume() == volume).ok_or_else(|| refused(&address, format!("volume {volume} no longer belongs to this service")))?;
        let mounted = running.is_none_or(|held| held.volumes().any(|held| held == volume));
        mounted.then_some(live).ok_or_else(|| refused(&address, format!("container {unit} no longer mounts volume {volume}")))
    }
}
