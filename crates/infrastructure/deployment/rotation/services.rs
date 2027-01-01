use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools, chain};
use uuid::Uuid;
use zirbana::app::App;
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

use super::{OpenRotation, Selection, silence};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::each;
use crate::operator::Claimed;
use crate::services::ServiceTarget;
use crate::services::credentials::Change;
use crate::services::postgres::queues::MessageExchange;
use crate::state::Snapshot;
use crate::state::generations::{GivenLogin, app_logins, program_logins};
use crate::state::logins::{Credential, Direction, Login, Phase, Renewal};
use crate::state::record::{Instance, InstanceRecord};
use crate::state::work::databases::Share;
use crate::state::work::servers::HostedServer;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, derive_more::Deref)]
pub(super) struct RotatingServer<'state> {
    #[deref]
    stored: InstanceRecord<'state>,
    state: &'state Snapshot,
}

impl<'state> RotatingServer<'state> {
    pub(super) fn runtime(self) -> Address { self.address().child(Segment::Runtime) }
    pub(super) fn writer(self) -> Option<&'state Id<{ Kind::Machine }>> { self.state.writing_machine(self.name).filter(|_| self.hosted().is_none()) }
    pub(super) fn renews_administrator(self) -> bool { self.instance.administrator.as_ref().is_some_and(Login::is_rotating) }

    pub(super) fn hosts(self, environment: &'state Environment) -> impl Iterator<Item = &'state Id<{ Kind::Machine }>> {
        let members = self.state.services.members(self.name).filter_map(|server| server.machine).filter(move |_| self.hosted().is_none());
        let collector = self.hosted().filter(|_| environment.is_observed() && self.is_used()).and_then(|hosted| hosted.collector(environment));
        let relays = self.state.relays_to(self.name).filter(move |_| self.instance.rotating_relays().next().is_some());
        chain!(members, collector, relays).unique()
    }

    pub(super) async fn change(self, claimed: &Claimed<'_>, change: Change, direction: Direction) -> Result<(), DeploymentError> {
        let (run, claim, state) = (claimed.run, claimed.claim, claimed.claim.with_current_writers().await?);
        let Some(on) = self.writer() else { return if self.hosted().is_some() { self.change_hosted(claimed, &state, change).await } else { Ok(()) } };
        let stored = state.writer(self.name)?;
        (stored.machine == Some(on)).ok_or_else(|| refused(&self.runtime(), "its server stopped writing meanwhile. Run the rotation again, and it goes on at the server that writes now"))?;
        let docker = claim.fenced(run.bounded(async || claimed.docker(claimed.require(on)?, &state).await).await?);
        let target = ServiceTarget { docker: &docker, stored };
        let is_isolated = (change, direction) == (Change::End, Direction::Back) || !self.is_used();
        claim.admit().await?;
        let changing = async |server: ServiceTarget<'_>| {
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
        };
        match (run.bounded(async || target.running(&state).await).await?, is_isolated, stored.instance.keeps_data()) {
            (true, ..) => run.bounded(async || changing(target).await).await,
            (false, true, true) => {
                let occupants = run.bounded(async || target.occupants().await).await?;
                (!occupants.is_running()).ok_or_else(|| refused(&self.address(), "another container is using its volume"))?;
                Box::pin(target.reached(&occupants, async |server| run.bounded(async || changing(server).await).await)).await
            }
            (false, true, false) => Ok(()),
            (false, false, _) => Err(refused(&self.address(), format!("no running service container owns {}", target.container()))),
        }
    }

    pub(super) fn hosted(self) -> Option<&'state HostedServer> { self.state.hosted_server(&self.runtime()) }

