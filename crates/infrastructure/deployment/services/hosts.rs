use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, Mount};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use zirbana::container::{Container, Lifetime};
use zirbana::declaration::Listed;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana::resource::postgres::Structure;
use zirbana_docker::containers::succession::Order;
use zirbana_docker::containers::{self, published_ports};
use zirbana_docker::expiry::{self, Deadlines};
use zirbana_docker::ports::{lasting, reserve};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Applied, Desired};
use zirbana_docker::{ContainerSpec, Daemon, DockerError, Label, Owner, ProjectClient, Resource};
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::dependencies::Dependencies;
use zirbana_placement::services::{Instance, Share};
use zirbana_postgres::installation::Installation;
use zirbana_postgres::pgbackrest::Archiving;
use zirbana_postgres::pgbouncer::PoolerLimits;
use zirbana_postgres::replication::Membership;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_registry::PinnedImage;

use super::access::Access;
use super::containers::{ServiceHost, ServiceInstance, check_names, within};
use super::operations::{OperationPart, Operations, assigned, part, unmounted};
use super::postgres::DatabaseRequest;
use super::postgres::schemas::{SchemaInput, SchemaInputs};
use super::traefik::{Overwrites, STARTUP};
use super::{Administration, RecordSource, ServiceTarget, Terms, access, postgres, unserved};
use crate::DeploymentError;
use crate::containers::{Program, volumes};
use crate::definition::values::{Inputs, Unstarted};
use crate::errors::both;
use crate::host::each;
use crate::host::ownership::{Component, home_identity, labelled, network_alias};
use crate::host::paths::{self, EngineHome};
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Context};
use crate::state::checkouts::Records;
use crate::state::record::{self, Cluster, Engine, ListeningPort, Location, Member, Record, assign_ports};
use crate::state::release::Replica;
use crate::state::volumes::{VolumeSource, Volumes, stamp};
use crate::state::work::Infrastructure;
use crate::state::work::registration::Registration;
use crate::state::work::servers::Server;
use crate::state::work::workloads::{self, Containers};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

type Ports = BTreeMap<(Name, ListeningPort), NonZero<u16>>;

type Refusals = Vec<(Address, DeploymentError)>;

pub(crate) type Joined<'held> = (Connectivity<'held>, &'held Id<{ Kind::Machine }>);

// --- [REQUESTS]

pub(crate) struct ShareRequest<'run> {
    pub(super) share: &'run Share,
    pub(super) is_selected: bool,
    schema: Result<Option<SchemaInput>, DeploymentError>,
}

impl<'run> ShareRequest<'run> {
    pub(crate) fn new(share: &'run Share, schemas: &SchemaInputs, is_selected: bool) -> Self {
        let captured = |requested: &Structure| {
            let matching = schemas.get(&share.owner).filter(|input| input.captured().is_none_or(|captured| captured.source == *requested));
            matching.cloned().ok_or_else(|| std::io::Error::other(format!("no matching captured schema for {}", share.owner)).into())
        };
        Self { share, is_selected, schema: share.structure().filter(|_| is_selected).map(captured).transpose() }
    }

    pub(super) fn refusal(&self) -> Option<&DeploymentError> { self.schema.as_ref().err() }

    pub(super) fn database<'request>(&'request self, state: &'request Snapshot) -> Option<DatabaseRequest<'request>> {
        let schema = self.schema.as_ref();
        Some(DatabaseRequest { is_selected: self.is_selected && schema.is_ok(), schema: schema.ok().and_then(Option::as_ref), ..DatabaseRequest::new(self.share, state)? })
    }
}

pub(crate) struct ServiceRequest<'run> {
    pub(crate) source: &'run Instance,
    pub(super) shares: Vec<ShareRequest<'run>>,
    server: Result<(Engine, Option<Installation>), DeploymentError>,
}

impl<'run> ServiceRequest<'run> {
    pub(crate) fn new(source: &'run Instance, schemas: &SchemaInputs, includes: impl Fn(&Address) -> bool) -> Self {
        let engine = Engine::of(source.hosting).ok_or_else(|| DeploymentError::from(unserved(source, source.hosting)));
        let server = engine.and_then(|engine| Ok((engine, source.postgres_installation().map_err(postgres::invalid(source.name()))?)));
        Self { source, shares: source.shares.iter().map(|share| ShareRequest::new(share, schemas, includes(&share.owner))).collect(), server }
    }

