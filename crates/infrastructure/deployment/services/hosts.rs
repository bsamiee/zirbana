use core::num::NonZero;
use core::{mem, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use zirbana::app::process::Lifecycle;
use zirbana::container::Container;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_docker::containers::published_ports;
use zirbana_docker::ports::{lasting, reserve};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Applied, Desired, at_once};
use zirbana_docker::{Daemon, DockerError, Label, Owner, ProjectClient, Resource};
use zirbana_placement::catalog::{Generated, ServiceEngine, interface};
use zirbana_placement::dependencies::Dependencies;
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::installation::Installation;
use zirbana_postgres::pgbackrest::Archiving;
use zirbana_postgres::replication::Membership;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_registry::PinnedImage;

use super::containers::{ServiceHost, ServiceInstance, ServiceLifetime, assemble};
use super::operations::{OperationPart, Operations, assigned, part, unmounted};
use super::postgres::DatabaseRequest;
use super::postgres::schemas::{SchemaInput, SchemaInputs};
use super::traefik::{ADMINISTRATION, Front, Overwrites};
use super::{RecordSource, ServiceTarget, Terms, access, postgres, unserved, with_logins};
use crate::containers::{HostContainers, volumes};
use crate::definition::values::{Inputs, Unstarted};
use crate::errors::both;
use crate::host::ownership::{Component, home_identity, labelled};
use crate::host::paths::EngineHome;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Context};
use crate::state::Snapshot;
use crate::state::checkouts::Records;
use crate::state::record::{Cluster, CredentialRequest, Engine, ListeningPort, Member, Record, assign_ports, draw_secrets};
use crate::state::replication::ReplicationClaim;
use crate::state::volumes::{VolumeEntry, VolumeSource, stamp};
use crate::state::work::Infrastructure;
use crate::state::work::servers::Server;
use crate::state::work::workloads::Containers;
use crate::{DeploymentError, FailureClass, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

type Ports = BTreeMap<(Name, ListeningPort), NonZero<u16>>;

type Refusals = Vec<(Address, DeploymentError)>;

// --- [REQUESTS]

pub(super) struct ShareRequest<'run> {
    pub(super) share: &'run Share,
    pub(super) is_selected: bool,
    schema: Option<SchemaInput>,
}

impl<'run> ShareRequest<'run> {
    pub(super) fn new(instance: &Name, share: &'run Share, schemas: &SchemaInputs, is_selected: bool) -> Result<Self, DeploymentError> {
        let structure = if let ShareKind::Database { structure, .. } = &share.kind { structure.as_ref().filter(|_| is_selected) } else { None };
        let captured = |requested| {
            let missing = || std::io::Error::other(format!("no matching captured schema for {} on {instance}", share.owner));
            schemas.get(instance, &share.owner, requested).cloned().ok_or_else(missing)
        };
        Ok(Self { share, is_selected, schema: structure.map(captured).transpose()? })
    }

    pub(super) fn database<'request>(&'request self, state: &'request Snapshot) -> Option<DatabaseRequest<'request>> {
        Some(DatabaseRequest { is_selected: self.is_selected, schema: self.schema.as_ref(), ..DatabaseRequest::new(self.share, state)? })
    }
}

pub(crate) struct ServiceRequest<'run> {
    pub(crate) source: &'run Instance,
    pub(super) shares: Vec<ShareRequest<'run>>,
    secrets: &'static [Generated],
    installation: Option<Installation>,
}

impl<'run> ServiceRequest<'run> {
    pub(crate) fn resolve(instances: &'run [Instance], schemas: &SchemaInputs, includes: impl Fn(&Address) -> bool) -> (Vec<Self>, Refusals) {
        let resolved = instances.iter().map(|source| {
            let shares = source.shares.iter().map(|share| (share.owner.clone(), ShareRequest::new(source.name(), share, schemas, includes(&share.owner))));
            let (shares, refused) = attributed(shares);
            let request = source.hosting.secrets().ok_or_else(|| DeploymentError::from(unserved(source, source.hosting))).and_then(|secrets| {
                let installation = source.postgres_installation().map_err(postgres::invalid(source.name()))?;
                Ok(Self { source, shares, secrets, installation })
            });
            ((source.address(), request), refused)
        });
        let (requests, refused): (Vec<_>, Vec<_>) = resolved.unzip();
        let (requests, unserved) = attributed(requests);
        (requests, refused.into_iter().flatten().chain(unserved).collect())
    }

