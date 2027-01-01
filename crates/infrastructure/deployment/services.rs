use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ipnet::IpNet;
use itertools::Either;
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use zirbana::app::process::{Probe, Probed, Ready};
use zirbana::errors::{Refusal, Site};
use zirbana::grant::Access;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Segment};
use zirbana_certificates::Certificate;
use zirbana_docker::{ContainerSpec, Gateway, ProjectClient, SharedNetwork};
use zirbana_object_storage::buckets::{BucketSpec, Versions};
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::connection::{Credential, Endpoint, Serving};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{BucketPolicy, Instance, Share};
use zirbana_postgres::docker;
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::pgbackrest::Archiving;
use zirbana_postgres::pgbouncer::PoolerLimits;
use zirbana_postgres::replication::Membership;
use zirbana_reachability::paths::Binding;
use zirbana_state::StateFailure;
use zirbana_state::exchange::{Effect, Task};

use self::containers::{ServiceHost, ServiceInstance};
use self::hosted::HostedClient;
use self::hosts::ShareRequest;
use self::operations::Installing;
use self::postgres::ServerRequest;
use self::postgres::queues::exchange::MessageExchange;
use self::postgres::queues::roles;
use self::postgres::schemas::SchemaInputs;
use crate::DeploymentError;
use crate::containers::pinned;
use crate::continuity::recovery::hosted::former;
use crate::operator::{Claimed, Context};
use crate::state::grants::{self, Backends, ServedObject};
use crate::state::record::{self, Cluster, Engine, InstanceRecord, ListeningPort, Location, MemberRecord, Record};
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod access;
pub(crate) mod containers;
mod contents;
pub(crate) mod credentials;
pub(crate) mod external;
pub(crate) mod hosted;
pub(crate) mod hosts;
pub(crate) mod members;
pub(crate) mod object_storage;
pub(crate) mod operations;
pub(crate) mod poolers;
pub(crate) mod postgres;
pub(crate) mod removal;
pub(crate) mod traefik;
pub(crate) mod valkey;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Reconciled {
    pub(crate) leaves_databases: bool = false,
    pub(crate) refused: BTreeSet<Address> = BTreeSet::new(),
    pub(crate) locked: BTreeSet<String> = BTreeSet::new(),
    pub(crate) failures: Vec<DeploymentError>,
}

impl Reconciled {
    fn complete(self) -> Result<Self, DeploymentError> {
        let Self { failures, .. } = self;
        DeploymentError::all(failures).map(|()| Self { failures: Vec::new(), ..self })
    }
}

#[derive(Default)]
pub(crate) struct Settled {
    locked: BTreeSet<String> = BTreeSet::new(),
    pub(crate) refused: BTreeMap<String, DeploymentError> = BTreeMap::new(),
    pub(crate) failures: Vec<DeploymentError> = Vec::new(),
}

pub(crate) struct Terms<'run> {
    pub(crate) budgets: Option<&'run BTreeMap<Address, Size>> = None,
    pub(crate) engine: Option<Engine> = None,
    pub(crate) tls: Option<(&'run Certificate, BTreeSet<IpNet>)> = None,
    pub(crate) peers: Vec<SharedNetwork> = Vec::new(),
    pub(crate) archiving: Option<&'run Archiving> = None,
    pub(crate) membership: Option<&'run Membership> = None,
}

#[derive(Clone, Copy)]
pub(crate) struct ServiceTarget<'target> {
    pub(crate) docker: &'target ProjectClient,
    pub(crate) stored: MemberRecord<'target>,
}

impl<'target> ServiceTarget<'target> {
    pub(crate) fn container(self) -> String { self.docker.project.container_name(self.stored.name) }
    pub(crate) fn volume(self) -> String { self.stored.member.volume.as_ref().map_or_else(|| self.container(), |source| source.volume.clone()) }