    pub(crate) fn server(&self) -> Result<&(Engine, Option<Installation>), DeploymentError> { self.server.as_ref().map_err(Clone::clone) }

    pub(crate) fn refusals(&self) -> impl Iterator<Item = (Address, DeploymentError)> {
        let shares = self.shares.iter().filter_map(|request| Some((request.share.owner.clone(), request.refusal()?.clone())));
        shares.chain(self.server().err().map(|refusal| (self.source.address(), refusal)))
    }

    pub(super) fn is_proxy(&self) -> bool { self.source.hosting == ServiceEngine::Traefik }
}

struct VolumeContents {
    is_empty: bool,
    volume: Option<VolumeSource>,
    recovered: Option<Access>,
}

// --- [HOSTS]

pub(crate) trait Site: Sized {
    fn includes(&self, _: &Address) -> bool { true }

    fn joined<'held>(&'held self, _: &'held Snapshot) -> Option<Joined<'held>> { None }

    async fn admit(&self) -> Result<(), DeploymentError> { Ok(()) }

    async fn open_poolers(&self, services: &Claimed<'_, Services<'_, Self>>, source: &Instance, server: &Administration<'_>, limits: PoolerLimits) -> Result<(), DeploymentError> {
        services.open_pooler(source.name(), server, limits).await
    }
}

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every site")]
pub(crate) struct Services<'run, S> {
    pub(crate) site: S,
    pub(crate) context: &'run Context<'run>,
    pub(crate) docker: &'run ProjectClient,
    pub(crate) daemon: &'run Daemon,
    pub(crate) machine: Option<&'run Id<{ Kind::Machine }>> = None,
    pub(crate) requests: Vec<ServiceRequest<'run>>,
    pub(crate) containers: &'run [Container],
    pub(crate) images: Option<&'run HashMap<Reference, PinnedImage>> = None,
    pub(crate) memory: Option<&'run BTreeMap<Address, Size>> = None,
    pub(crate) archiving: Option<&'run BTreeMap<Name, Archiving>> = None,
    pub(crate) membership: Option<Membership> = None,
    pub(crate) fronted: BTreeSet<Address> = BTreeSet::new(),
    pub(crate) session: Option<&'run Owner> = None,
    pub(crate) kept: &'run BTreeSet<String> = const { &BTreeSet::new() },
    pub(crate) keeps_undeclared: bool = false,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<S> Services<'_, S> {
    pub(super) fn on(&self) -> Option<&Name> { self.machine.map(Id::name) }

    fn is_requested(&self, name: &Name) -> bool { self.requests.iter().any(|request| request.source.name() == name) }

    async fn pin(&self, image: &Reference) -> Result<PinnedImage, DeploymentError> {
        match self.images {
            Some(images) => images.get(image).cloned().ok_or_else(|| DockerError::Missing { subject: image.whole() }.into()),
            None => Ok(self.docker.resolve(image, &self.daemon.platform).await?),
        }
    }

    // --- [PORTS]

    fn ports(&self, request: &ServiceRequest<'_>, joined: Option<&Joined<'_>>) -> impl Iterator<Item = (Name, ListeningPort)> {
        let Instance { name, hosting, .. } = request.source;
        let encrypted = hosting.tls_port().filter(|_| joined.is_some_and(|(network, on)| network.server_tls(&request.source.address(), on).is_some()));
        let fronts = self.fronted.iter().filter(move |_| request.is_proxy()).cloned().map(ListeningPort::Front);
        let pooler = (self.machine.is_none() && *hosting == ServiceEngine::Postgres).then_some(ListeningPort::Pooler);
        hosting.ports().iter().copied().chain(encrypted).map(ListeningPort::Server).chain(fronts).chain(pooler).map(move |listening| (name.clone(), listening))
    }

    async fn assign(&self, recorded: &Ports, wanted: BTreeSet<(Name, ListeningPort)>, observed: &Observation, refused: &BTreeSet<NonZero<u16>>) -> Result<Ports, DeploymentError> {
        let published = published_ports(&observed.containers);
        match self.docker.host().machine.client() {
            Some(connection) => assigned(connection, recorded, wanted, &published, refused).await,
            None => {
                let (Records { ports: elsewhere, .. }, _) = Records::read(self.context.home()).await?;
                Ok(assign_ports(recorded, wanted, &published, refused, lasting(&elsewhere), async |port| reserve([port])).await?.0)
            }
        }
    }

    // --- [RECORDS]

    async fn read_volume(&self, request: &ServiceRequest<'_>, Snapshot { services, volumes, .. }: &Snapshot, observed: &Observation, recovers: bool) -> Result<VolumeContents, DeploymentError> {
        let ((engine, _), source, project) = (request.server()?, request.source, &self.docker.project);
        let (instance, former, owner) = (source.name(), zirbana_placement::catalog::instance(source.category), source.address());
        let (unit, displaced) = (project.container_name(instance), project.container_name(&former));
        let named = source.volume.as_ref().map(|id| volumes::source(project, volumes, id));
        let volume = named.as_ref().map(|source| source.volume.as_str()).or_else(|| interface(source.category).keeps_data.then_some(unit.as_str()));
        let exists = |name: &str| observed.volume(name).is_some();
        let is_displaced = volume.is_some() && former != *instance && !self.is_requested(&former) && !services.instances.contains_key(&former) && exists(&displaced);
        let displaced = is_displaced.then(|| format!("existing state or volume `{displaced}` may hold data for `{instance}`. Move that data explicitly before creating a new instance"));
        let lost = volumes.mounted_by(&owner).filter(|(_, volume)| volume.machine() == self.on()).filter_map(|(_, volume)| volume.lost(observed));
        DeploymentError::retained(displaced.into_iter().chain(lost).chain(services.storage_conflict(volumes, source)))?;

        let recovers_secrets = recovers && services.instances.get(instance).is_none_or(|held| !held.is_initialized(engine));
        let filled = match &named {
            Some(VolumeSource { volume, subpath, .. }) if recovers_secrets => self.docker.volume_has_entries(volume, subpath.as_deref()).await?.then_some(volume.as_str()),
            _ => volume.filter(|name| exists(name)),
        };
        let recovering = filled.filter(|_| recovers_secrets).map(async |name| {
            let volume = named.clone().unwrap_or_else(|| VolumeSource::whole(name.to_owned()));
            access::recover(self.docker, source, &self.context.renames(), &volume, observed).await
        });
        let recovered = OptionFuture::from(recovering).await.transpose()?.flatten();
        let known = recovered.as_ref().map(|access| &access.instance).or_else(|| services.instances.get(instance));
        known.unwrap_or(&record::Instance::default()).require_secret(engine, filled.filter(|_| recovers))?;
        Ok(VolumeContents { is_empty: filled.is_none(), volume: named, recovered })
    }

    fn draw(&self, requests: &[(&ServiceRequest<'_>, VolumeContents)], assigned: &Ports, record: &mut Record) -> Refusals {
        let (misplaced, location) = (record.place(requests.iter().map(|(request, _)| request.source)), Location::from(self.machine));
        let placed = requests.iter().filter(|(request, _)| misplaced.iter().all(|(owner, _)| *owner != request.source.address()));
        for (ServiceRequest { source, shares, .. }, VolumeContents { is_empty, volume, recovered }) in placed {
            let held = record.instances.entry(source.name().clone().into()).or_default();
            recovered.iter().cloned().for_each(|access| access.restore(held, location.clone()));
            if let Some(Engine::Postgres(cluster @ None)) = held.ownership.as_deref_mut().map(|held| &mut held.engine).filter(|_| *is_empty) {
                *cluster = Some(Cluster::default());
            }
            let is_moved = |member: &Member| volume.as_ref().zip(member.volume.as_ref()).is_some_and(|(volume, former)| former.volume == volume.volume);
            held.members.retain(|other, member| *other == location || !is_moved(member));
            let member = held.members.entry(location.clone()).or_default();
            member.volume.clone_from(volume);
            member.fronts.retain(|process, _| self.fronted.contains(process));
            held.declare(source, location.clone(), shares.iter().map(|request| request.share));
            record.record_ports(self.machine, assigned.iter().filter(|((server, _), _)| server == source.name()).map(|(slot, port)| (slot.clone(), *port)).collect());
        }
        misplaced
    }
}

impl<S: Site> Services<'_, S> {
    async fn record(&self, records: RecordSource<'_>, observed: &Observation, taken: &BTreeSet<NonZero<u16>>, is_chosen: impl Fn(&Address) -> bool) -> Result<(Snapshot, Refusals), DeploymentError> {
        let current = records.state();
        let reading = stream::iter(&self.requests).map(async |request| {
            let contents = self.read_volume(request, &current, observed, records.claim().is_some()).await;
            (request.source.address(), contents.map(|contents| (request, contents)))
        });
        let (read, unread) = attributed(reading.buffered(self.docker.concurrency.get()).collect::<Vec<_>>().await);
        let is_open = |owner: Address| is_chosen(&owner) && records.claim().is_none_or(|claim| claim.writes(&owner));
        let (open, others): (Vec<_>, Vec<_>) = read.into_iter().partition(|(request, _)| is_open(request.source.address()));

        let joined = self.site.joined(&current);
        let wanted = open.iter().flat_map(|(request, _)| self.ports(request, joined.as_ref())).collect();
        let former = current.services.ports(self.on());
        let reserved = self.requests.iter().filter(|request| request.is_proxy()).map(|_| STARTUP.administration.port).chain(taken.iter().copied()).collect();
        let assigned = self.assign(&former, wanted, observed, &reserved).await?;
        let moved = assigned.iter().filter_map(|(slot, port)| Some((slot, former.get(slot).filter(|former| *former != port)?, port)));
        moved.for_each(|((server, listening), former, port)| tracing::warn!(%server, %listening, former, port, "another program holds the port of this server, so it has a new one"));

        let drawing = |state: &mut Snapshot| self.draw(&open, &assigned, &mut state.services);
        let (mut state, misplaced) = match records {
            RecordSource::Claim(claim) => {
                let misplaced = claim.update(drawing).await?;
                self.site.admit().await?;
                (Snapshot::clone(&claim.state()), misplaced)
            }
            RecordSource::Plan(state) => {
                let mut state = state.clone();
                let misplaced = drawing(&mut state);
                (state, misplaced)
            }
        };
        let beside = self.draw(&others, &assigned, &mut state.services);
        Ok((state, unread.into_iter().chain(misplaced).chain(beside).collect()))
    }

    // --- [CHANGES]

    pub(crate) async fn operations(
        &self,
        records: RecordSource<'_>,
        observed: &Observation,
        taken: &BTreeSet<NonZero<u16>>,
        is_chosen: impl Fn(&Address) -> bool,
    ) -> Result<Operations, DeploymentError> {
        check_names(&self.docker.project, self.containers, self.requests.iter().map(|request| request.source))?;
        let (state, refused) = self.record(records, observed, taken, is_chosen).await?;
        let plan = HostPlan::new(self, records, observed, &state);

        let fronts = state.services.fronts(self.on(), Overwrites::Refused, |name| self.is_requested(name));
        let unencrypted = plan.joined.as_ref().map_or_default(|(network, on)| network.unencrypted_addresses(on));
        let placed = ServiceHost { gateway: self.daemon.gateway, session: self.session, fronts: &fronts, addresses: &plan.addresses(), unencrypted: &unencrypted, .. };
        let accepted = self.requests.iter().filter(|request| refused.iter().all(|(owner, _)| *owner != request.source.address()));
        let (servers, undescribed) = attributed(accepted.map(|request| (request.source.address(), plan.described(request, &placed))));
        let asking = stream::iter(&servers).map(async |server| (server.address(), server.pending_restart(self.docker, observed).await));
        let (restarting, unanswered) = attributed(asking.buffered(self.docker.concurrency.get()).collect::<Vec<_>>().await);
        let programs = self.containers.iter().map(|container| (container, self.context.values().container(container)));
        let started = programs.filter(|(_, program)| !program.is_deferred() && self.site.includes(program.owner()));
        let started = started.map(|(container, program)| (container, program.resolve(&Unstarted))).collect();
        let desired = Desired { restarting: restarting.into_iter().flatten().collect(), keeps_undeclared: self.keeps_undeclared || self.session.is_some(), .. };
        plan.planned(servers, started, refused.into_iter().chain(undescribed).chain(unanswered).collect(), desired).await
    }
}