    pub(super) fn is_proxy(&self) -> bool { self.source.hosting == ServiceEngine::Traefik }
}

// --- [HOSTS]

pub(crate) trait Site {
    fn includes(&self, owner: &Address) -> bool;

    fn connectivity<'held>(&'held self, state: &'held Snapshot) -> Option<Connectivity<'held>>;

    async fn admit(&self) -> Result<(), DeploymentError>;
}

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for every site")]
pub(crate) struct Services<'run, S> {
    pub(crate) site: S,
    pub(crate) context: &'run Context<'run>,
    pub(crate) docker: &'run ProjectClient,
    pub(crate) daemon: &'run Daemon,
    pub(crate) machine: Option<&'run Id<{ Kind::Machine }>> = None,
    pub(crate) requests: Vec<ServiceRequest<'run>>,
    pub(crate) containers: &'run [Container<Lifecycle<NonZero<u16>>>],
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

    fn backends(&self, state: &Snapshot) -> BTreeSet<String> { self.machine.and_then(|on| state.backends().remove(&on.clone().into())).unwrap_or_default() }

    fn host<'held>(
        &'held self,
        observed: &'held Observation,
        declared: &'held [Container<Lifecycle<NonZero<u16>>>],
        network: Option<&'held Connectivity<'held>>,
        backends: &'held BTreeSet<String>,
    ) -> HostContainers<'held> {
        HostContainers { docker: self.docker, daemon: self.daemon, observed, home: self.context.home(), machine: self.machine, declared, network, serving: backends }
    }

    async fn pin(&self, image: &Reference) -> Result<PinnedImage, DeploymentError> {
        match self.images {
            Some(images) => images.get(image).cloned().ok_or_else(|| DockerError::Missing { subject: image.whole() }.into()),
            None => Ok(self.docker.resolve(image, &self.daemon.platform, &*self.context.registry()?).await?),
        }
    }

    // --- [PORTS]

    fn ports(&self, request: &ServiceRequest<'_>, network: Option<&Connectivity<'_>>) -> impl Iterator<Item = (Name, ListeningPort)> {
        let Instance { name, hosting, .. } = request.source;
        let encrypted = hosting.tls_port().filter(|_| network.zip(self.machine).is_some_and(|(network, on)| network.server_tls(&request.source.address(), on).is_some()));
        let fronts = self.fronted.iter().filter(move |_| request.is_proxy()).cloned().map(ListeningPort::Front);
        hosting.ports().iter().copied().chain(encrypted).map(ListeningPort::Server).chain(fronts).map(move |listening| (name.clone(), listening))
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

    async fn draw(&self, request: &ServiceRequest<'_>, Snapshot { services, volumes, .. }: &Snapshot, observed: &Observation, recovers: bool) -> Result<Record, DeploymentError> {
        let (source, project) = (request.source, &self.docker.project);
        let (instance, former, owner) = (source.name(), zirbana_placement::catalog::instance(source.category), source.address());
        let (unit, displaced) = (project.container_name(instance), project.container_name(&former));
        let named = source.volume.as_ref().map(|id| volumes::source(project, volumes, id));
        let volume = named.as_ref().map(|source| source.volume.as_str()).or_else(|| interface(source.category).keeps_data.then_some(unit.as_str()));
        let exists = |name: &str| observed.volumes.iter().any(|held| held.name == name);
        let is_displaced = volume.is_some() && former != *instance && !services.instances.contains_key(&former) && exists(&displaced);
        let displaced = is_displaced.then(|| format!("existing state or volume `{displaced}` may hold data for `{instance}`. Move that data explicitly before creating a new instance"));
        let mounted = volumes.mounted_by(&owner).filter(|(point, _)| point.replica.machine() == self.on()).map(VolumeEntry::from);
        let lost = mounted.filter_map(|volume| volume.lost(observed));
        RecordError::retained(displaced.into_iter().chain(lost).chain(services.storage_conflict(volumes, source)))?;

        let known = services.instances.get_key_value(instance);
        let recovers_secrets = recovers && request.secrets.iter().any(|secret| known.is_none_or(|(_, held)| !held.secrets.contains_key(secret)));
        let filled = match &named {
            Some(VolumeSource { volume, subpath, .. }) if recovers_secrets => self.docker.volume_has_entries(volume, subpath.as_deref()).await?.then_some(volume.as_str()),
            _ => volume.filter(|name| exists(name)),
        };
        let recovering = filled.filter(|_| recovers_secrets).map(async |name| {
            let volume = named.clone().unwrap_or_else(|| VolumeSource::whole(name.to_owned()));
            access::recover(self.docker, source, &self.context.renames(), &volume, observed).await
        });
        let recovered = OptionFuture::from(recovering).await.transpose()?.flatten();

        let mut own = Record { instances: known.map(|(name, held)| (name.clone(), held.clone())).into_iter().collect() };
        let held = own.instances.entry(instance.clone().into()).or_default();
        recovered.into_iter().for_each(|access| access.restore(held, self.machine.into()));
        if let Some(Engine::Postgres(cluster @ None)) = held.ownership.as_deref_mut().map(|held| &mut held.engine).filter(|_| filled.is_none()) {
            *cluster = Some(Cluster::default());
        }
        let member = held.members.entry(self.machine.into()).or_default();
        member.volume.clone_from(&named);
        member.fronts.retain(|process, _| self.fronted.contains(process));
        (held.memory, held.cpus) = (source.memory, source.cpus);
        held.startup.clone_from(&source.settings);
        let encrypted = filled.filter(|_| recovers && !matches!(source.hosting, ServiceEngine::Valkey | ServiceEngine::Redis));
        let drawn = draw_secrets(own, &[CredentialRequest { instance: instance.clone(), volume: encrypted, secrets: request.secrets }], UnwrapErr(SysRng))?;
        Ok(with_logins(drawn, instance, request.shares.iter().map(|request| request.share)))
    }

    // --- [SERVERS]

    fn described<'held>(
        &'held self,
        request: &ServiceRequest<'_>,
        state: &'held Snapshot,
        HostContainers { observed, network, .. }: HostContainers<'held>,
        lifetime: ServiceLifetime<'held>,
        fronts: &'held [Front<'held>],
    ) -> Result<ServiceInstance<'held>, DeploymentError> {
        let (name, address) = (request.source.name(), request.source.address());
        let stored = state.services.member(name, self.on())?;
        let target = ServiceTarget { docker: self.docker, stored };
        let installation = request.installation.clone().map(|requested| {
            let is_filled = stored.member.volume.is_some() || observed.volumes.iter().any(|volume| volume.name == target.container());
            if is_filled { requested.preserving(stored.instance.cluster().map(|cluster| &cluster.installation)) } else { Ok(requested) }
        });
        let installation = installation.transpose().map_err(postgres::invalid(name))?;
        let joined = network.zip(self.machine);
        target.service(Terms {
            lifetime,
            memory: self.memory.map_or_else(|| target.memory(), |budgets| budgets.get(&address).copied()),
            fronts,
            engine: installation.map(|installation| Engine::Postgres(Some(Cluster { installation, system: None }))),
            tls: joined.and_then(|(network, on)| network.server_tls(&address, on)),
            peers: joined.map_or_default(|(network, on)| network.peers(request.source, on)),
            archiving: self.archiving.and_then(|archiving| archiving.get(name)),
            membership: self.membership.as_ref(),
        })
    }
}