    fn is_used(self) -> bool {
        let relays = self.instance.engine_roles(EngineRole::Mover);
        self.instance.rotating().any(|(role, login)| !relays.contains(role) && login.next.as_ref().is_some_and(|next| !next.is_dormant))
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
        let placed = (change == Change::End).then(|| state.intent(claimed)).transpose()?;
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
            roles.additional.extend(login.valid().filter_map(Credential::user).chain([*role]).map(str::to_owned));
            (login.object.clone(), roles)
        });
        let live = target.postgres()?.observe(&ServerSpec { recorded: &recorded.collect::<Vec<_>>(), .. }).await?;
        DeploymentError::all(live.unread.into_values().map(DeploymentError::from))?;
        let unused = relays.into_iter().filter_map(|(role, login)| {
            let (principal, users) = (live.roles.get(role), login.valid().filter_map(Credential::user).filter_map(|user| live.roles.get(user)).collect::<Vec<_>>());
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

struct Client {
    owners: BTreeSet<Address>,
    programs: BTreeSet<Address> = BTreeSet::new(),
    is_dormant: bool = false,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

impl Selection<'_> {
    pub(super) async fn services(&self, rotation: Uuid) -> Result<(BTreeMap<RecordedName, Instance>, BTreeSet<Address>, BTreeMap<Address, String>), DeploymentError> {
        let is_consumer = |address: &Address| !matches!(address.segments(), [Segment::Machine(_)] | [Segment::Instance(_), Segment::Runtime]);
        let reads_clients = self.requested.is_empty() || self.requested.iter().any(is_consumer);
        let (mut clients, programs, mut kept) = reads_clients.then(|| self.logins()).transpose()?.unwrap_or_default();
        let recorded = self.state.services.servers().filter(|stored| stored.instance.engine().is_some());
        let recorded = recorded.map(|stored| (stored, clients.remove::<Name>(stored.name).unwrap_or_default())).collect::<Vec<_>>();
        let prepared = each(recorded, self.operator.run.parallel, async |(stored, clients)| self.prepare(rotation, stored, clients).await).await;
        let (renewed, unrenewed): (Vec<_>, Vec<_>) = DeploymentError::collected::<_, Vec<_>>(prepared)?.into_iter().unzip();
        kept.extend(unrenewed.into_iter().flatten());
        Ok((renewed.into_iter().flatten().collect(), programs, kept))
    }

    fn logins(&self) -> Result<(BTreeMap<Name, BTreeMap<String, Client>>, BTreeSet<Address>, BTreeMap<Address, String>), DeploymentError> {
        let Self { state, requested, .. } = *self;
        let intended = self.operator.restored(state)?;
        let operator = self.operator.with_document(&intended.document)?;
        let running = (!state.is_stopped()).then_some(state);
        let placement = running.map(|state| state.intent(&operator)).transpose()?;
        let instances = placement.as_ref().map_or_default(|intent| intent.resources.instances.as_slice());
        let (view, values, bindings, released) = (&operator.view, operator.values(), Bindings::new(instances), running.map_or_default(Snapshot::running));

        let apps = operator.document.apps.iter().filter(|app| released.contains_key(app.id.name()));
        let given = apps.flat_map(|app| app_logins(values, &bindings, app).map_ok(move |login| (login, Address::from(&app.id)))).collect::<Result<Vec<_>, _>>()?;
        let is_workload = |address: &Address| matches!(address.kind(), Kind::Container | Kind::Daemon) && state.work(address).is_some();
        let workloads = values.programs().filter(|program| running.is_some() && is_workload(program.owner()));
        let workloads = workloads.flat_map(|program| program_logins(view, &bindings, &program).map(|login| (login, program.owner().clone())).collect::<Vec<_>>());
        let given = given.into_iter().chain(workloads).map(|(GivenLogin { consumer, binding, role }, program)| {
            let owners = BTreeSet::from([consumer, binding.principal.clone()]);
            ((binding.instance.name(), role), Client { owners, programs: BTreeSet::from([program]), .. })
        });
        let recorded = state.services.instances.iter().flat_map(|(RecordedName(instance), held)| state.clients(held).map(move |(role, owners)| ((instance, role), Client { owners, .. })));
        let open = given.chain(recorded).filter(|((instance, role), _)| state.services.login(instance, role).is_none_or(|login| !login.is_revoked));
        let clients = open.into_grouping_map().reduce(|former, _, next| Client { owners: &former.owners | &next.owners, programs: &former.programs | &next.programs, .. });

        let selecting = |address: Address, Client { owners, programs, .. }: &Client| {
            let selects = |wanted: &&Address| wanted.contains(&address) || owners.iter().any(|owner| wanted.contains(owner)) || programs.contains(*wanted);
            let explicit = requested.iter().filter(selects).cloned().collect::<Vec<_>>();
            if requested.is_empty() { vec![address] } else { explicit }
        };
        let selected = clients.into_iter().collect::<BTreeMap<_, _>>().into_iter().map(|(key, client)| (selecting(state.services.address(key.0), &client), key, client));
        let (ready, unavailable): (Vec<_>, Vec<_>) = selected.filter(|(addresses, ..)| !addresses.is_empty()).partition_map(|(addresses, key, client)| {
            let reason = match state.services.login(key.0, &key.1).map(|login| (login, state.writing_machine(key.0).and_then(|machine| self.exemption(machine)))) {
                Some((login, None)) => return Either::Left((key, client, login)),
                Some((_, Some(reason))) => reason,
                None => "state holds no login of it. Where its supplier issues that login, rotate it there".to_owned(),
            };
            Either::Right(addresses.into_iter().map(move |address| (address, reason.clone())))
        });
        let foreign = view.apps().flat_map(App::connections).filter_map(|connection| Some((connection.address(), view.endpoint(connection)?.1)));
        let foreign = foreign
            .filter(|(address, _)| requested.iter().any(|wanted| wanted.contains(address)))
            .map(|(address, endpoint)| (address, format!("its login belongs to `{}`, who runs the server", endpoint.owner)));
        let (kept, programs) = (unavailable.into_iter().flatten().chain(foreign).collect(), ready.iter().flat_map(|(_, client, _)| &client.programs).cloned().collect());
        let active = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), &share.owner))).collect::<BTreeSet<_>>();
        let clients = ready.into_iter().map(|((instance, role), client, login)| {
            login.next.is_none().ok_or_else(|| refused(&state.services.address(instance), "a login of it still passes to another app. Run `apply` first"))?;
            let is_dormant = client.programs.is_empty() && client.owners.iter().all(|owner| !active.contains(&(instance, owner)));
            Ok::<_, DeploymentError>((instance.clone(), [(role, Client { is_dormant, ..client })]))
        });
        Ok((clients.collect::<Result<Vec<_>, _>>().map(grouped)?, programs, kept))
    }

    async fn prepare(&self, rotation: Uuid, stored: InstanceRecord<'_>, clients: BTreeMap<String, Client>) -> Result<(Option<(RecordedName, Instance)>, Option<(Address, String)>), DeploymentError> {
        let Self { operator, state, requested, .. } = *self;
        let address = stored.address().child(Segment::Runtime);
        let (hosted, ownership) = (state.hosted_server(&address), stored.ownership()?);
        let (is_requested, kept) = (self.includes(&address), |reason: String| (address.clone(), reason));
        let has_login = is_requested && stored.instance.administrator.is_some();
        let unrecorded = match (hosted, ownership.engine) {
            (Some(configuration), _) if is_requested && !has_login =>
                Some(format!("state holds no administrator password for {}. Where the supplier issues that login, rotate it there", configuration.provider)),
            (None, ServiceEngine::ObjectStorage(_)) if is_requested && clients.is_empty() && !requested.is_empty() =>
                Some("its root login stands in its container alone, and a new container draws another".to_owned()),
            _ => None,
        };
        if !has_login && clients.is_empty() {
            return Ok((None, unrecorded.map(kept)));
        }

        let is_used = clients.values().any(|client| !client.is_dormant);
        let (member, keeps_data) = (state.writer(stored.name).ok().and_then(|member| Some((member, member.machine?))), stored.instance.keeps_data());
        let is_running = match (hosted, member) {
            (Some(_), _) => state.object(&address).map(|_| true).ok_or_else(|| refused(&address, "its managed PostgreSQL server is absent"))?,
            (None, Some((_, machine))) if let Some(reason) = self.exemption(machine) => return Ok((None, Some(kept(reason)))),
            (None, Some((member, machine))) if is_used || !keeps_data => match operator.docker(operator.require(machine)?, state).await {
                Err(error) if let Some(reason) = silence(&error) => return Ok((None, Some(kept(reason)))),
                docker => ServiceTarget { docker: &docker?, stored: member }.running(state).await?,
            },
            (None, None) if keeps_data && !clients.is_empty() => return Err(refused(&address, "the recorded service has no machine or supplier")),
            (None, _) => false,
        };
        (is_running || !is_used).ok_or_else(|| refused(&address, "programs use it, and no running container serves it"))?;
        let is_startable = state.is_stopped() && matches!(ownership.engine, ServiceEngine::KeyValue(_));
        let is_reached = is_running || is_startable || member.is_some() && keeps_data;
        let has_administrator = has_login && is_reached;
        let unreached = (has_login && !is_reached).then(|| "the administrator has no recorded machine or running server".to_owned());
        let managed = || Client { owners: BTreeSet::from([address.clone()]), .. };
        let [relays, migrators] = [EngineRole::Mover, EngineRole::Migrator].map(|role| stored.instance.engine_roles(role));
        let relays = relays.into_iter().filter(|_| has_administrator && hosted.is_none()).map(|relay| (relay, managed()));
        let mut clients = clients.into_iter().chain(relays).collect::<BTreeMap<_, _>>();
        let mut renewed = stored.instance.clone();
        let own = renewed.logins.iter_mut().filter_map(|(role, login)| Some((login, migrators.contains(role), clients.remove(role)?)));
        let administrator = renewed.administrator.iter_mut().filter(|_| has_administrator).map(|login| (login, hosted.is_some(), managed()));
        own.chain(administrator).for_each(|(login, keeps_user, Client { owners, is_dormant, .. })| {
            let user = login.credential.user().filter(|_| keeps_user).map(str::to_owned);
            login.renew(user, |credential| Renewal { credential, generation: rotation, phase: Phase::Issuing, is_dormant, owners });
        });
        let is_changing = renewed.rotating_mut().next().is_some();
        Ok((is_changing.then(|| (stored.name.clone().into(), renewed)), unrecorded.or(unreached).map(kept)))
    }
}

