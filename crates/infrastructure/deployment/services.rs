use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, MountVolumeOptions, RestartPolicy, RestartPolicyNameEnum};
use futures::future::OptionFuture;
use ipnet::IpNet;
use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use zirbana::app::process::Probe;
use zirbana::errors::{Refusal, Site};
use zirbana::grant::Access;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_certificates::Certificate;
use zirbana_docker::ports::{PublishedPort, publish, requested};
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, Gateway, Label, Owner, ProjectClient, SharedNetwork, containers};
use zirbana_object_storage::buckets::{BucketSpec, Versions};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{BucketPolicy, Instance, Share};
use zirbana_postgres::docker;
use zirbana_postgres::installation::{ADMINISTRATOR, Installation, PORT};
use zirbana_postgres::pgbackrest::Archiving;
use zirbana_postgres::pgbouncer::PoolerLimits;
use zirbana_postgres::replication::{self, Membership};
use zirbana_reverse_proxy::traefik::Routes;
use zirbana_service_manager::supervision::{Logs, Stop};
use zirbana_state::exchange::{Effect, Task};

use self::hosted::HostedClient;
use self::hosts::ShareRequest;
use self::postgres::ServerRequest;
use self::postgres::queues::{MessageExchange, roles};
use self::postgres::schemas::SchemaInputs;
use self::traefik::{Front, STARTUP};
use crate::DeploymentError;
use crate::containers::{Base, pinned};
use crate::host::ownership::{Component, NAMESPACE, ServiceRole, WorkloadLabel, labelled, network_alias};
use crate::operator::{Claimed, Context};
use crate::state::grants::{self, Backends, ServedObject};
use crate::state::record::{self, Cluster, InstanceRecord, ListeningPort, Location, MemberRecord, Record};
use crate::state::release::Replica;
use crate::state::volumes::{MountPoint, StoredVolume, VolumeKey, VolumeSource};
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod access;
pub(crate) mod credentials;
pub(crate) mod external;
pub(crate) mod hosted;
pub(crate) mod hosts;
pub(crate) mod members;
pub(crate) mod object_storage;
pub(crate) mod poolers;
pub(crate) mod postgres;
pub(crate) mod removal;
pub(crate) mod traefik;
pub(crate) mod valkey;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Settled {
    locked: BTreeSet<String> = BTreeSet::new(),
    pub(crate) refused: BTreeMap<String, DeploymentError> = BTreeMap::new(),
    pub(crate) failures: Vec<DeploymentError> = Vec::new(),
}

#[derive(Clone, Copy)]
pub(crate) struct ServiceTarget<'target> {
    pub(crate) docker: &'target ProjectClient,
    pub(crate) stored: MemberRecord<'target>,
}

impl<'target> ServiceTarget<'target> {
    pub(crate) fn container(self) -> String { self.docker.project.container_name(self.stored.name) }
    pub(crate) fn volume(self) -> String { self.stored.member.volume.as_ref().map_or_else(|| self.container(), |source| source.volume.clone()) }

