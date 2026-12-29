use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana::resource::connection::Property;
use zirbana::values::{Field, Supplier, View};
use zirbana_accounts::ObjectReference;
use zirbana_docker::{
    Docker,
    containers::{is_running, labels, names},
};
use zirbana_object_storage::tenants::Tenancy;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, InstancePlacement, MessageBinding};
use zirbana_provisioning::outputs::Exposed;
use zirbana_valkey::Changes;

use super::administrators::Administrator;
use super::{Change, Phase};
use crate::DeploymentError;
use crate::containers::volumes::records::RecordedVolume;
use crate::definition::target::{Apps, placement};
use crate::definition::values::{Program, Values};
use crate::errors::refused;
use crate::host::Run;
use crate::host::ownership::service_engine;
use crate::observation::collection;
use crate::operator::Operator;
use crate::releases::rollback;
use crate::services::hosted::Opened;
use crate::services::{ServiceTarget, access, object_storage, valkey};
use crate::state::record::{BucketKey, Instance, InstanceRecord, Login, ShareCredentials, draw};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(super) enum Destination {
    Machine {
        name: Name,
        volume: Option<String>,
    },
    Hosted {
        server: Box<ObjectReference>,
        collector: Option<Name>,
        #[serde_as(serialize_as = "Option<Exposed>")]
        password: Option<SecretString>,
    },
    Dormant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Service {
    pub(super) instance: Name,
    pub(super) address: Address,
    pub(super) destination: Destination,
    pub(super) administrator: Option<Administrator>,
    engine: ServiceEngine,
    clients: Vec<Client>,
}

impl Rename for Service {
    fn renamed(self, renames: &Renames) -> Self {
        let machine = |name| renames.name::<{ Kind::Machine }>(name);
        let destination = match self.destination {
            Destination::Machine { name, volume } => Destination::Machine { name: machine(name), volume },
            Destination::Hosted { server, collector, password } => Destination::Hosted { server, collector: collector.map(machine), password },
            Destination::Dormant => Destination::Dormant,
        };
        let clients = self.clients.into_iter().map(|client| Client { owners: client.owners.renamed(renames), ..client }).collect();
        Self { address: self.address.renamed(renames), destination, clients, ..self }
    }
}

impl Service {
    pub(super) fn owners(&self) -> impl Iterator<Item = &Address> {
        let administrator = self.administrator.is_some() || matches!(self.destination, Destination::Hosted { password: Some(_), .. });
        self.clients.iter().flat_map(|client| &client.owners).chain(administrator.then_some(&self.address))
    }

    pub(super) fn consumer(&self) -> Option<&Name> {
        match &self.destination {
            Destination::Machine { name, .. } => self.administrator.as_ref().map(|_| name),
            Destination::Hosted { collector, .. } => collector.as_ref(),
            Destination::Dormant => None,
        }
    }

    pub(super) const fn has_clients(&self) -> bool { !self.clients.is_empty() }

    pub(super) fn relay_count(&self) -> usize { self.administrator.as_ref().and_then(Administrator::relays).map_or(0, BTreeMap::len) }

    pub(super) fn renew_generations(&self, held: &mut Instance) {
        self.clients.iter().for_each(|Client { logical, generation, .. }| {
            _ = match generation {
                Some(generation) => held.credentials.generations.insert(logical.clone(), *generation),
                None => held.credentials.generations.remove(logical),
            };
        });
    }

    pub(super) fn returning(self, held: &mut Instance) -> Option<Self> {
        let destination = match self.destination {
            Destination::Hosted { server, collector, .. } => Destination::Hosted { server, collector, password: None },
            destination @ (Destination::Machine { .. } | Destination::Dormant) => destination,
        };
        let clients = self.clients.into_iter().map(Client::reversed).collect();
        let reversed = Self { destination, administrator: self.administrator.map(Administrator::reversed), clients, ..self };
        reversed.publish(held, Phase::Moving);
        let (clients, unissued): (Vec<_>, Vec<_>) = reversed.clients.into_iter().partition(Client::has_issued);
        unissued.iter().for_each(|client| client.forget(held));
        let returned = Self { clients, ..reversed };
        (returned.has_clients() || returned.administrator.is_some()).then_some(returned)
    }

    pub(super) fn holds(&self, login: &Generation) -> bool { login.instance == self.instance && self.clients.iter().any(|client| client.logical == login.role) }

    pub(super) fn publish(&self, held: &mut Instance, phase: Phase) {
        match phase {
            Phase::Issuing => self.clients.iter().for_each(|client| client.overlap(held)),
            Phase::Moving => {
                self.clients.iter().for_each(|client| client.activate(held));
                self.renew_generations(held);
                self.administrator.iter().for_each(|admin| admin.activate(held));
            }
            Phase::Retiring | Phase::Returning | Phase::Withdrawing => (),
            Phase::Withdrawn => {
                self.clients.iter().for_each(|client| client.forget(held));
                self.administrator.iter().for_each(|admin| admin.forget(held));
            }
            Phase::Complete => {
                self.clients.iter().for_each(|client| client.withdrawing(held));
                self.administrator.iter().for_each(|admin| admin.withdrawing(held));
            }
        }
    }

    fn current<'held>(&'held self, state: &'held Snapshot, change: Change) -> Result<InstanceRecord<'held>, DeploymentError> {
        let stored = state.services.stored(&self.instance)?;
        let matches = stored.ownership()?.engine == self.engine && self.clients.iter().all(|client| client.current(stored.instance, change));
        matches.then_some(stored).ok_or_else(|| refused(&self.address, "its recorded login or engine changed during rotation"))
    }

    pub(super) async fn on_machine(&self, docker: &Docker, volume: Option<&str>, run: &Run, operator: &Operator<'_>, claim: &Claim, change: Change) -> Result<(), DeploymentError> {
        let state = claim.state();
        let stored = self.current(&state, change)?;
        (state.service_volume(stored.name).map(|(_, retained)| retained.volume.as_str()) == volume).ok_or_else(|| refused(&self.address, "its recorded volume changed during rotation"))?;
        let target = ServiceTarget { docker, project: &operator.project, stored, bound: run.parallel };
        let isolated = change == Change::Withdraw || self.clients.iter().all(|client| client.dormant);
        claim.admit().await?;
        Box::pin(target.rotating(run, &state, isolated, async |server| {
            let administrator = OptionFuture::from(self.administrator.as_ref().map(|admin| admin.change(server, claim, change)));
            let clients = async {
                for client in &self.clients {
                    claim.admit().await?;
                    client.change_service(server, change).await?;
                }
                Ok::<_, DeploymentError>(())
            };
            match change {
                Change::Issue => {
                    administrator.await.transpose()?;
                    clients.await
                }
                Change::Retire | Change::Withdraw => {
                    clients.await?;
                    administrator.await.transpose().map(drop)
                }
            }
        }))
        .await?;
        let settled = match change {
            Change::Issue => None,
            Change::Retire => Some(Phase::Complete),
            Change::Withdraw => Some(Phase::Withdrawn),
        };
        if let Some((phase, volume)) = settled.zip(volume) {
            let mut state = Snapshot::clone(&state);
            state.services.instances.get_mut(&self.instance).into_iter().for_each(|held| self.publish(held, phase));
            run.bounded(async || access::keep(docker, &operator.project, &state, stored.name, volume).await).await?;
        }
        Ok(())
    }

    pub(super) async fn hosted(
        &self,
        run: &Run,
        (operator, named): (&Operator<'_>, &Environment),
        claim: &Claim,
        server: &ObjectReference,
        password: Option<&SecretString>,
        change: Change,
    ) -> Result<(), DeploymentError> {
        let state = claim.state();
        let stored = self.current(&state, change)?;
        let address = &self.address;
        let recorded = state.held(address)?.filter(|held| held == server).ok_or_else(|| refused(address, "its recorded PostgreSQL server changed during rotation"))?;
        let update = match (change, password) {
            (Change::Retire, Some(next)) if next.expose_secret() != stored.secret(Generated::Password)?.expose_secret() => Some(next),
            _ => None,
        };
        if update.is_none() && self.clients.is_empty() {
            return Ok(());
        }
        let opening = async || Opened::of(operator.supplier_accounts().await?, &state, address, Some(recorded)).await?.ok_or_else(|| refused(address, "the recorded PostgreSQL server is absent"));
        let opened = run.bounded(opening).await?;
        claim.admit().await?;
        if let Some(next) = update {
            Box::pin(opened.administer(address, &state, run.parallel, Some(run), async |postgres, access| {
                access.login.is_none().ok_or_else(|| refused(address, "the provider supplies its administrator login"))?;
                Ok(postgres.change_password(next).await?)
            }))
            .await?;
            claim
                .update(|draft| {
                    let held = draft.services.instances.get_mut(&self.instance).ok_or_else(|| zirbana_placement::PlanError::unrecorded(&self.instance))?;
                    held.secrets.insert(Generated::Password, next.clone());
                    Ok::<_, DeploymentError>(())
                })
                .await?;
        }
        if self.clients.is_empty() {
            return Ok(());
        }
        let current = claim.state();
        let candidates = (change != Change::Issue).then(|| placement(operator.document, named, &current.native())).transpose()?;
        let instance = candidates.as_ref().and_then(|candidates| candidates.resources.instances.iter().find(|instance| *instance.name() == self.instance));
        let sizes = Box::pin(opened.administer(address, &current, run.parallel, Some(run), async |postgres, _| {
            for client in &self.clients {
                claim.admit().await?;
                client.postgres(postgres, change).await?;
            }
            match instance {
                Some(instance) => opened.pool_sizes(&postgres, instance, &current).await,
                None => Ok(BTreeMap::new()),
            }
        }))
        .await?;
        if change != Change::Issue {
            let replaced = self.clients.iter().filter_map(|client| match &client.replacement {
                Replacement::Postgres { prior, next, .. } => Some((client.logical.as_str(), prior.user.as_str(), next.user.as_str())),
                Replacement::Valkey { .. } | Replacement::Bucket { .. } | Replacement::Migrator { .. } => None,
            });
            let replaced = replaced.collect::<Vec<_>>();
            run.bounded(async || opened.join_pools(&replaced, &sizes).await).await?;
        }
        Ok(())
    }
}

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
enum Replacement {
    Postgres {
        prior: Login,
        next: Login,
        #[serde_as(serialize_as = "Exposed")]
        standby: SecretString,
    },
    Valkey {
        prior: Login,
        next: Login,
    },
    Bucket {
        prior: BucketKey,
        next: BucketKey,
    },
    Migrator {
        #[serde_as(serialize_as = "Exposed")]
        prior: SecretString,
        #[serde_as(serialize_as = "Exposed")]
        next: SecretString,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Client {
    owners: BTreeSet<Address>,
    object: String,
    logical: String,
    dormant: bool,
    replacement: Replacement,
    generation: Option<Uuid>,
    former_generation: Option<Uuid>,
}

impl Client {
    // --- [CREDENTIALS]

    fn activate(&self, held: &mut Instance) {
        match &self.replacement {
            Replacement::Postgres { prior, next, .. } => {
                held.credentials.overlapping_logins.extend((prior.user != self.logical).then(|| (self.logical.clone(), prior.clone())));
                held.credentials.sign_in_as(&self.logical, next);
            }
            Replacement::Valkey { prior, next } => {
                drop(held.credentials.overlapping_logins.insert(self.logical.clone(), prior.clone()));
                held.credentials.sign_in_as(&self.logical, next);
                drop(held.shares.insert(self.logical.clone(), ShareCredentials::Login { password: next.password.clone() }));
            }
            Replacement::Bucket { prior, next } => {
                drop(held.credentials.overlapping_keys.insert(self.logical.clone(), prior.id.clone()));
                drop(held.shares.insert(self.logical.clone(), ShareCredentials::Key { id: next.id.clone(), secret: next.secret.clone() }));
            }
            Replacement::Migrator { .. } => (),
        }
    }

    fn overlap(&self, held: &mut Instance) {
        if let Replacement::Bucket { next, .. } = &self.replacement {
            drop(held.credentials.overlapping_keys.insert(self.logical.clone(), next.id.clone()));
        }
    }

    fn reversed(self) -> Self {
        let replacement = match self.replacement {
            Replacement::Postgres { prior, next, standby } => Replacement::Postgres { prior: next, next: prior, standby },
            Replacement::Valkey { prior, next } => Replacement::Valkey { prior: next, next: prior },
            Replacement::Bucket { prior, next } => Replacement::Bucket { prior: next, next: prior },
            Replacement::Migrator { prior, next } => Replacement::Migrator { prior: next, next: prior },
        };
        Self { replacement, generation: self.former_generation, former_generation: self.generation, ..self }
    }

    const fn has_issued(&self) -> bool {
        match &self.replacement {
            Replacement::Postgres { .. } | Replacement::Valkey { .. } => !self.dormant,
            Replacement::Bucket { .. } => true,
            Replacement::Migrator { .. } => false,
        }
    }

    fn forget(&self, held: &mut Instance) {
        drop(held.credentials.overlapping_keys.remove(&self.logical));
        drop(held.credentials.overlapping_logins.remove(&self.logical));
    }

    fn withdrawing(&self, held: &mut Instance) {
        self.forget(held);
        if let Replacement::Postgres { standby: password, .. } | Replacement::Migrator { next: password, .. } = &self.replacement {
            drop(held.shares.insert(self.logical.clone(), ShareCredentials::Login { password: password.clone() }));
        }
    }

    fn current(&self, stored: &Instance, change: Change) -> bool {
        match &self.replacement {
            Replacement::Postgres { prior, next, .. } | Replacement::Valkey { prior, next } => {
                let expected = change.recorded(prior, next);
                stored.login(&self.logical).is_some_and(|(user, password)| user == expected.user && password.expose_secret() == expected.password.expose_secret())
            }
            Replacement::Bucket { prior, next } =>
                stored.share_secret(&self.logical, Generated::AccessKeyId).is_some_and(|id| id.expose_secret() == change.recorded(&prior.id, &next.id).expose_secret()),
            Replacement::Migrator { prior, .. } => stored.share_secret(&self.logical, Generated::Password).is_some_and(|password| password.expose_secret() == prior.expose_secret()),
        }
    }

    // --- [SERVERS]

    async fn change_service(&self, target: ServiceTarget<'_>, change: Change) -> Result<(), DeploymentError> {
        match (&self.replacement, change) {
            (Replacement::Postgres { .. } | Replacement::Migrator { .. }, _) => self.postgres(target.postgres()?, change).await,
            (Replacement::Valkey { .. }, Change::Issue) if self.dormant => Ok(()),
            (Replacement::Valkey { next, .. }, Change::Issue) => valkey::issue(target, &self.logical, (&next.user, &next.password)).await,
            (Replacement::Valkey { prior, next }, Change::Retire | Change::Withdraw) => {
                if !self.dormant {
                    valkey::sign_in(target, (&next.user, &next.password)).await?;
                }
                valkey::change(target, &Changes { revoked_users: vec![prior.user.as_str()], .. }).await
            }
            (Replacement::Bucket { prior, next }, _) => {
                let tenancy = Tenancy { user: &self.logical, bucket: &self.object };
                object_storage::rotate(target, tenancy, next.access(), (change != Change::Issue).then(|| prior.id.expose_secret()), self.dormant).await
            }
        }
    }

    async fn postgres(&self, server: zirbana_postgres::Server<'_>, change: Change) -> Result<(), DeploymentError> {
        match (&self.replacement, change, self.dormant) {
            (Replacement::Postgres { next, .. }, Change::Issue, false) => Ok(server.issue(&next.issued(&self.logical)).await?),
            (Replacement::Postgres { prior, standby, .. }, Change::Retire, dormant) => Ok(server.retire_login_pair(&self.logical, &prior.user, (!dormant).then_some(standby)).await?),
            (Replacement::Postgres { prior, .. }, Change::Withdraw, _) => Ok(server.remove_login(&prior.user).await?),
            (Replacement::Migrator { next, .. }, Change::Retire, dormant) => Ok(server.retire_login(&self.logical, (!dormant).then_some(next)).await?),
            (..) => Ok(()),
        }
    }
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

    fn issue(self, state: &Snapshot, dormant: bool, rotation: Uuid) -> Result<Client, DeploymentError> {
        let Self { instance, address, engine, object, logical, owners, migrator, .. } = self;
        let held = state.services.stored(instance)?;
        let engine = engine.filter(|engine| held.ownership().is_ok_and(|own| own.engine == *engine)).ok_or_else(|| refused(&address, "its recorded engine and its running declaration differ"))?;
        let mut random = UnwrapErr(SysRng);
        let replacement = match engine {
            ServiceEngine::Postgres if migrator => Replacement::Migrator { prior: held.credential(&logical, Generated::Password)?.clone(), next: draw(Generated::Password, &mut random) },
            ServiceEngine::Postgres | ServiceEngine::Valkey | ServiceEngine::Redis => {
                let (prior, password) = held.login(&logical)?;
                let prior = Login { user: prior.to_owned(), object: object.clone(), password: password.clone() };
                let next = Login::generate(&object);
                match engine {
                    ServiceEngine::Postgres => Replacement::Postgres { standby: draw(Generated::Password, &mut random), prior, next },
                    _ => Replacement::Valkey { prior, next },
                }
            }
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => {
                let prior = BucketKey { id: held.credential(&logical, Generated::AccessKeyId)?.clone(), secret: held.credential(&logical, Generated::SecretAccessKey)?.clone() };
                Replacement::Bucket { prior, next: BucketKey::generate(&mut random) }
            }
            ServiceEngine::Traefik | ServiceEngine::Cloudflared | ServiceEngine::Zitadel => return Err(refused(&address, "its engine has no managed rotation operation")),
        };
        let former_generation = held.instance.credentials.generations.get(&logical).copied();
        Ok(Client { owners, object, logical, dormant, replacement, generation: Some(rotation), former_generation })
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RecordedShare {
    origin: Origin,
    queues: BTreeSet<MessageBinding>,
    streams: BTreeSet<MessageBinding>,
}

impl RecordedShare {
    fn roles<'share>(&'share self, engine: ServiceEngine, logical: &str, owner: &'share Address) -> impl Iterator<Item = (String, bool, &'share Address, Option<&'share Address>)> {
        let postgres = engine == ServiceEngine::Postgres;
        let direct = users(logical, postgres).map(move |role| (role, false, owner, None));
        let migrator = postgres.then(|| (engine_role(logical, EngineRole::Migrator), true, owner, None));
        let senders = self
            .queues
            .iter()
            .chain(&self.streams)
            .flat_map(|message| message.delivery.senders().into_iter().flatten().map(move |(address, sender)| (sender.role.clone(), false, address, Some(&message.name))));
        direct.chain(migrator).chain(senders)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct Generation {
    instance: Name,
    role: String,
    rotation: Option<Uuid>,
}

impl Generation {
    fn current(state: &Snapshot, instance: &Name, role: String) -> Self {
        let rotation = state.services.instances.get(instance).and_then(|held| held.credentials.generations.get(&role)).copied();
        Self { instance: instance.clone(), role, rotation }
    }

    pub(crate) fn of(work: &serde_json::Value) -> Result<BTreeSet<Self>, DeploymentError> { Ok(work.get("credentials").map(serde_path_to_error::deserialize).transpose()?.unwrap_or_default()) }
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
        let current = |login: &Generation| *login == Generation::current(state, &login.instance, login.role.clone());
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
    document: &Document,
    recorded: &Environment,
    state: &Snapshot,
    selected: &BTreeSet<Address>,
    rotation: Uuid,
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
            let supplied = match &bound.instance.placed.hosting {
                Hosting::Machine { engine, .. } => Some(*engine),
                Hosting::Provider(_) if crate::services::hosted::managed(bound.instance).is_some() => Some(ServiceEngine::Postgres),
                Hosting::Provider(_) | Hosting::Unserved(_) => None,
            };
            let reads = connection.fields.iter().any(|field| field.property == Property::ReadUrl);
            let held = state.services.instances.get(instance);
            for logical in users(bound.credential_name(), reads).filter(|role| held.is_none_or(|stored| granted(stored, &bound.share.native_name, role))) {
                let request = requests.entry((instance, logical.clone())).or_insert_with(|| Request {
                    instance,
                    address: bound.instance.address(),
                    engine: supplied,
                    object: bound.share.object().to_owned(),
                    logical,
                    ..
                });
                request.owners.extend([owner.clone(), bound.credential_owner().clone()]);
                request.apps.insert(app.id.clone());
            }
        }
    }
    for (instance, held) in &state.services.instances {
        let Some(ownership) = &held.ownership else { continue };
        let address = held.address(instance);
        for (logical, owner) in ownership.shares.iter().filter(|(name, _)| !held.credentials.revoked.contains(*name)) {
            let work = state.record(owner).and_then(|record| record.current.as_ref()).map(|standing| &standing.work).filter(|work| work.is_object());
            let share = work.map(serde_path_to_error::deserialize::<_, RecordedShare>).transpose()?.unwrap_or_default();
            let roles = share.roles(ownership.engine, logical, owner);
            for (role, migrator, principal, message) in roles.filter(|(role, ..)| held.shares.contains_key(role) && granted(held, logical, role)) {
                let request = requests.entry((instance, role.clone())).or_insert_with(|| Request {
                    instance,
                    address: address.clone(),
                    engine: Some(ownership.engine),
                    object: share.origin.id().unwrap_or(logical).to_owned(),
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
        for credential in referenced(view, &bindings, program.fields()) {
            let Some(request) = requests.get_mut(&credential) else { continue };
            request.apps.extend(app.map(|app| app.id.clone()));
            request.workloads.extend(workload.then(|| root.clone()));
            request.owners.insert(consumer.clone());
        }
    }
    let requests = requests.into_values().filter(|request| selected.is_empty() || selected.iter().any(|address| request.selected_by(address)));
    let (ready, unavailable): (Vec<_>, Vec<_>) = requests.partition(|request| request.engine.is_some_and(supported));
    let unsupported = unavailable.iter().flat_map(|request| {
        let explicit = selected.iter().filter(move |address| request.selected_by(address));
        iter::chain(selected.is_empty().then_some(&request.address), explicit)
    });
    let unsupported = unsupported.map(|address| (address.clone(), "this supplier has no managed rotation operation".to_owned()));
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
        instances.entry(request.instance.clone()).or_default().push(request.issue(state, dormant, rotation)?);
    }
    Ok((instances, affected_apps, workloads, unsupported))
}

fn granted(held: &Instance, share: &str, principal: &str) -> bool {
    let credentials = &held.credentials;
    let alias = credentials.logins.get(principal).map(|login| login.object.as_str());
    [share, principal].into_iter().chain(alias).all(|name| !credentials.revoked.contains(name))
}

const fn supported(engine: ServiceEngine) -> bool { matches!(engine, ServiceEngine::Postgres | ServiceEngine::Valkey | ServiceEngine::Redis | ServiceEngine::Seaweedfs | ServiceEngine::Rustfs) }

pub(super) async fn discover(
    run: &Run,
    operator: &Operator<'_>,
    document: &Document,
    recorded: &Environment,
    state: &Snapshot,
    selected: &BTreeSet<Address>,
    rotation: Uuid,
) -> Result<(Vec<Service>, Apps, BTreeSet<Address>, BTreeMap<Address, String>), DeploymentError> {
    let consumers = selected.is_empty() || selected.iter().any(|address| !matches!(address.segments(), [Segment::Machine(_)] | [Segment::Instance(_), Segment::Runtime]));
    let (mut by_instance, affected_apps, workloads, mut unsupported) = consumers.then(|| clients(document, recorded, state, selected, rotation)).transpose()?.unwrap_or_default();
    let instances = state
        .services
        .instances
        .iter()
        .filter_map(|(name, instance)| {
            let address = instance.address(name).child(Segment::Runtime);
            let engine = instance.ownership.as_ref()?.engine;
            let requested = supported(engine) && (selected.is_empty() || selected.iter().any(|wanted| wanted.contains(&address)));
            let roles = by_instance.remove(name).unwrap_or_default();
            (requested || !roles.is_empty()).then_some((InstanceRecord { name, instance }, engine, address, requested, roles))
        })
        .collect::<Vec<_>>();
    let unlocated = instances
        .iter()
        .filter(|(stored, _, _, _, clients)| !stored.instance.keeps_data() && (!clients.is_empty() || !stored.instance.ports.is_empty()))
        .map(|(stored, ..)| stored.name.clone())
        .collect::<BTreeSet<_>>();
    let found = OptionFuture::from((!unlocated.is_empty()).then(|| locations(run, operator, recorded, state, &unlocated))).await.transpose()?.unwrap_or_default();
    let preparing = instances.into_iter().map(|(stored, engine, address, requested, clients)| {
        let name = stored.name;
        let managed = (engine == ServiceEngine::Postgres).then(|| crate::services::hosted::configuration(state, &address)).transpose()?.flatten();
        let local = requested && !stored.instance.secrets.is_empty();
        let retained = state.service_volume(name);
        let location = retained.and_then(|(point, _)| point.replica.machine.as_ref()).or_else(|| found.get(name));
        let (destination, administrator, skipped) = match (managed, location) {
            (Some(configuration), _) => {
                let (password, skipped) = match requested.then(|| stored.instance.secrets.get(&Generated::Password)) {
                    None => (None, None),
                    Some(None) => (None, Some(format!("state holds no administrator password for {}. Where the supplier issues that login, rotate it there", configuration.provider))),
                    Some(Some(_)) => (Some(draw(Generated::Password, &mut UnwrapErr(SysRng))), None),
                };
                if clients.is_empty() && password.is_none() {
                    return Ok((None, skipped.map(|reason| (address, reason))));
                }
                let observing = collection::requested(recorded) && clients.iter().any(|client| !client.dormant);
                let collector = configuration.collector(recorded).filter(|_| observing).map(|machine| machine.name().clone());
                let server = state.held(&address)?.ok_or_else(|| refused(&address, "its managed PostgreSQL server is absent"))?;
                (Destination::Hosted { server: Box::new(server), collector, password }, None, skipped)
            }
            (None, Some(machine)) => {
                let volume = retained.map(|(_, held)| held.volume.clone());
                (Destination::Machine { name: machine.clone(), volume }, local.then(|| Administrator::prepare(stored, engine)).transpose()?, None)
            }
            (None, None) => {
                let ephemeral = !stored.instance.keeps_data();
                (clients.is_empty() || ephemeral && clients.iter().all(|client| client.dormant)).ok_or_else(|| refused(&address, "the recorded service has no machine or supplier"))?;
                let stopped = ephemeral && state.is_stopped() && matches!(engine, ServiceEngine::Valkey | ServiceEngine::Redis);
                let skipped = (local && !stopped).then(|| "the administrator has no recorded machine or running server".to_owned());
                (Destination::Dormant, (local && stopped).then(|| Administrator::prepare(stored, engine)).transpose()?, skipped)
            }
        };
        let skipped = skipped.map(|reason| (address.clone(), reason));
        let service = Service { instance: name.clone(), address, destination, administrator, engine, clients };
        Ok::<_, DeploymentError>((Some(service), skipped))
    });
    let prepared = preparing.collect::<Result<Vec<_>, _>>()?;
    let (services, skipped): (Vec<_>, Vec<_>) = prepared.into_iter().unzip();
    unsupported.extend(skipped.into_iter().flatten());
    let services = services.into_iter().flatten().filter(|service| service.owners().next().is_some()).collect::<Vec<_>>();
    let connections = operator.connections(recorded);
    let used = services.iter().filter(|service| service.clients.iter().any(|client| !client.dormant));
    let used = used.filter_map(|service| if let Destination::Machine { name, .. } = &service.destination { Some((service, name)) } else { None });
    let answering = stream::iter(used).map(async |(service, name)| {
        let machine = recorded.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refused(&service.address, "has no machine in the recorded declaration"))?;
        let docker = connections.docker(machine, state).await?;
        let target = ServiceTarget { docker: &docker, project: &operator.project, stored: state.services.stored(&service.instance)?, bound: run.parallel };
        target.running(state).await?.ok_or_else(|| refused(&service.address, "programs use it, and no running container serves it"))
    });
    answering.buffered(run.parallel.get()).try_collect::<Vec<()>>().await?;
    Ok((services, affected_apps, workloads, unsupported))
}

fn users(logical: &str, reads: bool) -> impl Iterator<Item = String> + use<> { iter::once(logical.to_owned()).chain(reads.then(|| engine_role(logical, EngineRole::Reader))) }

// --- [CONSUMERS]

pub(crate) fn generations<M>(values: Values<'_>, app: &App, instances: &[zirbana_placement::services::Instance<InstancePlacement<M>>], state: &Snapshot) -> BTreeSet<Generation> {
    let bindings = Bindings::new(instances);
    let direct = bindings
        .resolve(values.view(), app)
        .filter_map(|(_, need, bound)| {
            let Binding::Service(bound) = bound.ok()? else { return None };
            let reads = need.fields.iter().any(|field| field.property == Property::ReadUrl);
            let instance = bound.instance.name();
            Some(users(bound.credential_name(), reads).map(move |name| Generation::current(state, instance, name)))
        })
        .flatten();
    let programs = app.processes().map(|process| values.process(app, process)).collect::<Vec<_>>();
    let selected = programs.iter().flat_map(|program| referenced(values.view(), &bindings, program.fields()));
    direct.chain(selected.map(|(instance, logical)| Generation::current(state, instance, logical))).collect()
}

pub(crate) fn workload_generations<M>(view: View<'_>, program: &Program<'_>, instances: &[zirbana_placement::services::Instance<InstancePlacement<M>>], state: &Snapshot) -> BTreeSet<Generation> {
    referenced(view, &Bindings::new(instances), program.fields()).map(|(instance, logical)| Generation::current(state, instance, logical)).collect()
}

fn referenced<'document, P>(view: View<'document>, bindings: &Bindings<'document, P>, fields: impl Iterator<Item = Field<'document>>) -> impl Iterator<Item = (&'document Name, String)> {
    fields.filter_map(move |Field { output, supplier, .. }| {
        let Supplier::Connection { app, key, .. } = supplier else { return None };
        let Binding::Service(bound) = bindings.get(view, app, key).ok()?? else { return None };
        let user = bound.credential_name();
        let logical = match output.field {
            Property::ReadUrl => engine_role(user, EngineRole::Reader),
            Property::User | Property::Password | Property::Url | Property::PoolUrl | Property::AccessKeyId | Property::SecretAccessKey => user.to_owned(),
            _ => return None,
        };
        Some((bound.instance.name(), logical))
    })
}

// --- [SERVERS]

async fn locations(run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot, instances: &BTreeSet<Name>) -> Result<BTreeMap<Name, Name>, DeploymentError> {
    let connections = operator.connections(named);
    let units = instances.iter().map(|name| (operator.project.container_name(name), name)).collect::<BTreeMap<_, _>>();
    let machines = named.machines.iter().filter(|machine| state.hosts.contains_key(machine.id.name()));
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
        let (unit, name, engine) = (self.container(), self.stored.name, self.stored.ownership()?.engine);
        let address = state.services.address(name);
        let container = self.docker.container(&unit).await?;
        if let Some(held) = &container {
            let owner = labels(held);
            let ours = self.project.owns(owner) && service_engine(owner) == Some(engine);
            ours.ok_or_else(|| refused(&address, format!("container {unit} belongs to another service")))?;
        }
        let running = container.as_ref().filter(|held| is_running(held));
        let live = running.is_some_and(|held| !Self::is_isolated(self.project, name, labels(held)));
        let Some((point, retained)) = state.service_volume(name) else {
            return (!self.stored.instance.keeps_data()).then_some(live).ok_or_else(|| refused(&address, "the service has no recorded data volume"));
        };
        let volume = RecordedVolume::of(state, (point, retained))?.observe(self.project, self.docker).await?;
        volume.ok_or_else(|| refused(&address, format!("volume {} is absent", retained.volume)))?;
        (self.volume() == retained.volume).ok_or_else(|| refused(&address, format!("volume {} no longer belongs to this service", retained.volume)))?;
        let mounted = running.is_none_or(|held| held.mounts.iter().flatten().any(|mount| mount.name.as_ref() == Some(&retained.volume)));
        mounted.then_some(live).ok_or_else(|| refused(&address, format!("container {unit} no longer mounts volume {}", retained.volume)))
    }
}