    pub(crate) fn service(self, host: &ServiceHost<'_>, Terms { budgets, engine, tls, peers, archiving, membership }: Terms<'_>) -> Result<ServiceInstance<'target>, DeploymentError> {
        let (Self { docker, stored }, ServiceHost { storage, fronts, .. }) = (self, *host);
        let (InstanceRecord { name, instance }, ownership) = (*stored, stored.ownership()?);
        let engine = engine.as_ref().unwrap_or(&ownership.engine);
        let (served, category) = (ServiceEngine::from(engine), ownership.category);
        let memory = budgets.map_or_else(|| self.memory(), |budgets| budgets.get(&instance.address(name)).copied());
        let (image, shared, certificate) = (|| pinned(served.image()), docker.project.network().name, tls.as_ref().map(|(certificate, _)| *certificate));
        let volume = (storage == docker::Storage::Durable).then(|| self.container());
        let (container, networks, postgres) = match engine {
            Engine::Postgres(cluster) => {
                let Cluster { installation, .. } = cluster.as_ref().ok_or_else(|| stored.missing("extensions its data volume was made with"))?;
                let configuration = postgres::configuration(installation, &instance.startup, memory, storage).map_err(postgres::invalid(name))?;
                let (former_administrator, tls) = (postgres::former_administrator(instance), tls.map(server_tls));
                let configuration = docker::Configuration { former_administrator, tls, archiving: archiving.cloned(), membership: membership.cloned(), ..configuration };
                (self.postgres()?.spec(&configuration)?, nev![shared], Some((configuration, installation.clone())))
            }
            Engine::KeyValue(engine) => (valkey::container(self, (*engine, category), image(), memory, volume, certificate)?, nev![shared], None),
            Engine::ObjectStorage(engine) => (object_storage::container(self, *engine, image(), memory, volume)?, nev![self.container()], None),
            Engine::ReverseProxy => {
                let networks = NEVec::from((shared, fronts.iter().map(|front| docker.project.container_name(front.name)).collect()));
                (traefik::container(self, image(), fronts, certificate)?, networks, None)
            }
        };
        served.ports().iter().try_for_each(|&port| stored.port(port).map(drop))?;
        let container = host.container(docker, (name, Some((served, stored))), networks, peers, container)?;
        let server = Installing { name: name.clone(), machine: stored.machine.cloned(), postgres, has_certificate: certificate.is_some() };
        Ok(ServiceInstance { stored, container, server })
    }

    pub(crate) async fn settle(self, requests: &[ShareRequest<'_>], state: &Snapshot, leaving: BTreeSet<&str>, tasks: &[Task<Backends>]) -> Result<Settled, DeploymentError> {
        match &self.stored.ownership()?.engine {
            Engine::KeyValue(_) => valkey::settle(self, requests, state, leaving, tasks).await,
            Engine::ObjectStorage(_) => object_storage::settle(self, requests, state, leaving, tasks).await,
            Engine::Postgres(_) | Engine::ReverseProxy => Ok(Settled::default()),
        }
    }

    pub(crate) async fn grant(self, source: &Instance, inputs: &SchemaInputs, exchange: &MessageExchange) -> Result<PoolerLimits, DeploymentError> {
        let requests = source.shares.iter().map(|share| ShareRequest::new(share, inputs, true)).collect::<Vec<_>>();
        DeploymentError::all(requests.iter().filter_map(ShareRequest::refusal).cloned())?;
        let state = Snapshot::default();
        if let Engine::Postgres(_) = &self.stored.ownership()?.engine {
            let (server, request) = (self.postgres()?, ServerRequest::new(*self.stored, &state, exchange, requests.iter().filter_map(|request| request.database(&state))));
            request.copy(&server).await?;
            return request.limits(&server, |limits| limits.pooler(|_| true)).await;
        }
        let Settled { refused, failures, .. } = self.settle(&requests, &state, BTreeSet::new(), &[]).await?;
        DeploymentError::all(refused.into_values().chain(failures)).map(|()| PoolerLimits::default())
    }

    pub(crate) async fn withdraw(self, source: &Instance) -> Result<(), DeploymentError> {
        let discarded = self.discard(source.shares.iter().map(|share| share.native_name.as_str()).collect()).await;
        DeploymentError::collected(discarded.into_values())
    }

    pub(crate) async fn unrecorded(self) -> Result<BTreeSet<String>, DeploymentError> {
        let ownership = self.stored.instance.ownership.as_deref();
        let known = ownership.into_iter().flat_map(|held| held.shares.keys()).map(String::as_str).collect();
        match ownership.map(|held| &held.engine) {
            Some(Engine::Postgres(_)) => Ok(self.postgres()?.other_databases(&known).await?),
            Some(Engine::ObjectStorage(_)) => {
                let buckets = object_storage::connected(self, async |server| Ok(server.storage().bucket_names().await?)).await?;
                Ok(buckets.into_iter().filter(|bucket| !known.contains(bucket.as_str())).collect())
            }
            Some(Engine::KeyValue(_)) => valkey::connected(self, async |server| Ok(server.other_prefixes(&known, 8).await?)).await,
            Some(Engine::ReverseProxy) | None => Err(DeploymentError::refused(self.stored.name, "no question lists what this server holds")),
        }
    }

    fn memory(self) -> Option<Size> {
        let instance = self.stored.instance;
        instance.memory.or_else(|| {
            let ownership = instance.ownership.as_deref()?;
            let engine = ServiceEngine::from(&ownership.engine);
            match self.stored.machine {
                Some(_) => engine.memory(ownership.category),
                None => engine.fixed_memory(ownership.category),
            }
        })
    }

    fn leaving(self, requests: &[ShareRequest<'_>]) -> BTreeSet<&'target str> {
        let requested = requests.iter().map(|request| request.share.native_name.as_str()).collect::<BTreeSet<_>>();
        let instance = self.stored.instance;
        let recorded = instance.logins.keys().chain(instance.ownership.iter().flat_map(|held| held.shares.keys())).map(String::as_str);
        recorded.filter(|name| !requested.contains(name)).collect()
    }

    fn lent<'held>(self, state: &'held Snapshot, tasks: &'held [Task<Backends>]) -> impl Iterator<Item = (&'held ServedObject, &'held grants::Credential, Option<Access>)> {
        let lasting = state.lent_logins(self.stored.name).filter_map(|(object, lease, login)| Some((object, login.credential.as_ref()?, Some(lease.terms.access))));
        let ending = tasks.iter().filter(|task| matches!(task.effect, Effect::End)).filter_map(|task| Some((task.server.as_ref()?, task.credential.as_ref()?, None)));
        lasting.chain(ending)
    }
}

#[derive(Clone, Copy, derive_more::Deref)]
pub(crate) struct Administration<'server> {
    #[deref]
    server: zirbana_postgres::Server<'server>,
    pub(crate) hosted: Option<&'server HostedClient<'server>>,
}