    pub(crate) fn service(self, host: &ServiceHost<'_>) -> Result<ServiceInstance<'target>, DeploymentError> {
        let (Self { docker, stored }, ServiceHost { storage, fronts, recorded, budgets, installation, tls, archiving, membership, .. }) = (self, *host);
        let (InstanceRecord { name, instance }, ownership) = (*stored, stored.ownership()?);
        let served = ownership.engine;
        let usual = || if stored.machine.is_some() { served.memory(ownership.category) } else { served.fixed_memory(ownership.category) };
        let memory = budgets.map_or_else(|| instance.memory.or_else(usual), |budgets| budgets.get(&instance.address(name)).copied());
        let (image, shared, certificate) = (|| pinned(served.image()), docker.project.network().name, tls.map(|(certificate, _)| *certificate));
        let volume = (storage == docker::Storage::Durable).then(|| self.container());
        let (container, networks, postgres) = match served {
            ServiceEngine::Postgres => {
                let recorded = || instance.cluster.as_ref().map(|cluster| &cluster.installation);
                let installation = installation.or_else(recorded).ok_or_else(|| stored.missing("extensions its data volume was made with"))?;
                let configuration = postgres::configuration(installation, &instance.startup, memory, storage).map_err(postgres::invalid(name))?;
                let (former_administrator, tls) = (postgres::former_administrator(instance), tls.cloned().map(server_tls));
                let configuration = docker::Configuration { former_administrator, tls, archiving: archiving.cloned(), membership: membership.cloned(), ..configuration };
                (self.postgres()?.spec(&configuration)?, nev![shared], Some((configuration, installation.clone())))
            }
            ServiceEngine::KeyValue(_) => (valkey::container(self, image(), memory, volume, certificate)?, nev![shared], None),
            ServiceEngine::ObjectStorage(engine) => (object_storage::container(self, engine, image(), memory, volume)?, nev![self.container()], None),
            ServiceEngine::Traefik => {
                let networks = NEVec::from((shared, fronts.iter().map(|front| docker.project.container_name(front.name)).collect()));
                (traefik::container(self, image(), fronts, recorded, certificate)?, networks, None)
            }
            ServiceEngine::Zitadel => return Err(unserved(instance.address(name), served, ownership.category).into()),
        };
        served.port().map(|port| stored.port(port)).transpose()?;
        let container = host.container(docker, (name, Some((served, stored))), networks, container)?;
        let server = Installing { name: name.clone(), machine: stored.machine.cloned(), postgres, has_certificate: certificate.is_some() };
        Ok(ServiceInstance { stored, container, server })
    }

    pub(crate) async fn settle(self, requests: &[ShareRequest<'_>], state: &Snapshot, leaving: BTreeSet<&str>, tasks: &[Task<Backends>]) -> Result<Settled, DeploymentError> {
        match self.stored.ownership()?.engine {
            ServiceEngine::KeyValue(_) => valkey::settle(self, requests, state, leaving, tasks).await,
            ServiceEngine::ObjectStorage(_) => object_storage::settle(self, requests, state, leaving, tasks).await,
            ServiceEngine::Postgres | ServiceEngine::Traefik | ServiceEngine::Zitadel => Ok(Settled::default()),
        }
    }

    pub(crate) async fn grant(self, source: &Instance, inputs: &SchemaInputs, exchange: &MessageExchange) -> Result<PoolerLimits, DeploymentError> {
        let requests = source.shares.iter().map(|share| ShareRequest::new(share, inputs, true)).collect::<Vec<_>>();
        DeploymentError::all(requests.iter().filter_map(ShareRequest::refusal).cloned())?;
        let state = Snapshot::default();
        if self.stored.ownership()?.engine == ServiceEngine::Postgres {
            let (server, request) = (self.postgres()?, ServerRequest::new(*self.stored, &state, exchange, requests.iter().filter_map(|request| request.database(&state))));
            request.copy(&server).await?;
            return request.limits(&server, async |limits| Ok(limits.pooler(|_| true))).await;
        }
        let Settled { refused, failures, .. } = self.settle(&requests, &state, BTreeSet::new(), &[]).await?;
        DeploymentError::all(refused.into_values().chain(failures)).map(|()| PoolerLimits::default())
    }

    pub(crate) async fn unrecorded(self) -> Result<BTreeSet<String>, DeploymentError> {
        let ownership = self.stored.instance.ownership.as_deref();
        let known = ownership.into_iter().flat_map(|held| held.shares.keys()).map(String::as_str).collect();
        match self.stored.instance.engine() {
            Some(ServiceEngine::Postgres) => Ok(self.postgres()?.other_databases(&known).await?),
            Some(ServiceEngine::ObjectStorage(_)) => {
                let buckets = object_storage::connected(self, async |server| Ok(server.storage().bucket_names().await?)).await?;
                Ok(buckets.into_iter().filter(|bucket| !known.contains(bucket.as_str())).collect())
            }
            Some(ServiceEngine::KeyValue(_)) => valkey::connected(self, async |server| Ok(server.other_prefixes(&known, 8).await?)).await,
            Some(ServiceEngine::Traefik | ServiceEngine::Zitadel) | None => Err(DeploymentError::refused(self.stored.name, "no question lists what this server holds")),
        }
    }

    fn lent<'held>(self, state: &'held Snapshot, tasks: &'held [Task<Backends>]) -> impl Iterator<Item = (&'held ServedObject, &'held grants::Credential, Option<Access>)> {
        let lasting = state.lent_logins(self.stored.name).filter_map(|(object, lease, login)| Some((object, login.credential.as_ref()?, Some(lease.terms.access))));
        let ending = tasks.iter().filter(|task| matches!(task.effect, Effect::End)).filter_map(|task| Some((task.server.as_ref()?, task.credential.as_ref()?, None)));
        lasting.chain(ending)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ServiceHost<'host> {
    pub(crate) gateway: Gateway,
    pub(crate) storage: docker::Storage = docker::Storage::Durable,
    pub(crate) session: Option<&'host Owner> = None,
    pub(crate) fronts: &'host [Front<'host>] = &[],
    pub(crate) recorded: &'host [(&'host str, &'host Routes)] = &[],
    pub(crate) addresses: &'host [IpAddr] = &[],
    pub(crate) peers: &'host [SharedNetwork] = &[],
    pub(crate) unencrypted: &'host BTreeSet<IpAddr> = const { &BTreeSet::new() },
    pub(crate) budgets: Option<&'host BTreeMap<Address, Size>> = None,
    pub(crate) installation: Option<&'host Installation> = None,
    pub(crate) tls: Option<&'host (&'host Certificate, BTreeSet<IpNet>)> = None,
    pub(crate) archiving: Option<&'host Archiving> = None,
    pub(crate) membership: Option<&'host Membership> = None,
}

