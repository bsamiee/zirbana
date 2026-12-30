use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use bollard::models::{Mount, MountType};
use futures::future::join_all;
use futures::{StreamExt, stream};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::ExposeSecret;
use zirbana::app::process::{Probe, Ready};
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Renames, Segment};
use zirbana::values::SettingValue;
use zirbana_certificates::Certificate;
use zirbana_docker::projects::{Observation, plan::Policy};
use zirbana_docker::{ContainerSpec, Docker, Project};
use zirbana_object_storage::buckets::{BucketSpec, Versions};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine, interface};
use zirbana_placement::connection::{Credential, Endpoint, Serving};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{BucketPolicy, Instance, Share, ShareKind};
use zirbana_postgres::docker;
use zirbana_postgres::installation::{ADMINISTRATOR, Installation};
use zirbana_postgres::pgbackrest::Archiving;
use zirbana_postgres::roles::PoolerChanges;
use zirbana_reachability::paths::Binding;
use zirbana_registry::PinnedImage;
use zirbana_reverse_proxy::traefik::startup::Tls;
use zirbana_state::exchange::{Effect, Task};

use self::containers::{ServiceHost, ServiceInstance, ServiceLifetime, specs};
use self::hosted::Opened;
use self::members::Seat;
use self::ports::{Installing, Operations};
use self::postgres::queues::exchange::MessageExchange;
use self::postgres::queues::roles;
use self::postgres::schemas::{SchemaInput, SchemaInputs};
use self::postgres::{DatabaseRequest, Reconciled};
use self::traefik::{Front, Overwrites};
use crate::application::task::intend_seeds;
use crate::containers::{ContainerHost, pinned, planned};
use crate::continuity::restoration::former;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::state::grants::Backends;
use crate::state::record::{
    Cluster, CredentialKind, CredentialRequest, Engine, InstanceRecord, ListeningPort, Location, MemberRecord, Ownership, Record, ShareCredentials, draw_credentials, draw_secrets,
};
use crate::state::volumes::{VolumeEntry, VolumeSource, Volumes};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod access;
pub(crate) mod containers;
pub(crate) mod external;
pub(crate) mod hosted;
pub(crate) mod members;
pub(crate) mod object_storage;
pub(crate) mod ports;
pub(crate) mod postgres;
pub(crate) mod removal;
pub(crate) mod routers;
pub(crate) mod traefik;
pub(crate) mod valkey;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Filled {
    pub(crate) leaves_databases: bool,
    pub(crate) changes: PoolerChanges,
}

#[derive(Clone, Copy)]
pub(crate) struct ServiceTarget<'target> {
    pub(crate) docker: &'target Docker,
    pub(crate) project: &'target Project,
    pub(crate) stored: MemberRecord<'target>,
    pub(crate) bound: NonZero<usize>,
}

impl<'target> ServiceTarget<'target> {
    pub(crate) fn container(self) -> String { self.project.container_name(self.stored.name) }

    pub(crate) fn volume(self) -> String { self.stored.member.volume.as_ref().map_or_else(|| self.container(), |source| source.volume.clone()) }