// --- [PLANS]

struct HostPlan<'held, S> {
    services: &'held Services<'held, S>,
    records: RecordSource<'held>,
    observed: &'held Observation,
    state: &'held Snapshot,
    joined: Option<Joined<'held>>,
    serving: BTreeSet<String>,
}

impl<'held, S: Site> HostPlan<'held, S> {
    fn new(services: &'held Services<'held, S>, records: RecordSource<'held>, observed: &'held Observation, state: &'held Snapshot) -> Self {
        let serving = services.machine.and_then(|on| state.backends().remove(&on.clone().into())).unwrap_or_default();
        Self { services, records, observed, state, joined: services.site.joined(state), serving }
    }

    fn addresses(&self) -> Vec<IpAddr> { self.joined.as_ref().map_or_else(|| vec![Ipv4Addr::LOCALHOST.into()], |(network, on)| network.addresses(on).into_iter().collect()) }

    // --- [SERVERS]

    fn described(&self, request: &ServiceRequest<'_>, host: &ServiceHost<'_>) -> Result<ServiceInstance<'held>, DeploymentError> {
        let Services { docker, memory: budgets, archiving, membership, .. } = self.services;
        let (name, address, stored) = (request.source.name(), request.source.address(), self.state.services.member(request.source.name(), self.services.on())?);
        let target = ServiceTarget { docker, stored };
        let (_, installation) = request.server()?;
        let installation = installation.clone().map(|requested| {
            let is_filled = stored.member.volume.is_some() || self.observed.volume(&target.container()).is_some();
            if is_filled { requested.preserving(stored.instance.cluster().map(|cluster| &cluster.installation)) } else { Ok(requested) }
        });
        let installation = installation.transpose().map_err(postgres::invalid(name))?;
        let joined = self.joined.as_ref();
        let host = ServiceHost { session: within(host.session, self.observed.container(&target.container())), ..*host };
        target.service(&host, Terms {
            budgets: *budgets,
            engine: installation.map(|installation| Engine::Postgres(Some(Cluster { installation, system: None }))),
            tls: joined.and_then(|(network, on)| network.server_tls(&address, on)),
            peers: joined.map_or_default(|(network, on)| network.peers(request.source, on)),
            archiving: archiving.and_then(|archiving| archiving.get(name)),
            membership: membership.as_ref(),
        })
    }

    // --- [CONTAINERS]

    fn specification(&self, container: &Container, image: &PinnedImage, retained: Vec<Mount>, inputs: &Inputs) -> Result<ContainerSpec, DeploymentError> {
        let (observed, project) = (self.observed, &self.services.docker.project);
        let is_routed = self.joined.as_ref().is_some_and(|(network, _)| network.placement.is_routed(&(&container.id).into()));
        let is_reached = self.joined.as_ref().is_none_or(|(network, on)| is_routed && network.placement.entrances.iter().any(|entrance| entrance != *on));
        let program = Program {
            name: project.container_name(container.id.name()),
            component: Component::Container(container.id.clone()),
            image,
            alias: Some(network_alias(project, container.id.name())),
            volumes: &self.state.volumes,
            retained,
            inputs,
            addresses: self.addresses().into_iter().filter(|_| is_reached).map(|address| (address, None)).collect(),
            is_routed,
            body: ContainerCreateBody::default(),
        };
        let spec = program.spec(project, self.services.daemon.gateway, container)?;
        let former = container.names().skip(1).map(|former| project.container_name(former));
        let replaces = former.max_by_key(|former| observed.container(former).is_some());
        let is_own = |labels| matches!(Component::read(labels), Some(Component::Container(id)) if container.names().any(|name| name == id.name()));
        let mut serving = observed.containers.iter().filter(|held| self.serving.contains(&held.id)).map(|held| held.labels());
        let keeps_predecessor = is_routed || serving.any(|labels| project.owns(labels) && labelled(labels, Label::Session).is_none() && is_own(labels));
        let order = (keeps_predecessor && container.keep_running).then_some(Order::StartFirst);
        Ok(ContainerSpec { replaces, keeps_predecessor, order, ..spec })
    }

    // --- [OPERATIONS]

    async fn planned(
        &self,
        servers: Vec<ServiceInstance<'_>>,
        programs: Vec<(&Container, Result<Inputs, DeploymentError>)>,
        refused: Refusals,
        desired: Desired,
    ) -> Result<Operations, DeploymentError> {
        let Self { services: Services { context, docker, machine, containers, requests, kept, session, .. }, observed, state, serving, .. } = self;
        let (project, claim, now) = (&docker.project, self.records.claim(), Timestamp::now());
        let named = |container: &Container| project.container_name(container.id.name());
        let is_written = |owner: &Address| claim.is_none_or(|claim| claim.writes(owner));
        let owners = requests.iter().map(|request| (request.source.address(), project.container_name(request.source.name())));
        let owners = owners.chain(programs.iter().map(|(container, _)| (Address::from(&container.id), named(container)))).collect_vec();

        // --- [REQUIREMENTS]

        let lifetimes = containers.iter().filter_map(|container| match container.lifetime {
            Lifetime::Expiring { time, renew } => Some((named(container), expiry::Lifetime { time: *time.as_ref(), renews_on_activity: renew })),
            Lifetime::Stable => None,
        });
        let home = context.home();
        let deadlines = Deadlines::read(&docker.host().machine.with_privilege(home.scope().into()), &home.path(paths::Location::Deadlines), observed, lifetimes.collect()).await?;
        let is_current = |container: &Container| !deadlines.has_ended(&named(container));
        let written = programs.into_iter().filter(|(container, _)| is_current(container) && is_written(&(&container.id).into()));
        let groups = written.into_group_map_by(|(container, _)| -> &Reference { container.image.as_ref() });
        let required = each(groups, docker.concurrency, async |(reference, containers)| {
            let pinned = self.services.pin(reference).await;
            let read = containers.into_iter().map(async |(container, inputs)| {
                let replica = Replica { owner: (&container.id).into(), target: machine.cloned().map(ComputeTarget::Machine), number: None };
                let required = async {
                    let (inputs, image) = (inputs?, pinned.clone()?);
                    let keeps_data = !container.run.is_task() && matches!(container.lifetime, Lifetime::Stable);
                    let mounted = state.volumes.mounted_by(&replica.owner).filter(|(point, _)| keeps_data && point.replica == replica);
                    DeploymentError::retained(mounted.filter_map(|(_, volume)| volume.lost(observed)))?;
                    let held = match (container.lifetime, claim) {
                        (Lifetime::Expiring { .. }, _) => None,
                        (Lifetime::Stable, Some(_)) => Some(docker.acquire(&image, None).await?),
                        (Lifetime::Stable, None) => docker.image(image.digest.as_ref(), None).await?,
                    };
                    let paths = held.filter(|_| keeps_data).and_then(|image| image.config?.volumes);
                    let unmounted = paths.into_iter().flatten().filter(|path| container.mounts.keys().all(|mounted| mounted.as_ref() != path)).collect::<Vec<_>>();
                    Ok::<_, DeploymentError>((image, inputs, unmounted))
                };
                let required = required.await;
                (container, replica, required)
            });
            join_all(read).await
        });
        let required = required.await;

        // --- [SPECIFICATIONS]

        let mounted = servers.iter().filter(|server| is_written(&server.address())).flat_map(ServiceInstance::mounted).collect::<Vec<_>>();
        let specify = |volumes: &mut Volumes| {
            mounted.into_iter().for_each(|(key, volume)| _ = volumes.stored.entry(key).or_insert(volume));
            let specified = required.into_iter().flatten().map(|(container, replica, required)| {
                let specified = required.and_then(|(image, inputs, unmounted)| self.specification(container, &image, volumes.mount(project, &replica, unmounted), &inputs));
                specified.map(|spec| (container, deadlines.limit(spec, now))).map_err(|error| (replica.owner, error))
            });
            specified.partition_result()
        };
        let (specified, unspecified): (Vec<_>, Vec<_>) = match claim {
            Some(claim) => claim.update(|next| specify(&mut next.volumes)).await?,
            None => specify(&mut state.volumes.clone()),
        };

        // --- [PLAN]

        let absent = containers.iter().filter(|declared| is_current(declared) && specified.iter().all(|(container, _)| container.id != declared.id));
        let staying = absent.flat_map(Container::names).map(|name| project.container_name(name)).collect::<BTreeSet<_>>();
        let staying = observed.containers.iter().filter(|held| staying.contains(&held.name) || kept.contains(&held.name)).map(|held| held.id.clone());
        let (specs, mut installing): (Vec<_>, BTreeMap<_, _>) = servers.into_iter().map(|server| (nev![server.container], (server.stored.instance.address(server.stored.name), server.server))).unzip();
        let (continuous, mut tasks): (Vec<_>, BTreeMap<_, _>) = specified.into_iter().partition_map(|(container, spec)| {
            if container.run.is_task() {
                let registration = Registration::container(machine.cloned().map(ComputeTarget::from), None, container.timeout, spec);
                Either::Right((Address::from(&container.id), Outputs::confidential::<workloads::Container>(Containers::default(), Some(registration))))
            } else {
                Either::Left(nev![spec])
            }
        });
        let home = match (session, home) {
            (Some(owner), _) => Some(owner.home.clone()),
            (None, home @ EngineHome::User(_)) => Some(home_identity(home)?),
            (None, EngineHome::System) => None,
        };
        let desired = Desired { containers: specs.into_iter().chain(continuous).collect(), serving: staying.chain(serving.iter().cloned()).collect(), ready: serving.clone(), home, ..desired };
        let plan = docker.plan(&desired, observed)?;
        let mut failures = refused.into_iter().chain(unspecified).into_group_map();
        let plan = if failures.is_empty() { plan } else { plan.without_removals() };
        let parts = owners.into_iter().map(|(owner, container)| {
            let part = OperationPart { container, outputs: tasks.remove(&owner).unwrap_or_default(), server: installing.remove(&owner), failures: failures.remove(&owner).unwrap_or_default() };
            (owner, part)
        });
        Ok(Operations { plan, parts: parts.collect() })
    }
}

