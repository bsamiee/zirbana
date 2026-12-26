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
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana::resource::connection::Property;
use zirbana::values::{ProgramValue, app_name};
use zirbana_accounts::Recorded;
use zirbana_docker::{
    Docker,
    containers::{is_running, labels, names},
};
use zirbana_object_storage::tenants::Tenancy;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DeliveryMode, Hosting, InstancePlacement, MessageBinding, resource_name};
use zirbana_provisioning::execution::Exposed;

use crate::DeploymentError;
use crate::host::Run;
use crate::operator::Operator;
use crate::ownership::{WorkloadLabel, labelled};
use crate::plan::Apps;
use crate::record::{BucketKey, Instance, Login, ShareCredentials, draw};
use crate::services::{ServiceTarget, access, object_storage, valkey};
use crate::state::{Claim, Snapshot};
use crate::storage::refused;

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
        #[serde_as(serialize_as = "Exposed")]
        prior: SecretString,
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
pub(super) struct Service {
    pub(super) instance: Name,
    pub(super) machine: Option<Name>,
    pub(super) owners: BTreeSet<Address>,
    engine: ServiceEngine,
    object: String,
    logical: String,
    hosted: Option<Supplier>,
    volume: Option<String>,
    dormant: bool,
    replacement: Replacement,
}

impl Rename for Service {
    fn renamed(self, renames: &Renames) -> Self {
        let machine = self.machine.map(|name| renames.name::<{ Kind::Machine }>(name));
        let hosted = self.hosted.map(|held| Supplier { address: held.address.renamed(renames), ..held });
        Self { machine, owners: self.owners.renamed(renames), hosted, ..self }
    }
}