    pub(crate) fn service(self, lifetime: ServiceLifetime<'_>, fronts: &[Front<'_>]) -> Result<ServiceInstance<'target>, DeploymentError> {
        let Ownership { category, engine, .. } = self.stored.ownership()?;
        let served = ServiceEngine::from(engine);
        served.secrets().into_iter().flatten().try_for_each(|&secret| self.stored.secret(secret).map(drop))?;
        let memory = self.stored.instance.memory.or_else(|| served.memory(*category));
        self.server((engine, *category), memory, lifetime, fronts, None, (None, None)).map(|(_, instance)| instance)
    }

    fn server(
        self,
        (engine, category): (&Engine, ServiceKind),
        memory: Option<Size>,
        lifetime: ServiceLifetime<'_>,
        fronts: &[Front<'_>],
        tls: Option<(&Certificate, BTreeSet<IpNet>)>,
        (archiving, seat): (Option<&Archiving>, Option<&Seat>),
    ) -> Result<(Option<docker::Configuration>, ServiceInstance<'target>), DeploymentError> {
        let (Self { project, stored, .. }, served) = (self, ServiceEngine::from(engine));
        let InstanceRecord { name, instance } = *stored;
        let (image, shared, certificate) = (|| pinned(served.image()), project.network().name, tls.as_ref().map(|(certificate, _)| *certificate));
        let (configuration, containers, networks) = match engine {
            Engine::Postgres(cluster) => {
                let Cluster { installation, .. } = cluster.as_ref().ok_or_else(|| stored.missing("extensions its data volume was made with".to_owned()))?;
                let configuration = postgres::configuration(installation, &instance.startup, memory, lifetime.storage()).map_err(postgres::invalid(name))?;
                let tls = tls.map(|(Certificate { chain, key, .. }, plaintext)| docker::ServerTls { chain: chain.clone(), key: key.expose_secret().into(), plaintext });
                let settings = seat.map_or_else(|| configuration.settings.clone(), |seat| seat.limits.settings(&configuration.settings));
                let membership = seat.map(|seat| seat.membership.clone());
                let configuration = docker::Configuration { former_administrator: postgres::former_administrator(instance), settings, tls, archiving: archiving.cloned(), membership, ..configuration };
                let containers = self.postgres()?.containers(&configuration)?;
                (Some(configuration), containers, nev![shared])
            }
            Engine::KeyValue(engine) => (None, nev![valkey::container(self, (*engine, category), image(), memory, lifetime, certificate)?], nev![shared]),
            Engine::ObjectStorage(engine) => (None, nev![object_storage::container(self, *engine, image(), memory, lifetime)?], nev![self.container()]),
            Engine::ReverseProxy => {
                let networks = NEVec::from((shared, fronts.iter().map(|front| project.container_name(front.name)).collect()));
                (None, nev![traefik::container(self, image(), fronts, certificate)?], networks)
            }
        };
        Ok((configuration, ServiceInstance { stored, engine: served, containers, networks }))
    }

    fn shares<'request>(self, requests: &'request [ShareRequest<'_>]) -> BTreeSet<&'request str>
    where 'target: 'request {
        let unselected = requests.iter().filter(|request| !request.is_selected).map(|request| request.share.native_name.as_str()).collect::<BTreeSet<_>>();
        let known = requests.iter().map(|request| request.share.native_name.as_str()).chain(self.stored.instance.shares.keys().map(String::as_str));
        known.filter(|name| !unselected.contains(name)).collect()
    }

    pub(crate) async fn grant(self, source: &Instance, inputs: &SchemaInputs, exchange: &MessageExchange) -> Result<(), DeploymentError> {
        let requests = source.shares.iter().map(|share| ShareRequest::new(source.name(), share, inputs, true)).collect::<Result<Vec<_>, _>>()?;
        match &self.stored.ownership()?.engine {
            Engine::KeyValue(_) => DeploymentError::all(valkey::reconcile(self, &requests, BTreeMap::new(), false).await?.into_values()),
            Engine::ObjectStorage(_) => DeploymentError::all(object_storage::reconcile(self, &requests, BTreeMap::new(), false).await?.refused.into_values()),
            Engine::Postgres(_) => {
                let state = Snapshot::default();
                postgres::copy(self, &requests.iter().filter_map(|request| request.database(&state)).collect::<Vec<_>>(), exchange.server(source.name())).await
            }
            Engine::ReverseProxy => Ok(()),
        }
    }

    pub(crate) async fn withdraw(self, source: &Instance) -> Result<(), DeploymentError> {
        let discarded = self.discard(source.shares.iter().map(|share| share.native_name.as_str()).collect()).await;
        DeploymentError::all(discarded.into_values().filter_map(Result::err))
    }

    pub(crate) async fn unrecorded(self) -> Result<BTreeSet<String>, DeploymentError> {
        let ownership = self.stored.instance.ownership.as_deref();
        let known = ownership.into_iter().flat_map(|held| held.shares.keys()).map(String::as_str).collect();
        match ownership.map(|held| &held.engine) {
            Some(Engine::Postgres(_)) => Ok(self.postgres()?.other_databases(&known).await?),
            Some(Engine::ObjectStorage(_)) => object_storage::others(self, &known).await,
            Some(Engine::KeyValue(_)) => valkey::connected(self, async |server| Ok(server.other_prefixes(&known, 8).await?)).await,
            Some(Engine::ReverseProxy) | None => Err(DeploymentError::Unsupported { target: self.stored.name.clone(), reason: "no question lists what this server holds".to_owned() }),
        }
    }
}

#[derive(Clone, Copy, derive_more::Deref)]
pub(crate) struct Administration<'server> {
    #[deref]
    server: zirbana_postgres::Server<'server>,
    pub(crate) place: Place<'server>,
}

#[derive(Clone, Copy)]
pub(crate) enum Place<'server> {
    Machine,
    Supplier(&'server Opened),
}