impl<S: Site> Claimed<'_, Services<'_, S>> {
    async fn chosen(&self, observed: &Observation, taken: &BTreeSet<NonZero<u16>>, is_chosen: impl Fn(&Address) -> bool) -> Result<Operations, DeploymentError> {
        let includes = |owner: &Address| is_chosen(owner) && self.site.includes(owner);
        let Operations { plan, parts } = self.operations(self.claim.into(), observed, taken, includes).await?;
        let plan = match self.machine {
            Some(_) => plan.without_removals(),
            None => plan,
        };
        Ok(Operations { plan, parts }.of(includes)?)
    }

    // --- [EXECUTION]

    pub(crate) async fn serve(&self, observed: &Observation, step: &Step<'_, Infrastructure, DeploymentError>, dependencies: &Dependencies) -> Result<(), DeploymentError> {
        let (state, blocked) = (self.state(), unmounted(step, dependencies));
        let servers = self.requests.iter().map(|request| request.source).filter(|source| self.machine.is_some() && source.hosting == ServiceEngine::Postgres);
        let founding = servers.filter(|source| state.replication(source.name()).is_none()).map(|source| source.address().operation());
        let starting = self.claim.beside(founding, async |replicating| {
            let operations = self.chosen(observed, &BTreeSet::new(), |owner| !blocked.contains(owner)).await?;
            let starting = stream::iter(operations.separated()).map(async |operations| self.start(operations, &blocked, replicating, step).await);
            let started = starting.buffered(self.docker.concurrency.get()).collect::<Vec<_>>().await;
            DeploymentError::collected(started)
        });
        DeploymentError::cleaned(Box::pin(starting).await, stamp(self.claim, self.docker, self.on()).await)
    }