struct Request {
    instance: Name,
    address: Address,
    engine: Option<ServiceEngine>,
    hosted: Option<Address>,
    object: String,
    logical: String,
    owners: BTreeSet<Address>,
    apps: Apps,
    workloads: BTreeSet<Address>,
    migrator: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Supplier {
    address: Address,
    server: Recorded,
}

pub(super) async fn discover(
    run: &Run,
    operator: &Operator<'_>,
    (document, named, apps): (&zirbana::project::Document, &Environment, &BTreeMap<Name, Uuid>),
    recorded: &Environment,
    state: &Snapshot,
    selected: &BTreeSet<Address>,
) -> Result<(Vec<Service>, Apps, BTreeSet<Address>, BTreeMap<Address, String>), DeploymentError> {
    let placement = (!state.is_stopped()).then(|| crate::plan::placement(document, named, &state.native())).transpose()?;
    let bindings = Bindings::new(placement.iter().flat_map(|intent| &intent.resources.instances));
    let mut requests = BTreeMap::new();
    for app in document.apps.iter().filter(|app| apps.contains_key(app.id.name())) {
        for (key, connection, binding) in bindings.resolve(app) {
            let Binding::Service(bound) = binding? else { continue };
            let owner = connection.request.address(&app.id, key);
            let instance = bound.instance.name();
            let (supplied, hosted) = match &bound.instance.placed.hosting {
                Hosting::Machine { engine, .. } => (Some(*engine), None),
                Hosting::Provider(_) if crate::hosted::managed(bound.instance).is_some() => (Some(ServiceEngine::Postgres), Some(bound.instance.address().child(Segment::Runtime))),
                Hosting::Provider(_) | Hosting::Unserved(_) => (None, None),
            };
            let reads = connection.fields.iter().any(|field| field.property == Property::ReadUrl);
            for logical in users(bound.credential_name(), reads) {
                let request = requests.entry((instance.clone(), logical.clone())).or_insert_with(|| Request {
                    instance: instance.clone(),
                    address: bound.instance.address(),
                    engine: supplied,
                    hosted: hosted.clone(),
                    object: bound.share.object().to_owned(),
                    logical,
                    owners: BTreeSet::new(),
                    apps: BTreeSet::new(),
                    workloads: BTreeSet::new(),
                    migrator: false,
                });
                request.owners.extend([owner.clone(), bound.share.owner.clone()]);
                request.apps.insert(app.id.clone());
            }
        }
    }
    for (instance, held) in &state.services.instances {
        let Some(ownership) = &held.ownership else { continue };
        let address = held.address(instance);
        let runtime = address.child(Segment::Runtime);
        let hosted = crate::hosted::configuration(state, &runtime)?.map(|_| runtime);
        for (logical, owner) in &ownership.shares {
            let work = state.record(owner).and_then(|record| record.standing.as_ref()).map(|standing| &standing.work);
            let origin = work.and_then(|work| work.get("origin")).map(serde_path_to_error::deserialize::<_, Origin>).transpose()?;
            let object = origin.as_ref().and_then(Origin::id).unwrap_or(logical);
            let reads = ownership.engine == ServiceEngine::Postgres;
            let users = users(logical, reads).map(|user| (user, false)).chain(reads.then(|| (engine_role(logical, EngineRole::Migrator), true)));
            for (role, migrator) in users.filter(|(role, _)| held.shares.contains_key(role)) {
                let request = requests.entry((instance.clone(), role.clone())).or_insert_with(|| Request {
                    instance: instance.clone(),
                    address: address.clone(),
                    engine: Some(ownership.engine),
                    hosted: hosted.clone(),
                    object: object.to_owned(),
                    logical: role,
                    owners: BTreeSet::new(),
                    apps: BTreeSet::new(),
                    workloads: BTreeSet::new(),
                    migrator,
                });
                request.owners.insert(owner.clone());
            }
            if reads {
                let messages =
                    ["queues", "streams"].into_iter().filter_map(|field| work?.get(field)).map(serde_path_to_error::deserialize::<_, BTreeSet<MessageBinding>>).collect::<Result<Vec<_>, _>>()?;
                for message in messages.into_iter().flatten() {
                    let DeliveryMode::Stored { senders, .. } = message.delivery else { continue };
                    for sender in senders.into_keys() {
                        let role = resource_name(&sender, ServiceKind::Resource(ResourceKind::Postgres));
                        if held.shares.contains_key(&role) {
                            let request = requests.entry((instance.clone(), role.clone())).or_insert_with(|| Request {
                                instance: instance.clone(),
                                address: address.clone(),
                                engine: Some(ownership.engine),
                                hosted: hosted.clone(),
                                object: object.to_owned(),
                                logical: role,
                                owners: BTreeSet::new(),
                                apps: BTreeSet::new(),
                                workloads: BTreeSet::new(),
                                migrator: false,
                            });
                            request.owners.extend([sender, message.name.clone()]);
                        }
                    }
                }
            }
        }
    }
    for (consumer, _, value) in crate::values::programs(document, Some(named)).filter(|_| !state.is_stopped()) {
        let root = Address::from(consumer.root().clone());
        let app = root.root().try_as_app_ref().and_then(|name| document.app(name)).filter(|app| apps.contains_key(app.id.name()));
        let workload = matches!(root.kind(), Kind::Container | Kind::Daemon) && state.record(&root).is_some_and(|record| record.standing.is_some());
        if app.is_none() && !workload {
            continue;
        }
        for (instance, logical) in referenced(document, &bindings, &consumer, [value]) {
            if let Some(request) = requests.get_mut(&(instance.clone(), logical)) {
                request.apps.extend(app.map(|app| app.id.clone()));
                request.workloads.extend(workload.then(|| root.clone()));
                request.owners.insert(consumer.clone());
            }
        }
    }
    let requests =
        requests.into_values().filter(|request| selected.is_empty() || selected.iter().any(|address| address.contains(&request.address) || request.owners.iter().any(|owner| address.contains(owner))));
    let (ready, unsupported): (Vec<_>, BTreeMap<_, _>) = requests.partition_map(|request| match request.engine {
        Some(ServiceEngine::Postgres | ServiceEngine::Valkey | ServiceEngine::Redis | ServiceEngine::Seaweedfs | ServiceEngine::Rustfs) => itertools::Either::Left(request),
        _ => itertools::Either::Right((request.address, "this supplier has no managed rotation operation".to_owned())),
    });
    let undiscovered = ready.iter().filter(|request| request.hosted.is_none() && state.home(&request.instance).is_none()).map(|request| request.instance.clone()).collect::<BTreeSet<_>>();
    let found = OptionFuture::from((!undiscovered.is_empty()).then(|| locations(run, operator, recorded, state, &undiscovered))).await.transpose()?.unwrap_or_default();
    let mut affected_apps = BTreeSet::new();
    let mut workloads = BTreeSet::new();
    let active = placement.iter().flat_map(|intent| &intent.resources.instances).flat_map(|instance| &instance.shares).map(|share| &share.owner).collect::<BTreeSet<_>>();
    let services = ready
        .into_iter()
        .map(|request| {
            let machine = state.home(&request.instance).or_else(|| found.get(&request.instance));
            let ephemeral = state.services.instances.get(&request.instance).is_some_and(|held| !held.keeps_data());
            let dormant = request.apps.is_empty() && request.workloads.is_empty() && request.owners.iter().all(|owner| !active.contains(owner));
            (machine.is_some() || request.hosted.is_some() || dormant && ephemeral).ok_or_else(|| refused(&request.address, "the recorded service has no machine or supplier"))?;
            affected_apps.extend(request.apps.iter().cloned());
            workloads.extend(request.workloads.iter().cloned());
            request.issue(state, machine, dormant)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let processes = placement.iter().flat_map(|intent| &intent.processes).filter(|process| affected_apps.contains(&process.process.app) && !process.trigger.is_task());
    let processes = processes.filter(|process| process.published.is_some() || !process.mounts.is_empty()).map(|process| Address::from(&process.process));
    let containers = named
        .containers
        .iter()
        .filter(|container| container.run == zirbana::container::Run::Continuous && !container.mounts.is_empty())
        .map(|container| Address::from(&container.id))
        .filter(|address| workloads.contains(address));
    DeploymentError::all(processes.chain(containers).map(|address| refused(&address, "its published port or writable volume prevents an overlapping release")))?;
    Ok((services, affected_apps, workloads, unsupported))
}

pub(super) async fn locations(run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot, instances: &BTreeSet<Name>) -> Result<BTreeMap<Name, Name>, DeploymentError> {
    let connections = operator.connections(named);
    let units = instances.iter().map(|name| (operator.project.container_name(name), name)).collect::<BTreeMap<_, _>>();
    let machines = named.machines.iter().filter(|machine| state.hosts.contains_key(machine.id.name()));
    let listed = stream::iter(machines).map(async |machine| {
        let docker = connections.docker(machine, state).await?;
        let seen = docker.project_containers(&operator.project).await?;
        let own = seen.iter().filter(|held| held.state == Some(bollard::models::ContainerSummaryStateEnum::RUNNING));
        Ok::<_, DeploymentError>(own.filter_map(|held| Some(((*units.get(names(held).next()?)?).clone(), machine.id.name().clone()))).collect::<Vec<_>>())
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

fn users(logical: &str, reads: bool) -> impl Iterator<Item = String> + use<> { iter::once(logical.to_owned()).chain(reads.then(|| engine_role(logical, EngineRole::Reader))) }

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

    pub(super) fn superseded(&self, state: &Snapshot, rotation: Uuid) -> bool {
        self.rotation != Some(rotation) && state.services.instances.get(&self.instance).and_then(|held| held.credentials.generations.get(&self.role)) == Some(&rotation)
    }
}

pub(crate) fn generations<M>(app: &App, document: &zirbana::project::Document, instances: &[zirbana_placement::services::Instance<InstancePlacement<M>>], state: &Snapshot) -> BTreeSet<Generation> {
    let bindings = Bindings::new(instances);
    let direct = bindings
        .resolve(app)
        .filter_map(|(_, need, bound)| {
            let Binding::Service(bound) = bound.ok()? else { return None };
            let reads = need.fields.iter().any(|field| field.property == Property::ReadUrl);
            let instance = bound.instance.name();
            Some(users(bound.credential_name(), reads).map(move |name| Generation::current(state, instance, name)))
        })
        .flatten();
    let address = Address::from(&app.id);
    let values = app.processes().flat_map(|(_, process)| app.environment(Some(process)).map(|(_, value)| value));
    direct.chain(referenced(document, &bindings, &address, values).map(|(instance, logical)| Generation::current(state, instance, logical))).collect()
}

pub(crate) fn workload_generations<'value, M>(
    document: &zirbana::project::Document,
    instances: &[zirbana_placement::services::Instance<InstancePlacement<M>>],
    state: &Snapshot,
    owner: &Address,
    values: impl IntoIterator<Item = &'value ProgramValue>,
) -> BTreeSet<Generation> {
    referenced(document, &Bindings::new(instances), owner, values).map(|(instance, logical)| Generation::current(state, instance, logical)).collect()
}

fn referenced<'document, 'value, P>(
    document: &'document zirbana::project::Document,
    bindings: &'document Bindings<'document, P>,
    owner: &'document Address,
    values: impl IntoIterator<Item = &'value ProgramValue>,
) -> impl Iterator<Item = (&'document Name, String)> {
    values.into_iter().flat_map(ProgramValue::connections).filter_map(move |(app, key, property)| {
        let app = document.app(app_name(owner, app)?)?;
        let Binding::Service(bound) = bindings.get(app, key).ok()?? else { return None };
        let user = bound.credential_name();
        let logical = match property {
            Property::ReadUrl => engine_role(user, EngineRole::Reader),
            Property::User | Property::Password | Property::Url | Property::PoolUrl | Property::AccessKeyId | Property::SecretAccessKey => user.to_owned(),
            _ => return None,
        };
        Some((bound.instance.name(), logical))
    })
}

impl Request {
    fn issue(self, state: &Snapshot, machine: Option<&Name>, dormant: bool) -> Result<Service, DeploymentError> {
        let Self { instance, address, engine, object, logical, owners, hosted, migrator, .. } = self;
        let held = state.services.stored(&instance)?;
        let hosted = hosted
            .map(|runtime| {
                let server = state.held(&runtime)?.ok_or_else(|| refused(&runtime, "has no recorded PostgreSQL server"))?;
                Ok::<_, DeploymentError>(Supplier { address: runtime, server })
            })
            .transpose()?;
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
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => Replacement::Bucket { prior: held.credential(&logical, Generated::AccessKeyId)?.clone(), next: BucketKey::generate(&mut random) },
            ServiceEngine::Traefik | ServiceEngine::Cloudflared | ServiceEngine::Zitadel => return Err(refused(&address, "its engine has no managed rotation operation")),
        };
        let volume = state.service_volume(&instance).map(|(_, retained)| retained.volume.clone()).or_else(|| held.instance.volume.clone());
        Ok(Service { instance, machine: machine.cloned(), owners, engine, object, logical, hosted, volume, dormant, replacement })
    }
}

impl Service {
    pub(super) fn hosted(&self) -> Option<&Name> { self.hosted.as_ref().filter(|_| !self.dormant).map(|_| &self.instance) }

    pub(super) fn activate(&self, held: &mut Instance, generation: Uuid) {
        match &self.replacement {
            Replacement::Postgres { prior, next, .. } => {
                held.credentials.overlapping_logins.extend((prior.user != self.logical).then(|| (self.logical.clone(), prior.clone())));
                drop(held.credentials.logins.insert(self.logical.clone(), next.clone()));
            }
            Replacement::Valkey { prior, next } => {
                drop(held.credentials.overlapping_logins.insert(self.logical.clone(), prior.clone()));
                drop(held.credentials.logins.insert(self.logical.clone(), next.clone()));
                drop(held.shares.insert(self.logical.clone(), ShareCredentials::Login { password: next.password.clone() }));
            }
            Replacement::Bucket { prior, next } => {
                drop(held.credentials.overlapping_keys.insert(self.logical.clone(), prior.clone()));
                drop(held.shares.insert(self.logical.clone(), ShareCredentials::Key { id: next.id.clone(), secret: next.secret.clone() }));
            }
            Replacement::Migrator { next, .. } => {
                drop(held.shares.insert(self.logical.clone(), ShareCredentials::Login { password: next.clone() }));
            }
        }
        _ = held.credentials.generations.insert(self.logical.clone(), generation);
    }

    pub(super) fn overlap(&self, held: &mut Instance) {
        if let Replacement::Bucket { next, .. } = &self.replacement {
            drop(held.credentials.overlapping_keys.insert(self.logical.clone(), next.id.clone()));
        }
    }

    pub(super) fn withdrawing(&self, held: &mut Instance) {
        drop(held.credentials.overlapping_keys.remove(&self.logical));
        drop(held.credentials.overlapping_logins.remove(&self.logical));
        if let Replacement::Postgres { standby: password, .. } = &self.replacement {
            drop(held.shares.insert(self.logical.clone(), ShareCredentials::Login { password: password.clone() }));
        }
    }

    fn current(&self, stored: &Instance, retiring: bool) -> bool {
        match &self.replacement {
            Replacement::Postgres { prior, next, .. } | Replacement::Valkey { prior, next } => {
                let expected = if retiring { next } else { prior };
                stored.login(&self.logical).is_some_and(|(user, password)| user == expected.user && password.expose_secret() == expected.password.expose_secret())
            }
            Replacement::Bucket { prior, next } => {
                let expected = if retiring { &next.id } else { prior };
                stored.share_secret(&self.logical, Generated::AccessKeyId).is_some_and(|id| id.expose_secret() == expected.expose_secret())
            }
            Replacement::Migrator { prior, next } => {
                let expected = if retiring { next } else { prior };
                stored.share_secret(&self.logical, Generated::Password).is_some_and(|password| password.expose_secret() == expected.expose_secret())
            }
        }
    }

    pub(super) async fn change(jobs: &[Self], run: &Run, operator: &Operator<'_>, claim: &Claim, docker: Option<&Docker>, retiring: bool) -> Result<(), DeploymentError> {
        let Some(first) = jobs.first() else { return Ok(()) };
        let state = claim.state();
        let stored = state.services.stored(&first.instance)?;
        let volume = state.service_volume(stored.name).map(|(_, retained)| &retained.volume).or(stored.instance.volume.as_ref());
        let engine = stored.ownership()?.engine;
        jobs.iter()
            .all(|job| job.current(stored.instance, retiring) && engine == job.engine && volume == job.volume.as_ref())
            .ok_or_else(|| DeploymentError::Unsupported { target: first.instance.clone(), reason: "its recorded login, engine or volume changed during rotation".to_owned() })?;
        if let Some(Supplier { address, server }) = &first.hosted {
            (state.held(address)?.as_ref() == Some(server)).ok_or_else(|| refused(address, "its recorded PostgreSQL server changed during rotation"))?;
            let accounts = operator.supplier_accounts().await?;
            let opened = crate::hosted::Opened::of(accounts, &state, address, Some(server.clone())).await?.ok_or_else(|| refused(address, "the recorded PostgreSQL server is absent"))?;
            opened
                .administer(address, &state, run.parallel, async |postgres, _| {
                    for job in jobs {
                        claim.admit().await?;
                        job.postgres(postgres, retiring).await?;
                    }
                    Ok(())
                })
                .await?;
            if retiring {
                let former = jobs.iter().filter_map(|job| match &job.replacement {
                    Replacement::Postgres { prior, .. } => Some(&prior.user),
                    _ => None,
                });
                opened.close_pools(accounts, former).await?;
            }
            return Ok(());
        }
        let Some(docker) = docker else { return Ok(()) };
        let target = ServiceTarget { docker, project: &operator.project, stored, bound: run.parallel };
        Box::pin(target.rotating(&state, jobs.iter().all(|job| job.dormant), async |server| {
            for job in jobs {
                claim.admit().await?;
                job.change_service(server, retiring).await?;
            }
            Ok(())
        }))
        .await?;
        match (retiring, engine, volume) {
            (true, ServiceEngine::Valkey | ServiceEngine::Redis, Some(volume)) => access::keep(docker, &operator.project, &state, stored.name, volume).await,
            _ => Ok(()),
        }
    }

    async fn change_service(&self, target: ServiceTarget<'_>, retiring: bool) -> Result<(), DeploymentError> {
        match (&self.replacement, retiring) {
            (Replacement::Postgres { .. } | Replacement::Migrator { .. }, _) => self.postgres(target.postgres()?, retiring).await,
            (Replacement::Valkey { .. }, false) if self.dormant => Ok(()),
            (Replacement::Valkey { next, .. }, false) => valkey::rotate(target, &next.user, &self.logical, Some(&next.password)).await,
            (Replacement::Valkey { prior, next }, true) => {
                if !self.dormant {
                    valkey::login(target, &next.user, &next.password).await?;
                }
                valkey::rotate(target, &prior.user, &self.logical, None).await
            }
            (Replacement::Bucket { prior, next }, retiring) => {
                let tenancy = Tenancy { user: &self.logical, bucket: &self.object };
                object_storage::rotate(target, tenancy, next.access(), retiring.then(|| prior.expose_secret()), self.dormant).await
            }
        }
    }

    async fn postgres(&self, server: zirbana_postgres::Server<'_>, retiring: bool) -> Result<(), DeploymentError> {
        match (&self.replacement, retiring, self.dormant) {
            (Replacement::Postgres { next, .. }, false, false) => Ok(server.issue_login(&self.object, &self.logical, &next.user, &next.password).await?),
            (Replacement::Postgres { prior, standby, .. }, true, dormant) => Ok(server.retire_login_pair(&self.logical, &prior.user, (!dormant).then_some(standby)).await?),
            (Replacement::Migrator { next, .. }, false, dormant) => Ok(server.retire_login(&self.logical, (!dormant).then_some(next)).await?),
            (..) => Ok(()),
        }
    }
}

impl ServiceTarget<'_> {
    pub(super) async fn rotating(self, state: &Snapshot, isolated: bool, change: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let (unit, name, engine) = (self.container(), self.stored.name, self.stored.ownership()?.engine.to_string());
        let address = state.services.address(name);
        let container = self.docker.container(&unit).await?;
        if let Some(held) = &container {
            let owner = labels(held);
            let ours = self.project.owns(owner) && labelled(owner, WorkloadLabel::ServiceEngine) == Some(engine.as_str());
            ours.then_some(()).ok_or_else(|| refused(&address, format!("container {unit} belongs to another service")))?;
        }
        let live = container.as_ref().is_some_and(is_running);
        if let Some((point, retained)) = state.service_volume(name) {
            let volume = self.docker.volume(&retained.volume).await?.ok_or_else(|| refused(&address, format!("volume {} is absent", retained.volume)))?;
            retained.refusal(point, Some(&volume)).map_or(Ok(()), |reason| Err(refused(&address, reason)))?;
            let mounted = container.iter().flat_map(|held| held.mounts.iter().flatten()).any(|mount| mount.name.as_ref() == Some(&retained.volume));
            (!live || mounted).then_some(()).ok_or_else(|| refused(&address, format!("container {unit} no longer mounts volume {}", retained.volume)))?;
        }
        match (live, isolated, self.stored.instance.keeps_data()) {
            (true, ..) => change(self).await,
            (false, true, true) if state.service_volume(name).is_some() => self.reached(&self.occupants().await?, change).await,
            (false, true, true) => Err(refused(&address, "the service has no recorded volume")),
            (false, true, false) => Ok(()),
            (false, false, _) => Err(refused(&address, format!("no running service container owns {unit}"))),
        }
    }
}