#[derive(Clone, Copy, derive_more::From)]
pub(crate) enum RecordSource<'run> {
    #[from(skip)]
    Store,
    Claim(&'run Claim),
    Plan(&'run Snapshot),
}

impl<'run> RecordSource<'run> {
    async fn read(self, operator: &Operator<'_>) -> Result<Either<Arc<Snapshot>, &'run Snapshot>, DeploymentError> {
        match self {
            Self::Store => Ok(Either::Left(Arc::new(operator.state().await?))),
            Self::Claim(claim) => {
                claim.admit().await?;
                Ok(Either::Left(claim.with_current_writers().await?))
            }
            Self::Plan(state) => Ok(Either::Right(state)),
        }
    }
}

impl Operator<'_> {
    pub(crate) async fn administer<T>(
        &self,
        run: &Run,
        records: RecordSource<'_>,
        instance: &Name,
        work: impl AsyncFnOnce(Administration<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let state = run.bounded(async || records.read(self).await).await?;
        let runtime = state.services.address(instance).child(Segment::Runtime);
        match state.hosted_server(&runtime) {
            Some(_) => {
                let opened = run.bounded(async || Opened::of(self, &state, &runtime, state.object(&runtime)).await).await?;
                let opened = opened.ok_or_else(|| refused(&runtime, "is gone at its supplier, or was never ordered"))?;
                Box::pin(opened.administer(&state, run.parallel, Some(run), async |server, _| work(Administration { server, place: Place::Supplier(&opened) }).await)).await
            }
            None => self.reach(run, (records, &state), instance, async |target| work(Administration { server: *target.postgres()?, place: Place::Machine }).await).await,
        }
    }

    pub(crate) async fn end_former_client(&self, run: &Run, (state, claim): (&Snapshot, &Claim), instance: &Name, task: &Task<Backends>) -> Result<(), DeploymentError> {
        let server = state.services.address(instance);
        let served = task.server.as_ref().filter(|_| matches!(task.effect, Effect::End));
        let Some(former) = served.and_then(|served| former(state, &server, served.hosted.as_ref()?)) else { return Ok(()) };
        let opened = run.bounded(async || Opened::of(self, state, &server.child(Segment::Runtime), Some(former)).await).await?;
        let Some(opened) = opened else { return Ok(()) };
        Box::pin(opened.administer(state, run.parallel, Some(run), async |server, _| postgres::end_client(&Administration { server, place: Place::Supplier(&opened) }, claim, task).await)).await
    }

    pub(crate) async fn serve<T>(&self, run: &Run, records: RecordSource<'_>, instance: &Name, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let state = run.bounded(async || records.read(self).await).await?;
        self.reach(run, (records, &state), instance, work).await
    }

    async fn reach<T>(
        &self,
        run: &Run,
        (records, state): (RecordSource<'_>, &Snapshot),
        instance: &Name,
        work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let serving = async || {
            let stored = state.writer(instance)?;
            let docker = self.docker(stored.machine.map(Id::name), state).await?;
            let docker = match records {
                RecordSource::Claim(claim) => claim.fenced(docker),
                RecordSource::Store | RecordSource::Plan(_) => docker,
            };
            work(ServiceTarget { docker: &docker, project: &self.project, stored, bound: run.parallel }).await
        };
        run.bounded(serving).await
    }
}

struct ShareRequest<'definition> {
    share: &'definition Share,
    is_selected: bool,
    schema: Option<SchemaInput>,
}

impl<'definition> ShareRequest<'definition> {
    fn new(instance: &Name, share: &'definition Share, inputs: &SchemaInputs, is_selected: bool) -> Result<Self, DeploymentError> {
        let owner = &share.owner;
        match &share.kind {
            ShareKind::Database { structure, .. } if is_selected => {
                let captured = |requested| inputs.get(instance, owner, requested).cloned().ok_or_else(|| std::io::Error::other(format!("no matching captured schema for {owner} on {instance}")));
                Ok(Self { share, is_selected, schema: structure.as_ref().map(captured).transpose()? })
            }
            ShareKind::Database { .. } | ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_) => Ok(Self { share, is_selected, schema: None }),
        }
    }

    fn database(&self, state: &Snapshot) -> Option<DatabaseRequest<'_>> {
        Some(DatabaseRequest { is_selected: self.is_selected, schema: self.schema.as_ref(), ..DatabaseRequest::new(self.share, state)? })
    }
}

struct ServicePlan<'definition> {
    source: &'definition Instance,
    secrets: &'static [Generated],
    installation: Option<Installation>,
    memory: Option<Size>,
    requests: Vec<ShareRequest<'definition>>,
    seat: Option<Seat> = None,
}

impl ServicePlan<'_> {
    fn is_proxy(&self) -> bool { self.source.hosting == ServiceEngine::Traefik }
}

pub(crate) struct Services<'definition> {
    pub(crate) project: &'definition Project,
    machine: Option<&'definition Id<{ Kind::Machine }>>,
    bound: NonZero<usize>,
    instances: &'definition [Instance],
    entries: Vec<ServicePlan<'definition>>,
    postgres: &'definition BTreeMap<String, SettingValue>,
    archiving: &'definition BTreeMap<Name, Archiving>,
    fronted: BTreeSet<Address>,
}

impl<'definition> Services<'definition> {
    pub(crate) fn resolve(
        (project, machine): (&'definition Project, Option<&'definition Id<{ Kind::Machine }>>),
        instances: &'definition [Instance],
        (postgres, archiving): (&'definition BTreeMap<String, SettingValue>, &'definition BTreeMap<Name, Archiving>),
        bound: NonZero<usize>,
        inputs: &SchemaInputs,
        memory: impl Fn(&Instance) -> Option<Size>,
        includes: impl Fn(&Address) -> bool,
    ) -> (Self, Vec<(Address, DeploymentError)>) {
        let resolved = instances.iter().map(|source| {
            let (requests, refused) = attributed(source.shares.iter().map(|share| (share.owner.clone(), ShareRequest::new(source.name(), share, inputs, includes(&share.owner)))));
            let plan = source.hosting.secrets().ok_or_else(|| DeploymentError::from(unserved(source, source.hosting))).and_then(|secrets| {
                let installation = source.postgres_installation().map_err(postgres::invalid(source.name()))?;
                Ok(ServicePlan { source, secrets, installation, memory: memory(source), requests, .. })
            });
            ((source.address(), plan), refused)
        });
        let (plans, refused): (Vec<_>, Vec<_>) = resolved.unzip();
        let (entries, unplanned) = attributed(plans);
        (Self { project, machine, bound, instances, entries, postgres, archiving, fronted: BTreeSet::new() }, refused.into_iter().flatten().chain(unplanned).collect())
    }