impl ServiceHost<'_> {
    fn container(
        &self,
        docker: &ProjectClient,
        (instance, server): (&Name, Option<(ServiceEngine, MemberRecord<'_>)>),
        networks: NEVec<String>,
        container: ContainerSpec,
    ) -> Result<ContainerSpec, DeploymentError> {
        let (Self { gateway, storage, session, addresses, peers, unencrypted, .. }, project) = (*self, &docker.project);
        let volume = server.and_then(|(_, held)| held.member.volume.as_ref());
        let body = container.body.0;
        let host = body.host_config.unwrap_or_default();
        let role = if server.is_some() { ServiceRole::Server } else { ServiceRole::Pooler };
        let is_abandoned = storage == docker::Storage::Memory || storage == docker::Storage::Unsynced && role == ServiceRole::Pooler;
        let mounted = |mount: Mount| match volume {
            Some(VolumeSource { volume, subpath, .. }) if mount.typ == Some(MountType::VOLUME) => {
                let options = MountVolumeOptions { subpath: subpath.clone(), ..mount.volume_options.unwrap_or_default() };
                Mount { source: Some(volume.clone()), volume_options: Some(options), ..mount }
            }
            _ => mount,
        };
        let fronts = server.iter().flat_map(|(_, held)| held.member.fronts.values()).collect::<BTreeSet<_>>();
        let bindings = requested(Some(&host)).filter(|binding| binding.port.is_some()).flat_map(|binding| {
            let reached = addresses.iter().filter(|_| binding.port.is_none_or(|port| !fronts.contains(&port)));
            iter::once(binding).chain(reached.map(move |&address| PublishedPort { address: Some(address), ..binding })).collect_vec()
        });
        let tls = server.and_then(|(engine, held)| engine.tls_port().and_then(|port| Some((port, *held.member.ports.get(&port)?))));
        let encrypted = tls.into_iter().cartesian_product(unencrypted).map(|((port, number), &address)| PublishedPort::tcp(port, address, Some(number)));
        let port_bindings = publish(bindings.chain(encrypted).sorted_unstable().dedup());
        let mounts = host.mounts.map(|mounts| mounts.into_iter().map(mounted).collect());
        let (auto_remove, restart_policy) = match (session, storage) {
            (Some(_), _) | (None, docker::Storage::Memory) => (Some(true), None),
            (None, docker::Storage::Unsynced) => (None, Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() })),
            (None, docker::Storage::Durable) => (host.auto_remove, host.restart_policy),
        };
        let body = ContainerCreateBody {
            labels: Some(server.map(|(engine, _)| (NAMESPACE.key(WorkloadLabel::ServiceEngine), engine.to_string())).into_iter().collect()),
            stop_timeout: is_abandoned.then_some(1).or(body.stop_timeout).or_else(|| i64::try_from(Stop::GRACE.as_secs()).ok()),
            host_config: Some(HostConfig { mounts, port_bindings: (!port_bindings.is_empty()).then_some(port_bindings), auto_remove, restart_policy, ..host }),
            ..body
        };
        let base = Base {
            component: Component::Service { instance: instance.clone(), role },
            gateway,
            networks,
            alias: Some(network_alias(project, &container.identity)),
            shared: peers.to_vec(),
            logs: Logs::default(),
            memory: server.and_then(|(_, held)| held.instance.memory),
            cpus: server.and_then(|(_, held)| held.instance.cpus),
        };
        let existing_volumes = volume.into_iter().map(|source| source.volume.clone()).collect();
        base.finish(project, ContainerSpec { owner: session.or(project.owner.as_ref()).cloned(), body: body.into(), existing_volumes, ..container })
    }
}

pub(crate) struct Installing {
    name: Name,
    machine: Option<Id<{ Kind::Machine }>>,
    postgres: Option<(docker::Configuration, Installation)>,
    has_certificate: bool,
}