// --- [SERVERS]

impl Snapshot {
    pub(super) fn rotating_servers(&self) -> impl Iterator<Item = RotatingServer<'_>> {
        let servers = self.services.servers().map(|stored| RotatingServer { stored, state: self });
        servers.filter(|server| server.renews_administrator() || server.instance.rotating().next().is_some())
    }

    fn clients<'state>(&'state self, held: &'state Instance) -> impl Iterator<Item = (String, BTreeSet<Address>)> {
        let relays = held.engine_roles(EngineRole::Mover);
        let logins = held.ownership.iter().flat_map(|ownership| ownership.logins());
        let direct = logins.flat_map(move |(share, owner)| held.roles(share).into_iter().map(move |role| (role, BTreeSet::from([owner.clone()]))));
        let messages = held.owners().filter_map(move |owner| self.work_of::<Share>(owner)).flat_map(|share| share.kind.messages());
        let senders = messages.flat_map(|message| message.delivery.senders().map(move |(address, sender)| (sender.role.clone(), BTreeSet::from([address.clone(), message.name.clone()]))));
        direct.chain(senders).filter(move |(role, _)| held.logins.contains_key(role) && !relays.contains(role))
    }

    pub(super) fn settle_rotation(&mut self, server: &Name) { self.services.instances.get_mut(server).into_iter().flat_map(Instance::rotating_mut).for_each(Login::settle); }
}

impl ServiceTarget<'_> {
    async fn running(self, state: &Snapshot) -> Result<bool, DeploymentError> {
        let (container, volume) = self.observe(state).await?;
        (volume.is_some() || !self.stored.instance.keeps_data()).ok_or_else(|| refused(&state.services.address(self.stored.name), "the service has no recorded data volume"))?;
        Ok(container.is_some_and(|held| held.is_running() && !Self::is_isolated(&self.docker.project, self.stored.name, held.labels())))
    }
}