    pub(crate) fn select(self, is_selected: impl Fn(&Address) -> bool) -> Self { Self { entries: self.entries.into_iter().filter(|plan| is_selected(&plan.source.address())).collect(), ..self } }

    pub(crate) fn seated(self, seat: Option<&Seat>) -> Self { Self { entries: self.entries.into_iter().map(|plan| ServicePlan { seat: seat.cloned(), ..plan }).collect(), ..self } }

    pub(crate) fn fronting(self, fronted: BTreeSet<Address>) -> Self { Self { fronted, ..self } }

    pub(crate) fn address(&self, instance: &Name) -> Address {
        self.entries.iter().find(|plan| plan.source.name() == instance).map_or_else(|| Segment::Instance(instance.clone()).into(), |plan| plan.source.address())
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &Name> { self.entries.iter().map(|plan| plan.source.name()) }

    pub(crate) fn ports(&self, is_certified: impl Fn(&Address) -> bool) -> impl Iterator<Item = (&Name, ListeningPort)> {
        self.entries.iter().flat_map(move |plan| {
            let Instance { name, hosting, .. } = plan.source;
            let tls_port = hosting.tls_port().filter(|_| is_certified(&plan.source.address()));
            let fronts = self.fronted.iter().filter(move |_| plan.is_proxy()).cloned().map(ListeningPort::Front);
            hosting.ports().iter().copied().chain(tls_port).map(ListeningPort::Server).chain(fronts).map(move |listening| (name, listening))
        })
    }

    pub(crate) fn reserved_ports(&self) -> BTreeSet<NonZero<u16>> { self.entries.iter().filter(|plan| plan.is_proxy()).map(|_| traefik::ADMINISTRATION.port).collect() }

    const fn target<'target>(&'target self, docker: &'target Docker, stored: MemberRecord<'target>) -> ServiceTarget<'target> {
        ServiceTarget { docker, project: self.project, stored, bound: self.bound }
    }

    fn server<'record>(&self, record: &'record Record, name: &Name) -> Result<MemberRecord<'record>, PlanError> { record.member(name, self.machine.map(Id::name)) }

    // --- [CREDENTIALS]

    pub(crate) async fn credentials(&self, mut record: Record, volumes: &Volumes, observed: &Observation, recovery: Option<(&Docker, &Renames)>) -> (Record, Vec<(Address, DeploymentError)>) {
        let drawing = stream::iter(&self.entries).map(async |plan| (plan.source.address(), self.drawn(plan, &record, volumes, observed, recovery).await));
        let (drawn, failures) = attributed(drawing.buffer_unordered(self.bound.get()).collect::<Vec<_>>().await);
        record.instances.extend(drawn.into_iter().flat_map(|own| own.instances));
        (record, failures)
    }

    async fn drawn(&self, plan: &ServicePlan<'_>, record: &Record, volumes: &Volumes, observed: &Observation, recovery: Option<(&Docker, &Renames)>) -> Result<Record, DeploymentError> {
        let (instance, former) = (plan.source.name(), zirbana_placement::catalog::instance(plan.source.category));
        let (unit, displaced) = (self.project.container_name(instance), self.project.container_name(&former));
        let named = plan.source.volume.as_ref().map(|id| crate::containers::volumes::source(self.project, volumes, id));
        let volume = named.as_ref().map(|source| source.volume.as_str()).or_else(|| interface(plan.source.category).keeps_data.then_some(unit.as_str()));
        let find = |name: &str| observed.volumes.iter().find(|held| held.name == name);
        let known = record.instances.get_key_value(instance);
        let is_displaced = volume.is_some() && former != *instance && !record.instances.contains_key(&former) && find(&displaced).is_some();
        let displaced = is_displaced.then(|| format!("existing state or volume `{displaced}` may hold data for `{instance}`. Move that data explicitly before creating a new instance"));
        let owner = plan.source.address();
        let mounted = volumes.mounted_by(&owner).filter(|(point, _)| point.replica.machine() == self.machine.map(Id::name)).map(VolumeEntry::from);
        let lost = mounted.filter_map(|volume| volume.lost(observed));
        RecordError::retained(displaced.into_iter().chain(lost).chain(record.storage_conflict(volumes, plan.source)))?;
        let missing = plan.secrets.iter().any(|secret| known.is_none_or(|(_, held)| !held.secrets.contains_key(secret)));
        let standing = match (&named, recovery, missing) {
            (Some(source), Some((docker, _)), true) => docker.volume_has_entries(self.project, &source.volume, source.subpath.as_deref()).await?.then_some(source.volume.as_str()),
            _ => volume.and_then(|name| find(name).map(|_| name)),
        };
        let mut own = Record { instances: known.map(|(name, held)| (name.clone(), held.clone())).into_iter().collect() };
        let recover = match (standing, recovery, missing) {
            (Some(name), Some((docker, renames)), true) => {
                let source = named.clone().unwrap_or_else(|| VolumeSource::whole(name.to_owned()));
                access::recover(docker, self.project, (&owner, renames), plan.source.hosting, &unit, &source, observed).await?
            }
            _ => None,
        };
        recover.into_iter().for_each(|access| access.restore(own.instances.entry(instance.clone().into()).or_default(), Location::from(self.machine)));
        let wanted = CredentialRequest { instance: instance.clone(), volume, secrets: plan.secrets };
        let needs_original = recovery.is_some() && !matches!(plan.source.hosting, ServiceEngine::Valkey | ServiceEngine::Redis);
        let mut drawn = draw_secrets(own, core::slice::from_ref(&wanted), &standing.filter(|_| needs_original).map(str::to_owned).into_iter().collect(), UnwrapErr(SysRng))?;
        let stored = drawn.instances.entry(instance.clone().into()).or_default();
        if let Some(Engine::Postgres(cluster @ None)) = stored.ownership.as_deref_mut().map(|held| &mut held.engine).filter(|_| standing.is_none()) {
            *cluster = Some(Cluster::default());
        }
        let member = stored.members.entry(Location::from(self.machine)).or_default();
        member.volume = named;
        member.fronts.retain(|process, _| self.fronted.contains(process));
        stored.memory = plan.source.memory;
        stored.cpus = plan.source.cpus;
        stored.startup = plan.installation.as_ref().map_or_else(|| plan.source.settings.clone(), |_| plan.source.startup(self.postgres));
        let logins = plan.requests.iter().flat_map(|request| logins(request.share)).collect::<Vec<_>>();
        Ok(draw_credentials(drawn, instance, logins.iter().map(|(key, kind)| (key.as_str(), *kind)), UnwrapErr(SysRng)))
    }

    // --- [CHANGES]

    fn described<'run>(
        &'run self,
        plan: &ServicePlan<'run>,
        record: &'run Record,
        ContainerHost { docker, private, lifetime, .. }: &'run ContainerHost<'_>,
        observed: &Observation,
        fronts: &[Front<'_>],
    ) -> Result<(Option<(docker::Configuration, Installation)>, ServiceInstance<'run>), DeploymentError> {
        let (source, name) = (plan.source, plan.source.name());
        let stored = self.server(record, name)?;
        let installation = plan.installation.clone().map(|requested| {
            let unit = self.project.container_name(name);
            let is_held = stored.member.volume.is_some() || observed.volumes.iter().any(|volume| volume.name == unit);
            if is_held { requested.preserving(stored.instance.cluster().map(|cluster| &cluster.installation)) } else { Ok(requested) }
        });
        let installation = installation.transpose().map_err(postgres::invalid(name))?;
        let postgres = installation.clone().map(|installation| Engine::Postgres(Some(Cluster { installation, system: None })));
        let engine = postgres.or_else(|| Engine::of(source.hosting)).ok_or_else(|| unserved(source, source.hosting))?;
        let tls = private.zip(self.machine).and_then(|(connectivity, on)| connectivity.server_tls(&source.address(), on));
        let (configuration, instance) = self.target(docker, stored).server((&engine, source.category), plan.memory, *lifetime, fronts, tls, (self.archiving.get(name), plan.seat.as_ref()))?;
        Ok((configuration.zip(installation), instance))
    }

    pub(crate) async fn changes(
        &self,
        host: &ContainerHost<'_>,
        record: &Record,
        refused: Vec<(Address, DeploymentError)>,
        (observed, mut policy): (&Observation, Policy),
        images: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
    ) -> Result<Operations, DeploymentError> {
        let is_accepted = |plan: &&ServicePlan<'_>| refused.iter().all(|(owner, _)| *owner != plan.source.address());
        let accepted = self.entries.iter().filter(is_accepted);
        let fronts = record.fronts(self.machine.map(Id::name), Overwrites::Refused, |name| self.names().any(|declared| declared == name));
        let described = accepted.map(|plan| (plan.source.address(), self.described(plan, record, host, observed, &fronts).map(|(postgres, instance)| ((plan, postgres), instance))));
        let (described, undescribed) = attributed(described);
        let (services, instances): (Vec<_>, Vec<_>) = described.into_iter().unzip();
        let unencrypted = host.private.zip(host.machine).map_or_default(|(connectivity, machine)| connectivity.unencrypted_addresses(machine));
        let placed = ServiceHost { gateway: host.daemon.gateway, lifetime: host.lifetime, addresses: &host.addresses, unencrypted: &unencrypted };
        let mut parts = specs(self.project, placed, instances, host.declared)?;
        let owners = services.iter().map(|(plan, _)| (plan.source.name(), plan.source.category));
        host.private.zip(host.machine).inspect(|(connectivity, machine)| connectivity.join(machine, &mut parts, owners));
        let asking = stream::iter(iter::zip(&services, &parts)).map(async |((plan, postgres), set)| {
            let restarting = async {
                let Some((server, _)) = postgres else { return Ok(None) };
                let target = self.target(host.docker, self.server(record, plan.source.name())?);
                Ok::<_, DeploymentError>(target.postgres()?.needs_restart(set.first(), server, observed).await?)
            };
            (plan.source.address(), restarting.await)
        });
        let (restarts, unanswered) = attributed(asking.buffered(self.bound.get()).collect::<Vec<_>>().await);
        policy.restarting.extend(restarts.into_iter().flatten());
        policy.serving.extend(host.ingress.into_iter().flat_map(|routed| routed.serving).cloned());
        let (plan, prepared, unspecified) = planned(self.project, host, &parts, (observed, policy), images).await?;
        let owned = iter::zip(&services, &parts).flat_map(|((service, _), set)| set.iter().map(move |spec| (spec, service.source.address())));
        let owned = owned.flat_map(|(spec, owner)| [(spec.image.reference.whole(), owner.clone()), (spec.name.clone(), owner)]);
        let containers = host.declared.iter().filter_map(|container| {
            let address = Address::from(&container.id);
            host.environments.contains_key(&address).then(|| (self.project.container_name(container.id.name()), address))
        });
        let units = owned.chain(containers).collect();
        let installing = iter::zip(services, &parts).map(|((service, postgres), set)| {
            let (source, address) = (service.source, service.source.address());
            let is_anonymous = |mount: &&Mount| mount.typ == Some(MountType::VOLUME) && source.volume.is_none() && interface(source.category).keeps_data;
            let mounts = set.iter().flat_map(|spec| spec.body.host_config.iter().flat_map(|settings| settings.mounts.iter().flatten()));
            let volumes = mounts.filter(is_anonymous).filter_map(|mount| Some((mount.target.clone()?, mount.source.clone()?))).collect();
            let certificate = host.private.zip(self.machine).and_then(|(connectivity, on)| connectivity.certificate(connectivity.placement.instance(&address)?, on));
            (address, Installing { name: source.name().clone(), machine: self.machine.cloned(), postgres, has_certificate: certificate.is_some(), volumes })
        });
        let unread = refused.into_iter().chain(undescribed).chain(unanswered).chain(unspecified).collect();
        Ok(Operations { plan, prepared, instances: installing.collect(), units, ports: host.ports.clone(), unread })
    }

    // --- [CONTENTS]

    pub(crate) async fn create(&self, run: &Run, operator: &Operator<'_>, exchange: &MessageExchange, docker: &Docker, claim: &Claim, owners: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let state = claim.with_current_writers().await?;
        let writes = |source: &&Instance| state.writer(source.name()).is_ok_and(|server| server.machine == self.machine);
        let serving = self.entries.iter().map(|plan| plan.source).filter(|source| source.shares.iter().any(|share| owners.contains(&share.owner))).filter(writes);
        let unsettled = Mutex::new(Vec::new());
        let settled = |owner: &Address, result: Result<(), DeploymentError>| unsettled.lock().extend(result.err().map(|error| error.at(owner.clone())));
        let creating = serving.map(async |source| Box::pin(self.reconcile((run, operator, exchange), docker, claim, (source.name(), false), Some(&settled))).await.err());
        let failed = join_all(creating).await;
        DeploymentError::all(failed.into_iter().flatten().chain(unsettled.into_inner()))
    }

    pub(crate) async fn reconcile(
        &self,
        (run, operator, exchange): (&Run, &Operator<'_>, &MessageExchange),
        docker: &Docker,
        claim: &Claim,
        (name, retires): (&Name, bool),
        settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
    ) -> Result<Filled, DeploymentError> {
        let plan = self.entries.iter().find(|plan| plan.source.name() == name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
        if plan.is_proxy() {
            return Ok(Filled::default());
        }
        let filling = Box::pin(self.fill(plan, (run, operator, exchange), docker, claim, retires, settled));
        let Some(proxy) = self.entries.iter().find(|entry| entry.is_proxy() && interface(plan.source.category).is_proxied) else {
            let Reconciled { leaves_databases, changes, failures, .. } = filling.await?;
            return DeploymentError::all(failures).map(|()| Filled { leaves_databases, changes });
        };
        let state = claim.state();
        let proxy = self.target(docker, self.server(&state.services, proxy.source.name())?);
        let users = plan.requests.iter().filter_map(|request| if let ShareKind::Bucket(policy) = &request.share.kind { Some((request.share.object(), [(request, policy.lock)])) } else { None });
        let selected = grouped::<_, _, Vec<_>>(users).into_iter().filter(|(_, users)| users.iter().any(|(request, _)| request.is_selected));
        let (locked, open): (BTreeMap<_, _>, BTreeMap<_, _>) = selected.partition(|(_, users)| {
            let owner = users.iter().find(|(request, _)| !request.share.is_read());
            owner.map_or_else(|| users.iter().any(|(_, is_locked)| *is_locked), |(_, is_locked)| *is_locked)
        });
        traefik::lock(proxy, name, locked.keys().copied()).await?;
        if retires {
            let (buckets, fronts) = (iter::chain(locked.keys(), open.keys()).copied().collect(), self.instances.iter().map(|instance| AsRef::<str>::as_ref(instance.name())).collect());
            traefik::retire(proxy, name, &buckets, &fronts, &state.publications.values().map(|publication| publication.file.as_str()).collect()).await?;
        }
        let Reconciled { leaves_databases, changes, refused, locked, failures, .. } = filling.await?;
        DeploymentError::all(failures)?;
        let tls = if proxy.stored.member.has_certificate { Tls::Optional } else { Tls::Disabled };
        let front = Front { tls, ..object_storage::front(self.server(&state.services, name)?, Overwrites::Refused)? };
        let unlocked = open.iter().filter(|(bucket, users)| !locked.contains(**bucket) && users.iter().all(|(request, _)| !refused.contains(&request.share.owner)));
        traefik::unlock(proxy, front, unlocked.map(|(bucket, _)| *bucket)).await?;
        Ok(Filled { leaves_databases, changes })
    }

    pub(crate) async fn end_former_logins(&self, (operator, docker): (&Operator<'_>, &Docker), claim: &Claim, name: &Name) -> Result<(), DeploymentError> {
        let state = claim.state();
        let ended = state.unheld_logins(name);
        if ended.is_empty() {
            return Ok(());
        }
        let target = self.target(docker, self.server(&state.services, name)?);
        for client in &ended {
            claim.admit().await?;
            client.end_former((operator, &state), target).await?;
        }
        Ok(claim.end_former_logins(name, &ended).await?)
    }

    async fn fill(
        &self,
        plan: &ServicePlan<'_>,
        (run, operator, exchange): (&Run, &Operator<'_>, &MessageExchange),
        docker: &Docker,
        claim: &Claim,
        retires: bool,
        settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
    ) -> Result<Reconciled, DeploymentError> {
        let state = claim.state();
        let (record, name) = (&state.services, plan.source.name());
        let stored = self.server(record, name)?;
        let scoped = (!retires && plan.source.hosting != ServiceEngine::Postgres).then(|| {
            let wanted = plan.requests.iter().flat_map(|request| logins(request.share)).map(|(login, _)| login).collect::<BTreeSet<_>>();
            let mut held = stored.instance.clone();
            held.shares.retain(|login, _| wanted.contains(login));
            held
        });
        let store = self.target(docker, MemberRecord { stored: InstanceRecord { name, instance: scoped.as_ref().unwrap_or(stored.instance) }, ..stored });
        let settle = |refused: BTreeMap<&str, DeploymentError>| {
            let (owned, failures): (Vec<_>, Vec<_>) = refused.into_iter().partition_map(|(name, failure)| {
                let owners = plan.requests.iter().filter(|request| request.is_selected && request.share.native_name == name).map(|request| &request.share.owner).collect::<Vec<_>>();
                match (owners.as_slice(), &settled) {
                    ([first, others @ ..], Some(settled)) => {
                        let unfinished = || DeploymentError::Resource { address: Box::new((*first).clone()), reason: format!("did not finish, and both use `{name}`") };
                        others.iter().for_each(|owner| settled(owner, Err(unfinished())));
                        settled(first, Err(failure));
                        Either::Left(owners)
                    }
                    _ => Either::Right(failure),
                }
            });
            Reconciled { refused: owned.into_iter().flatten().cloned().collect(), failures, .. }
        };
        let reconciled = match plan.source.hosting {
            ServiceEngine::Redis | ServiceEngine::Valkey => valkey::reconcile(store, &plan.requests, state.lent_keys(name), retires).await.map(settle),
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => {
                let reconciled = object_storage::reconcile(store, &plan.requests, state.lent_buckets(name), retires).await;
                reconciled.map(|object_storage::Outcome { locked, refused }| Reconciled { locked, ..settle(refused) })
            }
            ServiceEngine::Postgres => {
                let databases = plan.requests.iter().filter_map(|request| request.database(&state)).collect::<Vec<_>>();
                let prepare = async |made: &BTreeSet<&Address>, _: &BTreeMap<&str, u64>| intend_seeds(operator.document, made, claim).await.map(|()| BTreeMap::new());
                let server = store.postgres()?;
                let (queues, records) = (exchange.server(name), (*store.stored, &*state));
                let reconciling = Box::pin(postgres::reconcile((Some(run), operator, &server), records, &databases, (queues, retires), prepare, async |_, _| Ok(()), settled.as_ref()));
                match reconciling.await {
                    Ok(reconciled) => claim.record_copies(name, &reconciled.copies).await.map(|()| reconciled).map_err(DeploymentError::from),
                    refused => refused,
                }
            }
            ServiceEngine::Traefik | ServiceEngine::Cloudflared | ServiceEngine::Zitadel => Ok(Reconciled { failures: Vec::new(), .. }),
        };
        Ok(DeploymentError::contained(reconciled)?.unwrap_or_else(|error| Reconciled { failures: vec![error], .. }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENGINES]

pub(crate) fn readiness(engine: ServiceEngine) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> {
    match Engine::of(engine) {
        Some(Engine::Postgres(_)) => engine.ports().iter().map(|&port| (port, Ready { probe: Probe::Exec(docker::readiness(port, ADMINISTRATOR)), .. })).collect(),
        Some(Engine::KeyValue(engine)) => BTreeMap::from([valkey::ready(engine)]),
        Some(Engine::ObjectStorage(engine)) => BTreeMap::from([object_storage::ready(engine)]),
        Some(Engine::ReverseProxy) => BTreeMap::from([traefik::ready()]),
        None => BTreeMap::new(),
    }
}

pub(crate) fn unserved<P>(instance: &Instance<P>, engine: ServiceEngine) -> Refusal {
    let usual = interface(instance.category).engine.filter(|usual| usual.is_runnable());
    let remedy = usual
        .map_or_else(|| "Use a provider of your own, and give the app its values as `settings`".to_owned(), |usual| format!("Leave `{engine}` out of `selfHosted`, and {usual} runs in its place"));
    Site::from(instance.address()).refuse(format!("needs {engine} to supply {}, which no deployment can run. {remedy}", instance.category))
}

// --- [RESOLUTION]

fn attributed<T>(outcomes: impl IntoIterator<Item = (Address, Result<T, DeploymentError>)>) -> (Vec<T>, Vec<(Address, DeploymentError)>) {
    outcomes.into_iter().partition_map(|(owner, outcome)| match outcome {
        Ok(value) => Either::Left(value),
        Err(error) => Either::Right((owner, error)),
    })
}

pub(crate) fn bucket_spec(BucketPolicy { public, expire, lock, origins }: &BucketPolicy) -> BucketSpec {
    let versions = if *lock { Versions::Locked } else { Versions::Unchanged };
    BucketSpec { public: *public, versions, expiration_days: expire.map(|days| days.0), origins: origins.iter().map(ToString::to_string).collect() }
}

// --- [RECORDS]

fn logins(share: &Share) -> impl Iterator<Item = (String, CredentialKind)> {
    let native_name = &share.native_name;
    let owner = if matches!(share.kind, ShareKind::Bucket(_)) { CredentialKind::Key } else { CredentialKind::Login };
    let reader = matches!(share.kind, ShareKind::Database { .. }).then_some(EngineRole::Reader);
    let migrator = matches!(share.kind, ShareKind::Database { structure: Some(_), .. }).then_some(EngineRole::Migrator);
    let generated = reader.into_iter().chain(migrator).map(|role| engine_role(native_name, role)).chain(roles(share));
    iter::once((native_name.clone(), owner)).chain(generated.map(|role| (role, CredentialKind::Login)))
}

pub(crate) fn issued(record: Record, sources: &[Instance]) -> Result<Record, DeploymentError> {
    let (placed, refused) = record.place(sources.iter().map(|source| (source, source.hosting)));
    DeploymentError::all(refused.into_iter().map(|(owner, refusal)| DeploymentError::from(refusal).at(owner)))?;
    let wanted = sources.iter().map(|source| CredentialRequest { instance: source.name().clone(), volume: None, secrets: source.hosting.secrets().unwrap_or_default() }).collect::<Vec<_>>();
    let drawn = draw_secrets(placed, &wanted, &BTreeSet::new(), UnwrapErr(SysRng))?;
    Ok(sources.iter().fold(drawn, |drawn, source| {
        let wanted = source.shares.iter().flat_map(logins).collect::<Vec<_>>();
        let mut issued = draw_credentials(drawn, source.name(), wanted.iter().map(|(login, kind)| (login.as_str(), *kind)), UnwrapErr(SysRng));
        issued.instances.entry(source.name().clone().into()).or_default().members.entry(Location::Local).or_default();
        issued
    }))
}

pub(crate) fn drafted((docker, project): (&Docker, &Project), source: &Instance, memory: Option<Size>, bound: NonZero<usize>) -> Result<NEVec<ContainerSpec>, DeploymentError> {
    let ports = source.hosting.ports().iter().map(|&port| ((source.name().clone(), ListeningPort::Server(port)), port)).collect();
    let mut record = issued(Record::default(), core::slice::from_ref(source))?.with_ports(None, ports);
    record.instances.values_mut().for_each(|instance| instance.startup.clone_from(&source.settings));
    let engine = Engine::of(source.hosting).ok_or_else(|| unserved(source, source.hosting))?;
    let target = ServiceTarget { docker, project, stored: record.member(source.name(), None)?, bound };
    target.server((&engine, source.category), memory, ServiceLifetime::Durable, &[], None, (None, None)).map(|(_, instance)| instance.containers)
}

pub(crate) fn credentials(record: &Record) -> BTreeMap<Name, BTreeMap<&str, Credential<'_>>> {
    let instances = record.instances.iter().map(|(instance, held)| {
        let credentials = held.shares.iter().map(|(native_name, share)| {
            let credential = match (share, held.credentials.logins.get(native_name)) {
                (ShareCredentials::Login { .. }, Some(login)) => Credential::Login { user: &login.user, password: &login.password },
                (ShareCredentials::Login { password }, None) => Credential::Password(password),
                (ShareCredentials::Key { id, secret }, _) => Credential::Key { id, secret },
            };
            (native_name.as_str(), credential)
        });
        (instance.0.clone(), credentials.collect())
    });
    instances.collect()
}

pub(crate) fn local_servers<'record>(instances: &[Instance], record: &'record Record, binding: &Binding<()>, proxy: Option<&Name>) -> BTreeMap<Name, Serving<'record>> {
    let mut logins = credentials(record);
    let servers = instances.iter().map(|instance| {
        let (name, unassigned) = (instance.name(), BTreeMap::new());
        let published = record.member(name, None).map_or(&unassigned, |server| &server.member.ports);
        let listener = instance.listener(binding.clone(), proxy, published, str::to_owned);
        let endpoint = listener.and_then(|listener| Endpoint::new(instance.category, &listener.endpoints()));
        (name.clone(), Serving { endpoint, credentials: logins.remove(name).unwrap_or_default() })
    });
    servers.collect()
}