impl<S: Site> Services<'_, S> {
    async fn record(
        &self,
        records: RecordSource<'_>,
        observed: &Observation,
        taken: &BTreeSet<NonZero<u16>>,
        is_chosen: impl Fn(&Address) -> bool,
    ) -> Result<(Snapshot, BTreeMap<Address, DeploymentError>), DeploymentError> {
        let mut state = Snapshot::clone(&records.state());
        let (placed, misplaced) = mem::take(&mut state.services).place(self.requests.iter().map(|request| request.source));
        state.services = placed;
        let drawing = stream::iter(&self.requests).map(async |request| (request.source.address(), self.draw(request, &state, observed, records.claim().is_some()).await));
        let (drawn, undrawn) = attributed(drawing.buffer_unordered(self.docker.concurrency.get()).collect::<Vec<_>>().await);
        let refused = undrawn.into_iter().chain(misplaced.into_iter().map(|(owner, error)| (owner, error.into()))).collect::<BTreeMap<_, _>>();
        state.services.instances.extend(drawn.into_iter().flat_map(|own| own.instances));

        let is_open = |owner: &Address| is_chosen(owner) && records.claim().is_none_or(|claim| claim.writes(owner)) && !refused.contains_key(owner);
        let open = self.requests.iter().filter(|request| is_open(&request.source.address())).collect::<Vec<_>>();
        let network = self.site.connectivity(&state);
        let wanted = open.iter().flat_map(|request| self.ports(request, network.as_ref())).collect();
        drop(network);
        let former = state.services.ports(self.on());
        let reserved = self.requests.iter().filter(|request| request.is_proxy()).map(|_| ADMINISTRATION.port).chain(taken.iter().copied()).collect();
        let assigned = self.assign(&former, wanted, observed, &reserved).await?;
        let moved = assigned.iter().filter_map(|(slot, port)| Some((slot, former.get(slot).filter(|former| *former != port)?, port)));
        moved.for_each(|((server, listening), former, port)| tracing::warn!(%server, %listening, former, port, "another program holds the port of this server, so it has a new one"));
        state.services = mem::take(&mut state.services).with_ports(self.machine, assigned);

        let RecordSource::Claim(claim) = records else { return Ok((state, refused)) };
        let recording = claim.update(|next| {
            next.services = mem::take(&mut next.services).place(open.iter().map(|request| request.source)).0;
            open.iter().map(|request| request.source.name()).for_each(|name| {
                state.services.instances.get_mut(name).into_iter().for_each(|drawn| next.services.take_member(name, self.machine, drawn));
            });
            Ok::<_, DeploymentError>(())
        });
        recording.await?;
        self.site.admit().await?;
        let mut current = Snapshot::clone(&claim.state());
        current.services = state.services;
        Ok((current, refused))
    }

    // --- [CHANGES]

    pub(crate) async fn operations(
        &self,
        records: RecordSource<'_>,
        observed: &Observation,
        taken: &BTreeSet<NonZero<u16>>,
        is_chosen: impl Fn(&Address) -> bool,
    ) -> Result<Operations, DeploymentError> {
        let (docker, bound) = (self.docker, self.docker.concurrency.get());
        let (state, refused) = self.record(records, observed, taken, is_chosen).await?;
        let (connectivity, backends) = (self.site.connectivity(&state), self.backends(&state));
        let host = self.host(observed, self.containers, connectivity.as_ref(), &backends);

        // --- [SERVERS]

        let durable = durable(observed).map(str::to_owned).collect();
        let lifetime = self.session.map_or(ServiceLifetime::Durable, |owner| ServiceLifetime::Session { owner, durable: &durable });
        let fronts = state.services.fronts(self.on(), Overwrites::Refused, |name| self.requests.iter().any(|request| request.source.name() == name));
        let accepted = self.requests.iter().map(|request| (request.source.address(), request)).filter(|(owner, _)| !refused.contains_key(owner));
        let (described, undescribed) = attributed(accepted.map(|(owner, request)| (owner, self.described(request, &state, host, lifetime, &fronts))));
        let unencrypted = host.network.zip(self.machine).map_or_default(|(network, on)| network.unencrypted_addresses(on));
        let placed = ServiceHost { gateway: self.daemon.gateway, lifetime, addresses: &host.addresses(), unencrypted: &unencrypted };
        let services = assemble(&docker.project, placed, described, self.containers)?;
        let asking = stream::iter(&services).map(async |service| (service.address(), service.pending_restart(docker, observed).await));
        let (restarting, unanswered) = attributed(asking.buffered(bound).collect::<Vec<_>>().await);
        let mut units = services.iter().flat_map(|service| service.units().map(move |unit| (unit, service.address()))).collect::<BTreeMap<_, _>>();
        let (containers, mut parts): (Vec<_>, BTreeMap<_, _>) = services.into_iter().map(ServiceInstance::installing).unzip();

        // --- [PLAN]

        let programs = self.containers.iter().map(|container| (container, self.context.values().container(container)));
        let started = programs.filter(|(_, program)| !program.is_deferred() && self.site.includes(program.owner()));
        let inputs = started.map(|(container, program)| (container, program.resolve(&Unstarted))).collect::<Vec<_>>();
        let declared = inputs.iter().map(|(container, _)| (docker.project.container_name(container.id.name()), Address::from(&container.id)));
        units.extend(declared);
        let kept = observed.containers.iter().filter(|container| self.kept.contains(container.name.as_str())).map(|container| container.id.clone());
        let home = match (self.session, self.context.home()) {
            (Some(owner), _) => Some(owner.home.clone()),
            (None, home @ EngineHome::User(_)) => Some(home_identity(home)?),
            (None, EngineHome::System) => None,
        };
        let desired = Desired {
            containers,
            serving: kept.chain(backends.iter().cloned()).collect(),
            restarting: restarting.into_iter().flatten().collect(),
            home,
            keeps_undeclared: self.keeps_undeclared || self.session.is_some(),
            ..
        };
        let (plan, prepared, unspecified) = host.plan(records, inputs, async |image: &Reference| self.pin(image).await, desired).await?;
        let failures = refused.into_iter().chain(undescribed).chain(unanswered).chain(unspecified).collect::<Refusals>();
        let plan = if failures.is_empty() { plan } else { plan.without_removals() };
        prepared.into_iter().for_each(|(owner, outputs)| parts.entry(owner).or_default().outputs = outputs);
        failures.into_iter().for_each(|(owner, failure)| parts.entry(owner).or_default().failures.push(failure));

        let operations = Operations { plan, units, parts };
        OptionFuture::from(records.claim().map(|claim| operations.record(claim, self.machine))).await.transpose()?;
        Ok(operations)
    }
}