impl Installing {
    pub(crate) async fn record(self, docker: &ProjectClient, claim: &Claim, replicating: Option<&Claim>) -> Result<(), DeploymentError> {
        let Self { name, machine: on, postgres, has_certificate } = self;
        let (state, unit, machine) = (claim.state(), docker.project.container_name(&name), on.as_ref().map(Id::name));
        let stored = state.services.member(&name, machine)?;
        let reloading = postgres.map(async |(configuration, installation)| {
            ServiceTarget { docker, stored }.postgres()?.reload(&configuration).await?;
            let system = match stored.instance.system() {
                Some(system) => system,
                None => docker::identity(docker, &unit, "postgres").await?.system,
            };
            Ok::<_, DeploymentError>(Cluster { installation, system: Some(system) })
        });
        let cluster = OptionFuture::from(reloading).await.transpose()?;
        let system = cluster.as_ref().and_then(|cluster| cluster.system);
        let recording = claim.update(|next| {
            let Some(held) = next.services.instances.get_mut(&name) else { return };
            held.cluster = cluster.or_else(|| held.cluster.take());
            held.members.get_mut(&Location::from(on.as_ref())).into_iter().for_each(|member| member.has_certificate = has_certificate);
        });
        recording.await?;
        let updated = claim.state();
        let current = updated.services.member(&name, machine)?;
        let beginning = replicating.zip(on.as_ref()).zip(system).filter(|_| updated.replication(&name).is_none()).map(async |((replicating, on), system)| {
            let member = docker::sample::<replication::Member>(docker, &unit).await?;
            let writing = (member.is_writer() && member.position.system == system).then(|| replicating.begin_replication(current.instance.address(&name), on, member.position));
            Ok::<_, DeploymentError>(OptionFuture::from(writing).await.transpose()?)
        });
        OptionFuture::from(beginning).await.transpose()?;
        let saving = current.instance.keeps_data().then(|| access::keep(docker, &updated, current));
        OptionFuture::from(saving).await.transpose().map(drop)
    }
}

pub(crate) struct ServiceInstance<'record> {
    stored: MemberRecord<'record>,
    pub(crate) container: ContainerSpec,
    server: Installing,
}

impl ServiceInstance<'_> {
    fn address(&self) -> Address { self.stored.address() }

    fn mounted(&self) -> Vec<(VolumeKey, StoredVolume)> {
        let MemberRecord { stored, machine, member } = self.stored;
        let replica = Replica { owner: self.address(), target: machine.cloned().map(ComputeTarget::Machine), number: None };
        let keeps_volumes = member.volume.is_none() && stored.instance.keeps_data();
        let mounts = self.container.body.host_config.iter().filter(|_| keeps_volumes).flat_map(|host| host.mounts.iter().flatten());
        let mounts = mounts.filter(|mount| mount.typ == Some(MountType::VOLUME)).filter_map(|mount| Some((mount.target.clone()?, mount.source.clone()?)));
        mounts.map(|(path, volume)| (MountPoint { replica: replica.clone(), path }.into(), StoredVolume::in_docker(volume, None))).collect()
    }

    async fn pending_restart(&self, docker: &ProjectClient, observed: &Observation) -> Result<Option<String>, DeploymentError> {
        let Some((configuration, _)) = &self.server.postgres else { return Ok(None) };
        let server = ServiceTarget { docker, stored: self.stored }.postgres()?;
        Ok(server.needs_restart(&self.container, configuration, observed).await?)
    }
}

#[derive(Clone, Copy, derive_more::Deref)]
pub(crate) struct Administration<'server> {
    #[deref]
    server: zirbana_postgres::Server<'server>,
    pub(crate) hosted: Option<&'server HostedClient<'server>>,
}

#[derive(Clone, Copy, derive_more::From, strum::EnumTryAs)]
pub(crate) enum RecordSource<'run> {
    Claim(&'run Claim),
    Plan(&'run Snapshot),
}

impl<'run> RecordSource<'run> {
    pub(crate) fn state(self) -> Either<Arc<Snapshot>, &'run Snapshot> {
        match self {
            Self::Claim(claim) => Either::Left(claim.state()),
            Self::Plan(state) => Either::Right(state),
        }
    }

    async fn read(self) -> Result<Either<Arc<Snapshot>, &'run Snapshot>, DeploymentError> {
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
        let state = self.run.bounded(async || records.read().await).await?;
        let runtime = state.services.address(instance).child(Segment::Runtime);
        match self.to_operator().filter(|_| state.hosted_server(&runtime).is_some()) {
            Some(operator) => {
                let hosted = self.run.bounded(async || operator.hosted_client(&state, &runtime).await).await?;
                Box::pin(hosted.administer(None, work)).await
            }
            None => self.reach(records, &state, instance, async |target| work(target.administration()?).await).await,
        }
    }

    pub(crate) async fn serve<T>(&self, records: RecordSource<'_>, instance: &Name, work: impl AsyncFnOnce(ServiceTarget<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let state = self.run.bounded(async || records.read().await).await?;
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
        let Some(former) = served.and_then(|served| state.former_server(&server, served.hosted.as_ref()?)) else { return Ok(()) };
        self.administer_former(state, &server.child(Segment::Runtime), Some(former), async |server| self.context().end_client(&server, task).await).await.map(drop)
    }
}