    async fn start(&self, mut operations: Operations, blocked: &BTreeSet<Address>, replicating: &Claim, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (owners, mut taken) = (operations.parts.keys().cloned().collect::<BTreeSet<_>>(), BTreeSet::new());
        let applied = loop {
            let applied = self.docker.apply(operations.plan.clone(), async |_: &[containers::Container]| Ok::<_, DeploymentError>(())).await;
            let occupied = applied.failed.iter().map(|(_, error)| error.find().and_then(DockerError::allocated_port).filter(|port| !taken.contains(port)));
            let occupied = occupied.collect::<Option<BTreeSet<_>>>().unwrap_or_default();
            let state = self.state();
            let holders = state.services.instances.iter().filter(|(_, held)| held.members.values().flat_map(Member::listening).any(|(_, port)| occupied.contains(&port)));
            let holders = holders.map(|(name, held)| held.address(name)).collect::<BTreeSet<_>>();
            if holders.is_empty() {
                break applied;
            }
            taken.extend(occupied);
            let is_drawn = |owner: &Address| !blocked.contains(owner) && (owners.contains(owner) || holders.contains(owner));
            operations = self.chosen(&self.docker.observe().await?, &taken, is_drawn).await?.of(|owner| owners.contains(owner))?;
        };
        let told = operations.parts.values().flat_map(|part| applied.causes(&part.container)).map(|(resource, _)| resource).collect::<BTreeSet<_>>();
        let untold = applied.failed.iter().filter(|(resource, _)| !told.contains(resource)).map(|(_, failure)| failure.clone()).collect::<Vec<_>>();
        let settling = stream::iter(operations.parts).map(async |(owner, OperationPart { container, outputs, server, failures })| {
            let causes = applied.causes(&container).map(|(resource, failure)| failure.clone().during(format!("change {resource}")));
            let failures = failures.into_iter().chain(causes).collect::<Vec<_>>();
            let running = applied.completed.get(&Resource::Container(container.clone())).map(|id| (container, id.clone()));
            let on = self.machine.filter(|_| server.is_some());
            let outputs = on.map_or(outputs, |on| Outputs::of::<Server>(Containers(BTreeMap::from([(ComputeTarget::Machine(on.clone()), running.into_iter().collect())]))));
            let recording = server.filter(|_| failures.is_empty()).map(|server| server.record(self.docker, self.claim, Some(replicating)));
            let recorded = DeploymentError::contained(OptionFuture::from(recording).await.transpose())?;
            step.settle_part(&part(&owner), DeploymentError::all(failures.into_iter().chain(recorded.err())).map(|()| outputs));
            Ok::<_, DeploymentError>(())
        });
        let settled = settling.buffered(self.docker.concurrency.get()).collect::<Vec<_>>().await;
        DeploymentError::all(settled.into_iter().filter_map(Result::err).chain(untold))
    }