impl<S: Site> Claimed<'_, Services<'_, S>> {
    async fn chosen(&self, observed: &Observation, taken: &BTreeSet<NonZero<u16>>, is_chosen: impl Fn(&Address) -> bool) -> Result<Operations, DeploymentError> {
        let includes = |owner: &Address| is_chosen(owner) && self.site.includes(owner);
        let Operations { plan, units, parts } = self.operations(self.claim.into(), observed, taken, includes).await?;
        let plan = match self.machine {
            Some(_) => plan.without_removals(),
            None => plan,
        };
        Ok(Operations { plan, units, parts }.of(includes)?)
    }

    // --- [EXECUTION]

    pub(crate) async fn serve(&self, observed: &Observation, step: &Step<'_, Infrastructure, DeploymentError>, dependencies: &Dependencies) -> Result<(), DeploymentError> {
        let (state, blocked) = (self.state(), unmounted(step, dependencies));
        let servers = self.requests.iter().map(|request| request.source).filter(|source| self.machine.is_some() && source.hosting == ServiceEngine::Postgres);
        let founding = servers.filter(|source| state.replication(source.name()).is_none()).map(Instance::address);
        let starting = self.claim.replicating(founding, async |replicating| {
            let operations = self.chosen(observed, &BTreeSet::new(), |owner| !blocked.contains(owner)).await?;
            let starting = stream::iter(operations.separated()).map(async |(owners, operations)| self.start(&owners, operations, &blocked, replicating, step).await);
            let started = starting.buffered(self.docker.concurrency.get()).collect::<Vec<_>>().await;
            DeploymentError::all(started.into_iter().filter_map(Result::err))
        });
        DeploymentError::cleaned(Box::pin(starting).await, stamp(self.claim, self.docker, self.on()).await)
    }