#[derive(Clone, Copy, derive_more::From)]
pub(crate) enum RecordSource<'run> {
    Claim(&'run Claim),
    Plan(&'run Snapshot),
}

impl<'run> RecordSource<'run> {
    pub(crate) const fn claim(self) -> Option<&'run Claim> {
        match self {
            Self::Claim(claim) => Some(claim),
            Self::Plan(_) => None,
        }
    }

    pub(crate) fn state(self) -> Either<Arc<Snapshot>, &'run Snapshot> {
        match self {
            Self::Claim(claim) => Either::Left(claim.state()),
            Self::Plan(state) => Either::Right(state),
        }
    }

    async fn read(self) -> Result<Either<Arc<Snapshot>, &'run Snapshot>, StateFailure> {
        match self {
            Self::Claim(claim) => {
                claim.admit().await?;
                Ok(Either::Left(claim.with_current_writers().await?))
            }
            Self::Plan(state) => Ok(Either::Right(state)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ADMINISTRATION]

impl Context<'_> {
    pub(crate) async fn administer<T>(&self, records: RecordSource<'_>, instance: &Name, work: impl AsyncFnOnce(Administration<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let state = self.run.bounded(async || Ok::<_, DeploymentError>(records.read().await?)).await?;
        let runtime = state.services.address(instance).child(Segment::Runtime);
        match self.to_operator().filter(|_| state.hosted_server(&runtime).is_some()) {
            Some(operator) => {
                let hosted = self.run.bounded(async || operator.hosted_client(&state, &runtime).await).await?;
                Box::pin(hosted.administer(&state, None, work)).await
            }
            None => self.reach(records, &state, instance, async |target| work(target.administration()?).await).await,
        }
    }

    pub(crate) async fn serve<T>(&self, records: RecordSource<'_>, instance: &Name, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let state = self.run.bounded(async || Ok::<_, DeploymentError>(records.read().await?)).await?;
        self.reach(records, &state, instance, work).await
    }

    async fn reach<T>(&self, records: RecordSource<'_>, state: &Snapshot, instance: &Name, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let serving = async || {
            let stored = state.writer(instance)?;
            let docker = self.docker(stored.machine.map(Id::name), state).await?;
            let docker = match records {
                RecordSource::Claim(claim) => claim.fenced(docker),
                RecordSource::Plan(_) => docker,
            };
            work(ServiceTarget { docker: &docker, stored }).await
        };
        self.run.bounded(serving).await
    }
}

