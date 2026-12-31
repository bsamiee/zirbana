use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use ipnet::IpNet;
use itertools::Either;
use nonempty_collections::{NEVec, nev};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::ExposeSecret;
use zirbana::app::process::{Probe, Ready};
use zirbana::errors::{Refusal, Site};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Segment};
use zirbana_certificates::Certificate;
use zirbana_docker::{ContainerSpec, ProjectClient, SharedNetwork};
use zirbana_object_storage::buckets::{BucketSpec, Versions};
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::connection::{Credential, Endpoint, Serving};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{BucketPolicy, Instance, Share, ShareKind};
use zirbana_postgres::docker;
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::pgbackrest::Archiving;
use zirbana_postgres::replication::Membership;
use zirbana_postgres::roles::PoolerChanges;
use zirbana_reachability::paths::Binding;
use zirbana_state::StateFailure;
use zirbana_state::exchange::{Effect, Task};

use self::containers::{ServiceInstance, ServiceLifetime};
use self::hosted::HostedClient;
use self::hosts::ShareRequest;
use self::postgres::ServerRequest;
use self::postgres::queues::exchange::MessageExchange;
use self::postgres::queues::roles;
use self::postgres::schemas::SchemaInputs;
use self::traefik::Front;
use crate::DeploymentError;
use crate::containers::pinned;
use crate::continuity::recovery::hosted::former;
use crate::operator::{Claimed, Context};
use crate::state::grants::Backends;
use crate::state::record::{Cluster, CredentialKind, CredentialRequest, Engine, InstanceRecord, ListeningPort, Location, MemberRecord, Record, ShareCredentials, draw_credentials, draw_secrets};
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
pub(crate) mod postgres;
pub(crate) mod removal;
pub(crate) mod routers;
pub(crate) mod traefik;
pub(crate) mod valkey;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Reconciled {
    pub(crate) leaves_databases: bool = false,
    pub(crate) refused: BTreeSet<Address> = BTreeSet::new(),
    pub(crate) locked: BTreeSet<String> = BTreeSet::new(),
    pub(crate) changes: PoolerChanges = PoolerChanges { databases: BTreeSet::new(), logins: BTreeMap::new() },
    pub(crate) failures: Vec<DeploymentError>,
}

impl Reconciled {
    fn complete(self) -> Result<Self, DeploymentError> {
        let Self { failures, .. } = self;
        DeploymentError::all(failures).map(|()| Self { failures: Vec::new(), ..self })
    }
}

#[derive(Default)]
struct Settled<'share> {
    locked: BTreeSet<String>,
    refused: BTreeMap<&'share str, DeploymentError>,
}