// --- [ENGINES]

pub(crate) fn readiness(engine: ServiceEngine) -> BTreeMap<NonZero<u16>, Probe> {
    let (port, asked) = match engine {
        ServiceEngine::Postgres => (PORT, docker::readiness(PORT, ADMINISTRATOR)),
        ServiceEngine::KeyValue(engine) => (zirbana_valkey::PORT, engine.ready()),
        ServiceEngine::ObjectStorage(engine) => (zirbana_object_storage::PORT, engine.healthcheck(zirbana_object_storage::PORT)),
        ServiceEngine::Traefik => (STARTUP.administration, STARTUP.healthcheck()),
        ServiceEngine::Zitadel => return BTreeMap::new(),
    };
    BTreeMap::from([(port, Probe::Exec(asked))])
}

pub(crate) fn unserved(instance: Address, engine: ServiceEngine, category: ServiceKind) -> Refusal {
    Site::from(instance).refuse(format!("needs {engine} to supply {category}, which no deployment can run. Use a provider of your own, and give the app its values as `settings`"))
}

pub(crate) fn bucket_spec(BucketPolicy { public, expire, lock, origins }: &BucketPolicy) -> BucketSpec {
    let versions = if *lock { Versions::Locked } else { Versions::Unchanged };
    BucketSpec { public: *public, versions, expiration_days: expire.map(|days| days.0), origins: origins.iter().map(ToString::to_string).collect(), ..BucketSpec::default() }
}

pub(crate) fn within<'owner>(session: Option<&'owner Owner>, server: Option<&containers::Container>) -> Option<&'owner Owner> {
    session.filter(|_| server.is_none_or(|held| labelled(held.labels(), Label::Session).is_some()))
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
        Some(ServiceEngine::Postgres) => Either::Left(postgres::recorded_names(record)),
        _ => Either::Right(record.shares().map(|(share, _)| share).chain(record.logins.keys().map(String::as_str))),
    };
    recorded.filter(|name| !current.contains(*name) && !record.is_revoked(name)).map(str::to_owned).collect()
}

pub(crate) fn issued(mut record: Record, sources: &[Instance]) -> Result<Record, DeploymentError> {
    DeploymentError::all(record.place(sources).into_iter().map(|(owner, refusal)| refusal.at(owner)))?;
    sources.iter().for_each(|source| record.instances.entry(source.name().clone().into()).or_default().declare(source, Location::Local, &source.shares));
    Ok(record)
}

pub(crate) fn drafted(docker: &ProjectClient, source: &Instance) -> Result<ContainerSpec, DeploymentError> {
    let ports = source.hosting.port().into_iter().map(|port| ((source.name().clone(), ListeningPort::Server(port)), port)).collect();
    let mut record = issued(Record::default(), core::slice::from_ref(source))?;
    record.record_ports(None, ports);
    let target = ServiceTarget { docker, stored: record.member(source.name(), None)? };
    target.service(&ServiceHost { gateway: Gateway::Native, .. }).map(|service| service.container)
}

pub(crate) fn own_proxy(server: &Name) -> Result<Name, DeploymentError> { Ok(format!("{server}-proxy").parse()?) }

impl record::Instance {
    fn declare<'share>(&mut self, source: &Instance, location: Location, shares: impl IntoIterator<Item = &'share Share>) {
        self.members.entry(location).or_default();
        (self.memory, self.cpus) = (source.memory, source.cpus);
        self.startup.clone_from(&source.settings);
        self.issue_shares(shares);
        self.initialize(source.hosting);
    }

    fn issue_shares<'share>(&mut self, shares: impl IntoIterator<Item = &'share Share>) {
        for share in shares {
            let name = &share.native_name;
            let generated = [share.kind.try_as_database_ref().map(|_| EngineRole::Reader), share.structure().map(|_| EngineRole::Migrator)];
            let generated = generated.into_iter().flatten().map(|role| engine_role(name, role)).chain(roles(share));
            self.issue(name, share.object(), iter::once(name.clone()).chain(generated));
        }
    }
}