impl Claimed<'_> {
    pub(crate) async fn end_former_client(&self, state: &Snapshot, instance: &Name, task: &Task<Backends>) -> Result<(), DeploymentError> {
        let server = state.services.address(instance);
        let served = task.server.as_ref().filter(|_| matches!(task.effect, Effect::End));
        let Some(former) = served.and_then(|served| former(state, &server, served.hosted.as_ref()?)) else { return Ok(()) };
        self.administer_former(state, &server.child(Segment::Runtime), Some(former), async |server| self.context().end_client(&server, task).await).await.map(drop)
    }
}

// --- [ENGINES]

pub(crate) fn readiness(engine: ServiceEngine) -> BTreeMap<NonZero<u16>, Probed<Ready>> {
    match Engine::of(engine) {
        Some(Engine::Postgres(_)) => engine.ports().iter().map(|&port| (port, Probe::Exec(docker::readiness(port, ADMINISTRATOR)).into())).collect(),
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

pub(crate) fn bucket_spec(BucketPolicy { public, expire, lock, origins }: &BucketPolicy) -> BucketSpec {
    let versions = if *lock { Versions::Locked } else { Versions::Unchanged };
    BucketSpec { public: *public, versions, expiration_days: expire.map(|days| days.0), origins: origins.iter().map(ToString::to_string).collect(), ..BucketSpec::default() }
}

fn server_tls((Certificate { chain, key, .. }, plaintext): (&Certificate, BTreeSet<IpNet>)) -> docker::ServerTls {
    docker::ServerTls { chain: chain.clone(), key: key.expose_secret().into(), plaintext }
}

// --- [RESOLUTION]

pub(crate) fn answered(task: Task<Backends>, outcome: Result<(), DeploymentError>) -> Result<Task<Backends>, DeploymentError> {
    match outcome {
        Ok(()) => Ok(task),
        Err(failure) => Err(failure.at(task.object)),
    }
}

fn conclude<'owner>(
    mut owners: impl Iterator<Item = &'owner Address>,
    object: &str,
    settled: Option<&dyn Fn(&Address, Result<(), DeploymentError>)>,
    result: Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let Some((first, settled)) = owners.next().zip(settled) else { return result };
    let unfinished = |_: &DeploymentError| DeploymentError::refused(first, format!("did not finish, and both use `{object}`"));
    owners.for_each(|owner| settled(owner, result.as_ref().copied().map_err(unfinished)));
    settled(first, result);
    Ok(())
}

// --- [RECORDS]

pub(crate) fn unclaimed<P>(instance: &Instance<P>, state: &Snapshot) -> BTreeSet<String> {
    let Some(record) = state.services.instances.get(instance.name()) else { return BTreeSet::new() };
    let current = instance.shares.iter().flat_map(Share::logins).map(|(_, login)| login).collect::<BTreeSet<_>>();
    let recorded = match record.engine() {
        Some(Engine::Postgres(_)) => Either::Left(postgres::recorded_names(record)),
        _ => Either::Right(record.ownership.iter().flat_map(|owner| owner.shares.keys()).chain(record.logins.keys()).map(String::as_str)),
    };
    recorded.filter(|name| !current.contains(*name) && !record.is_revoked(name)).map(str::to_owned).collect()
}

pub(crate) fn issued(mut record: Record, sources: &[Instance]) -> Result<Record, DeploymentError> {
    DeploymentError::all(record.place(sources).into_iter().map(|(owner, refusal)| refusal.at(owner)))?;
    sources.iter().for_each(|source| record.instances.entry(source.name().clone().into()).or_default().declare(source, Location::Local, &source.shares));
    Ok(record)
}

pub(crate) fn drafted(docker: &ProjectClient, source: &Instance) -> Result<ContainerSpec, DeploymentError> {
    let ports = source.hosting.ports().iter().map(|&port| ((source.name().clone(), ListeningPort::Server(port)), port)).collect();
    let mut record = issued(Record::default(), core::slice::from_ref(source))?;
    record.record_ports(None, ports);
    let target = ServiceTarget { docker, stored: record.member(source.name(), None)? };
    target.service(&ServiceHost { gateway: Gateway::Native, .. }, Terms { .. }).map(|service| service.container)
}

pub(crate) fn credentials(record: &Record) -> BTreeMap<Name, BTreeMap<&str, Credential<'_>>> {
    let instances = record.instances.iter().map(|(instance, held)| (instance.0.clone(), held.logins.iter().map(|(role, login)| (role.as_str(), login.current().into())).collect()));
    instances.collect()
}