pub(crate) struct Terms<'run> {
    pub(crate) lifetime: ServiceLifetime<'run>,
    pub(crate) memory: Option<Size>,
    pub(crate) fronts: &'run [Front<'run>] = &[],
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

    pub(crate) fn memory(self) -> Option<Size> {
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

    pub(crate) fn service(self, Terms { lifetime, memory, fronts, engine, tls, peers, archiving, membership }: Terms<'_>) -> Result<ServiceInstance<'target>, DeploymentError> {
        let Self { docker, stored } = self;
        let (InstanceRecord { name, instance }, ownership) = (*stored, stored.ownership()?);
        let engine = engine.as_ref().unwrap_or(&ownership.engine);
        let (served, category) = (ServiceEngine::from(engine), ownership.category);
        served.secrets().into_iter().flatten().try_for_each(|&secret| stored.secret(secret).map(drop))?;
        let (image, shared, certificate) = (|| pinned(served.image()), docker.project.network().name, tls.as_ref().map(|(certificate, _)| *certificate));
        let (containers, networks, postgres) = match engine {
            Engine::Postgres(cluster) => {
                let Cluster { installation, .. } = cluster.as_ref().ok_or_else(|| stored.missing("extensions its data volume was made with".to_owned()))?;
                let configuration = postgres::configuration(installation, &instance.startup, memory, lifetime.storage()).map_err(postgres::invalid(name))?;
                let tls = tls.map(|(Certificate { chain, key, .. }, plaintext)| docker::ServerTls { chain: chain.clone(), key: key.expose_secret().into(), plaintext });
                let configuration =
                    docker::Configuration { former_administrator: postgres::former_administrator(instance), tls, archiving: archiving.cloned(), membership: membership.cloned(), ..configuration };
                (self.postgres()?.containers(&configuration)?, nev![shared], Some((configuration, installation.clone())))
            }
            Engine::KeyValue(engine) => (nev![valkey::container(self, (*engine, category), image(), memory, lifetime, certificate)?], nev![shared], None),
            Engine::ObjectStorage(engine) => (nev![object_storage::container(self, *engine, image(), memory, lifetime)?], nev![self.container()], None),
            Engine::ReverseProxy => {
                let networks = NEVec::from((shared, fronts.iter().map(|front| docker.project.container_name(front.name)).collect()));
                (nev![traefik::container(self, image(), fronts, certificate)?], networks, None)
            }
        };
        Ok(ServiceInstance { stored, engine: served, containers, networks, peers, postgres, has_certificate: certificate.is_some() })
    }

    fn leaving(self, requests: &[ShareRequest<'_>]) -> BTreeSet<&'target str> {
        let requested = requests.iter().map(|request| request.share.native_name.as_str()).collect::<BTreeSet<_>>();
        let instance = self.stored.instance;
        let recorded = instance.shares.keys().chain(instance.ownership.iter().flat_map(|held| held.shares.keys())).map(String::as_str);
        recorded.filter(|name| !requested.contains(name)).collect()
    }

    async fn settle(self, requests: &'target [ShareRequest<'_>], state: &'target Snapshot, leaving: BTreeSet<&'target str>) -> Result<Settled<'target>, DeploymentError> {
        match &self.stored.ownership()?.engine {
            Engine::KeyValue(_) => valkey::reconcile(self, requests, state, leaving).await,
            Engine::ObjectStorage(_) => object_storage::reconcile(self, requests, state, leaving).await,
            Engine::Postgres(_) | Engine::ReverseProxy => Ok(Settled::default()),
        }
    }

    pub(crate) async fn grant(self, source: &Instance, inputs: &SchemaInputs, exchange: &MessageExchange) -> Result<(), DeploymentError> {
        let requests = source.shares.iter().map(|share| ShareRequest::new(source.name(), share, inputs, true)).collect::<Result<Vec<_>, _>>()?;
        let state = Snapshot::default();
        if let Engine::Postgres(_) = &self.stored.ownership()?.engine {
            return ServerRequest::new(*self.stored, &state, exchange, requests.iter().filter_map(|request| request.database(&state))).copy(&*self.postgres()?).await;
        }
        DeploymentError::all(self.settle(&requests, &state, BTreeSet::new()).await?.refused.into_values())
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
            Some(Engine::ObjectStorage(_)) => {
                let buckets = object_storage::connected(self, async |server| Ok(server.storage().bucket_names().await?)).await?;
                Ok(buckets.into_iter().filter(|bucket| !known.contains(bucket.as_str())).collect())
            }
            Some(Engine::KeyValue(_)) => valkey::connected(self, async |server| Ok(server.other_prefixes(&known, 8).await?)).await,
            Some(Engine::ReverseProxy) | None => Err(DeploymentError::Unsupported { target: self.stored.name.clone(), reason: "no question lists what this server holds".to_owned() }),
        }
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

impl Context<'_> {
    pub(crate) async fn administer<T>(&self, records: RecordSource<'_>, instance: &Name, work: impl AsyncFnOnce(Administration<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let state = self.run.bounded(async || Ok::<_, DeploymentError>(records.read().await?)).await?;
        let runtime = state.services.address(instance).child(Segment::Runtime);
        match self.to_operator().filter(|_| state.hosted_server(&runtime).is_some()) {
            Some(operator) => {
                let hosted = self.run.bounded(async || operator.hosted_client(&state, &runtime).await).await?;
                Box::pin(hosted.administer(&state, None, work)).await
            }
            None => self.reach(records, &state, instance, async |target| work(Administration { server: *target.postgres()?, hosted: None }).await).await,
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
        let hosted = self.run.bounded(async || self.find_hosted_client(state, &server.child(Segment::Runtime), Some(former)).await).await?;
        let Some(hosted) = hosted else { return Ok(()) };
        Box::pin(hosted.administer(state, None, async |server| self.end_client(&server, task).await)).await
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

pub(crate) fn bucket_spec(BucketPolicy { public, expire, lock, origins }: &BucketPolicy) -> BucketSpec {
    let versions = if *lock { Versions::Locked } else { Versions::Unchanged };
    BucketSpec { public: *public, versions, expiration_days: expire.map(|days| days.0), origins: origins.iter().map(ToString::to_string).collect(), ..BucketSpec::default() }
}

fn conclude<'owner>(
    mut owners: impl Iterator<Item = &'owner Address>,
    object: &str,
    settled: Option<&impl Fn(&Address, Result<(), DeploymentError>)>,
    result: Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let Some((first, settled)) = owners.next().zip(settled) else { return result };
    let unfinished = |_: &DeploymentError| DeploymentError::Resource { address: Box::new(first.clone()), reason: format!("did not finish, and both use `{object}`") };
    owners.for_each(|owner| settled(owner, result.as_ref().copied().map_err(unfinished)));
    settled(first, result);
    Ok(())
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

fn with_logins<'share>(record: Record, instance: &Name, shares: impl IntoIterator<Item = &'share Share>) -> Record {
    draw_credentials(record, instance, shares.into_iter().flat_map(logins), UnwrapErr(SysRng))
}

pub(crate) fn issued(record: Record, sources: &[Instance]) -> Result<Record, DeploymentError> {
    let (placed, refused) = record.place(sources);
    DeploymentError::all(refused.into_iter().map(|(owner, refusal)| DeploymentError::from(refusal).at(owner)))?;
    let wanted = sources.iter().map(|source| CredentialRequest { instance: source.name().clone(), volume: None, secrets: source.hosting.secrets().unwrap_or_default() }).collect::<Vec<_>>();
    let drawn = draw_secrets(placed, &wanted, UnwrapErr(SysRng))?;
    Ok(sources.iter().fold(drawn, |drawn, source| {
        let mut issued = with_logins(drawn, source.name(), &source.shares);
        issued.instances.entry(source.name().clone().into()).or_default().members.entry(Location::Local).or_default();
        issued
    }))
}

pub(crate) fn drafted(docker: &ProjectClient, source: &Instance, memory: Option<Size>) -> Result<NEVec<ContainerSpec>, DeploymentError> {
    let ports = source.hosting.ports().iter().map(|&port| ((source.name().clone(), ListeningPort::Server(port)), port)).collect();
    let mut record = issued(Record::default(), core::slice::from_ref(source))?.with_ports(None, ports);
    record.instances.values_mut().for_each(|instance| instance.startup.clone_from(&source.settings));
    let target = ServiceTarget { docker, stored: record.member(source.name(), None)? };
    target.service(Terms { lifetime: ServiceLifetime::Durable, memory, .. }).map(|service| service.containers)
}

pub(crate) fn credentials(record: &Record) -> BTreeMap<Name, BTreeMap<&str, Credential<'_>>> {
    let instances = record.instances.iter().map(|(instance, held)| {
        let credentials = held.shares.iter().map(|(native_name, share)| {
            let credential = match (share, held.credentials.logins.get(native_name)) {
                (ShareCredentials::Login { .. }, Some(login)) => Credential::Login { user: &login.user, password: &login.password },
                (ShareCredentials::Login { password }, None) => Credential::Login { user: native_name, password },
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