    pub(crate) async fn container<E: From<DockerError> + Into<DeploymentError>>(
        &self,
        container: &Container,
        inputs: Inputs,
        step: &Step<'_, Infrastructure, DeploymentError>,
        before_stop: impl AsyncFn(&[containers::Container]) -> Result<(), E>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (state, observed) = (self.state(), self.docker.observe().await?);
        let plan = HostPlan::new(&**self, self.claim.into(), &observed, &state);
        let Operations { plan, mut parts } = plan.planned(Vec::new(), vec![(container, Ok(inputs))], Vec::new(), Desired { keeps_undeclared: true, .. }).await?;
        let OperationPart { outputs, failures, .. } = parts.remove(&Address::from(&container.id)).unwrap_or_default();
        DeploymentError::all(failures)?;
        step.admit().await?;
        let Applied { failed, .. } = self.docker.apply(plan, before_stop).await;
        let applied = DeploymentError::all(failed.into_iter().map(|(_, failure)| failure.into()));
        both(applied, stamp(self.claim, self.docker, self.on()).await).map(|((), ())| outputs)
    }
}

fn attributed<T>(outcomes: impl IntoIterator<Item = (Address, Result<T, DeploymentError>)>) -> (Vec<T>, Refusals) {
    outcomes.into_iter().partition_map(|(owner, outcome)| match outcome {
        Ok(value) => Either::Left(value),
        Err(error) => Either::Right((owner, error)),
    })
}