pub(crate) fn own_proxy(server: &Name) -> Result<Name, DeploymentError> { Ok(Name::try_new(format!("{server}-proxy"))?) }

pub(crate) fn local_servers<'record>(instances: &[Instance], record: &'record Record, binding: &Binding<()>) -> BTreeMap<Name, Serving<'record>> {
    let mut logins = credentials(record);
    let shared = instances.iter().find(|instance| instance.hosting == ServiceEngine::Traefik).map(Instance::name);
    let servers = instances.iter().map(|instance| {
        let name = instance.name();
        let proxy = shared.cloned().or_else(|| own_proxy(name).ok());
        let listener = instance.listener(binding.clone(), proxy.as_ref(), &record.published(name, None), str::to_owned);
        let endpoint = listener.and_then(|listener| Endpoint::new(instance.category, &listener.endpoints()));
        (name.clone(), Serving { endpoint, credentials: logins.remove(name).unwrap_or_default() })
    });
    servers.collect()
}

fn issue<'share>(held: &mut record::Instance, shares: impl IntoIterator<Item = &'share Share>) {
    for share in shares {
        let native_name = &share.native_name;
        let reader = share.kind.try_as_database_ref().map(|_| EngineRole::Reader);
        let migrator = share.structure().map(|_| EngineRole::Migrator);
        let generated = reader.into_iter().chain(migrator).map(|role| engine_role(native_name, role)).chain(roles(share));
        held.issue(native_name, share.object(), iter::once(native_name.clone()).chain(generated));
    }
}

impl record::Instance {
    fn declare<'share>(&mut self, source: &Instance, location: Location, shares: impl IntoIterator<Item = &'share Share>) {
        self.members.entry(location).or_default();
        (self.memory, self.cpus) = (source.memory, source.cpus);
        self.startup.clone_from(&source.settings);
        issue(self, shares);
        Engine::of(source.hosting).iter().for_each(|engine| self.initialize(engine));
    }
}