    async fn start(
        &self,
        owners: &BTreeSet<Address>,
        mut operations: Operations,
        blocked: &BTreeSet<Address>,
        replicating: ReplicationClaim<'_>,
        step: &Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let mut taken = BTreeSet::new();
        let Applied { completed, failed, withheld } = loop {
            let applied = self.docker.apply(operations.plan.clone(), at_once).await;
            let occupied = applied.failed.iter().map(|(_, error)| match error {
                DockerError::PortAllocated { port, .. } if !taken.contains(port) => Some(*port),
                _ => None,
            });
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
        let Operations { units, mut parts, .. } = operations;
        let running = |owner: &Address| {
            let own = completed.iter().filter(|(resource, _)| matches!(resource, Resource::Container(name) if units.get(name) == Some(owner)));
            own.map(|(resource, id)| (resource.name().to_owned(), id.clone())).collect()
        };
        let mut left = grouped::<_, _, Vec<_>>(stopped(failed, withheld).map(|(resource, error)| (units.get(resource.name()).cloned(), [error])));
        let own = owners.iter().map(|owner| (owner, parts.remove(owner).unwrap_or_default(), left.remove(&Some(owner.clone())).unwrap_or_default())).collect::<Vec<_>>();
        let settling = stream::iter(own).map(async |(owner, OperationPart { outputs, server, failures }, left)| {
            let failures = failures.into_iter().chain(left).collect::<Vec<_>>();
            let on = self.machine.filter(|_| server.is_some());
            let outputs = on.map_or(outputs, |on| Outputs::of::<Server>(Containers(BTreeMap::from([(ComputeTarget::Machine(on.clone()), running(owner))]))));
            let recording = server.filter(|_| failures.is_empty()).map(|server| server.record(self.docker, self.claim, Some(replicating)));
            let recorded = DeploymentError::contained(OptionFuture::from(recording).await.transpose())?;
            step.settle_part(&part(owner), DeploymentError::all(failures.into_iter().chain(recorded.err())).map(|()| outputs));
            Ok::<_, DeploymentError>(())
        });
        let settled = settling.buffered(self.docker.concurrency.get()).collect::<Vec<_>>().await;
        DeploymentError::all(settled.into_iter().filter_map(Result::err).chain(left.into_values().flatten()))
    }

    pub(crate) async fn container<E: From<DockerError> + Into<DeploymentError>>(
        &self,
        container: &Container<Lifecycle<NonZero<u16>>>,
        inputs: Inputs,
        step: &Step<'_, Infrastructure, DeploymentError>,
        before_stop: impl AsyncFn(&[zirbana_docker::containers::Container]) -> Result<(), E>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (project, state, observed) = (&self.docker.project, self.state(), self.docker.observe().await?);
        let (network, backends) = (self.site.connectivity(&state), self.backends(&state));
        let names = container.names().map(|name| project.container_name(name)).collect::<BTreeSet<_>>();
        let others = observed.containers.iter().filter(|held| !names.contains(held.name.as_str())).map(|held| held.id.clone());
        let desired = Desired { serving: backends.iter().cloned().chain(others).collect(), ready: backends.clone(), .. };
        let host = self.host(&observed, slice::from_ref(container), network.as_ref(), &backends);
        let (plan, prepared, refused) = host.plan(self.claim.into(), [(container, Ok(inputs))], async |image: &Reference| self.pin(image).await, desired).await?;
        DeploymentError::all(refused.into_iter().map(|(_, error)| error))?;
        step.admit().await?;
        let Applied { failed, withheld, .. } = self.docker.apply(plan.select(|resource| names.contains(resource.name()))?, before_stop).await;
        let applied = DeploymentError::all(stopped(failed, withheld).map(|(_, error)| error));
        both(applied, stamp(self.claim, self.docker, self.on()).await).map(|((), ())| prepared.into_values().next().unwrap_or_default())
    }
}

pub(crate) fn durable(observed: &Observation) -> impl Iterator<Item = &str> {
    let outlasts = |labels: Option<&_>| matches!(Component::read(labels), Some(Component::Service { .. })) && labelled(labels, Label::Session).is_none();
    observed.containers.iter().filter(move |held| outlasts(held.labels())).map(|held| held.name.as_str())
}

fn stopped<E: Into<DeploymentError>>(failed: Vec<(Resource, E)>, withheld: BTreeMap<Resource, BTreeSet<Resource>>) -> impl Iterator<Item = (Resource, DeploymentError)> {
    let left = withheld.into_iter().map(|(resource, needs)| {
        let reason = format!("{resource} stays as it was, as it needs {}", needs.iter().format(", "));
        (resource, DeploymentError::reported(FailureClass::Unavailable, reason))
    });
    failed.into_iter().map(|(resource, error)| (resource, error.into())).chain(left)
}

fn attributed<T>(outcomes: impl IntoIterator<Item = (Address, Result<T, DeploymentError>)>) -> (Vec<T>, Refusals) {
    outcomes.into_iter().partition_map(|(owner, outcome)| match outcome {
        Ok(value) => Either::Left(value),
        Err(error) => Either::Right((owner, error)),
    })
}
