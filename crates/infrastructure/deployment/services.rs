use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::MountType;
use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use zirbana::app::process::{Probe, Ready};
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::project::{Document, Renames};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Segment};
use zirbana::values::SettingValue;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Project};
use zirbana_jobs::postgres::schema::QueueDefinition;
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_placement::catalog::{Requirements, Routing, ServiceEngine, interface, ports, requirements, service_memory};
use zirbana_placement::connection::{Bindings, Credential, ServiceEndpoint, Serving};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{BucketPolicy, Instance, Share, ShareKind};
use zirbana_postgres::docker;
use zirbana_postgres::installation::Installation;
use zirbana_registry::PinnedImage;
use zirbana_valkey::container::Engine;

use self::containers::{Definition, ServiceContainer, ServiceInstance, ServiceLifetime, specs};
use self::ports::{Installing, Operations};
use self::postgres::queues::{definitions, roles};
use self::postgres::schemas::{SchemaInput, SchemaInputs};
use self::postgres::{DatabaseRequest, Reconciled};
use self::traefik::{Front, Overwrites};
use crate::application::task::intend_seeds;
use crate::containers::{ContainerHost, pinned, planned};
use crate::services::postgres::queues::relays::{Transfers, transfers};
use crate::state::record::{CredentialKind, CredentialRequest, InstanceRecord, Ownership, Record, ShareCredentials, Volumes, draw_credentials, draw_secrets};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod access;
pub(crate) mod containers;
pub(crate) mod external;
pub(crate) mod hosted;
pub(crate) mod object_storage;
pub(crate) mod ports;
pub(crate) mod postgres;
mod removal;
pub(crate) mod traefik;
pub(crate) mod valkey;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct ServiceTarget<'target> {
    pub(crate) docker: &'target Docker,
    pub(crate) project: &'target Project,
    pub(crate) stored: InstanceRecord<'target>,
    pub(crate) bound: NonZero<usize>,
}

impl<'target> ServiceTarget<'target> {
    pub(crate) fn container(self) -> String { self.project.container_name(self.stored.name) }

    pub(crate) fn volume(self) -> String { self.stored.instance.volume.clone().unwrap_or_else(|| self.container()) }

    pub(crate) fn service(self, lifetime: ServiceLifetime<'_>, overwrites: Overwrites) -> Result<ServiceInstance<'target>, DeploymentError> {
        let InstanceRecord { name, instance } = self.stored;
        let Ownership { category, engine, .. } = *self.stored.ownership()?;
        let unsupported = || DeploymentError::Unsupported { target: name.clone(), reason: format!("{engine} cannot run on a machine for {category}") };
        let requirements = requirements(category, engine).ok_or_else(unsupported)?;
        requirements.secrets.iter().try_for_each(|&secret| self.stored.secret(secret).map(drop))?;
        let memory = instance.memory.or_else(|| service_memory(category, engine));
        let (image, containers) = match &instance.postgres {
            Some(installation) => {
                let configuration = postgres::configuration(installation, &instance.startup, memory, lifetime.storage()).map_err(postgres::invalid(name))?;
                let containers = self.postgres()?.containers(&configuration)?;
                (configuration.image, Definition::Specified(containers))
            }
            None => (pinned(engine.image()), Definition::Described(Box::new(container(engine, category, memory, self.stored)?.ok_or_else(unsupported)?))),
        };
        Ok(ServiceInstance { stored: self.stored, image, category, engine, containers, overwrites })
    }

    fn shares<'request>(self, requests: &'request [ShareRequest<'_>]) -> BTreeSet<&'request str>
    where 'target: 'request {
        let unselected = requests.iter().filter(|request| !request.is_selected).map(|request| request.share.native_name.as_str()).collect::<BTreeSet<_>>();
        let known = requests.iter().map(|request| request.share.native_name.as_str()).chain(self.stored.instance.shares.keys().map(String::as_str));
        known.filter(|name| !unselected.contains(name)).collect()
    }

    pub(crate) async fn grant(self, source: &Instance, inputs: &SchemaInputs, bindings: &Bindings<'_, ServiceEngine>) -> Result<(), DeploymentError> {
        let requests = source.shares.iter().map(|share| ShareRequest::new(source, share, inputs, bindings, true)).collect::<Result<Vec<_>, _>>()?;
        match source.placed {
            ServiceEngine::Redis | ServiceEngine::Valkey => DeploymentError::all(valkey::reconcile(self, &requests, false).await?.into_values()),
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => DeploymentError::all(object_storage::reconcile(self, &requests, false).await?.into_values()),
            ServiceEngine::Postgres => {
                let state = Snapshot::default();
                postgres::copy(self, &requests.iter().filter_map(|request| request.database(&state)).collect::<Vec<_>>()).await
            }
            ServiceEngine::Traefik | ServiceEngine::Cloudflared | ServiceEngine::Zitadel => Ok(()),
        }
    }

    pub(crate) async fn withdraw(self, source: &Instance) -> Result<(), DeploymentError> {
        let names = source.shares.iter().map(|share| share.native_name.as_str());
        match source.placed {
            ServiceEngine::Postgres => postgres::discard(self, names).await,
            ServiceEngine::Redis | ServiceEngine::Valkey | ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => {
                let disposed = join_all(names.map(|name| self.dispose(name))).await;
                DeploymentError::all(disposed.into_iter().filter_map(Result::err))
            }
            ServiceEngine::Traefik | ServiceEngine::Cloudflared | ServiceEngine::Zitadel => Ok(()),
        }
    }

    pub(crate) async fn unrecorded(self) -> Result<BTreeSet<String>, DeploymentError> {
        let ownership = self.stored.instance.ownership.as_deref();
        let known = ownership.into_iter().flat_map(|held| held.shares.keys()).map(String::as_str).collect();
        match ownership.map(|held| held.engine) {
            Some(ServiceEngine::Postgres) => Ok(self.postgres()?.other_databases(&known).await?),
            Some(ServiceEngine::Seaweedfs | ServiceEngine::Rustfs) => object_storage::others(self, &known).await,
            Some(ServiceEngine::Redis | ServiceEngine::Valkey) => valkey::connected(self, async |server| Ok(server.other_prefixes(&known, 8).await?)).await,
            _ => Err(DeploymentError::Unsupported { target: self.stored.name.clone(), reason: "no question lists what this server holds".to_owned() }),
        }
    }
}

struct ShareRequest<'definition> {
    share: &'definition Share,
    is_selected: bool,
    schema: Option<SchemaInput>,
    queues: Vec<QueueDefinition>,
}

impl<'definition> ShareRequest<'definition> {
    fn new<P>(source: &Instance<P>, share: &'definition Share, inputs: &SchemaInputs, bindings: &Bindings<'_, P>, is_selected: bool) -> Result<Self, DeploymentError> {
        let (instance, owner) = (source.name(), &share.owner);
        match &share.kind {
            ShareKind::Database { structure, queues, streams, .. } if is_selected => {
                let captured = |requested| inputs.get(instance, owner, requested).cloned().ok_or_else(|| std::io::Error::other(format!("no matching captured schema for {owner} on {instance}")));
                let queues = definitions(&share.native_name, queues, streams, bindings)?;
                Ok(Self { share, is_selected, schema: structure.as_ref().map(captured).transpose()?, queues })
            }
            ShareKind::Database { .. } | ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_) => Ok(Self { share, is_selected, schema: None, queues: Vec::new() }),
        }
    }

    fn database(&self, state: &Snapshot) -> Option<DatabaseRequest<'_>> {
        Some(DatabaseRequest { is_selected: self.is_selected, schema: self.schema.as_ref(), queues: &self.queues, ..DatabaseRequest::new(self.share, state)? })
    }
}

struct ServicePlan<'definition> {
    source: &'definition Instance,
    requirements: Requirements,
    installation: Option<Installation>,
    memory: Option<Size>,
    requests: Vec<ShareRequest<'definition>>,
}

impl ServicePlan<'_> {
    fn is_proxy(&self) -> bool { self.source.placed == ServiceEngine::Traefik }
}

pub(crate) struct Services<'definition> {
    pub(crate) project: &'definition Project,
    bound: NonZero<usize>,
    instances: &'definition [Instance],
    entries: Vec<ServicePlan<'definition>>,
    postgres: &'definition BTreeMap<String, SettingValue>,
}

impl<'definition> Services<'definition> {
    pub(crate) fn resolve(
        project: &'definition Project,
        instances: &'definition [Instance],
        postgres: &'definition BTreeMap<String, SettingValue>,
        bound: NonZero<usize>,
        inputs: &SchemaInputs,
        memory: impl Fn(&Instance) -> Option<Size>,
        includes: impl Fn(&Address) -> bool,
    ) -> (Self, Vec<(Address, DeploymentError)>) {
        let bindings = Bindings::new(instances);
        let resolved = instances.iter().map(|source| {
            let (requests, refused) = attributed(source.shares.iter().map(|share| (share.owner.clone(), ShareRequest::new(source, share, inputs, &bindings, includes(&share.owner)))));
            let plan = requirements(source.category, source.placed).ok_or_else(|| DeploymentError::from(unserved(source, source.placed))).and_then(|requirements| {
                let installation = source.postgres_installation().map_err(postgres::invalid(source.name()))?;
                Ok(ServicePlan { source, requirements, installation, memory: memory(source), requests })
            });
            ((source.address(), plan), refused)
        });
        let (plans, refused): (Vec<_>, Vec<_>) = resolved.unzip();
        let (entries, unplanned) = attributed(plans);
        (Self { project, bound, instances, entries, postgres }, refused.into_iter().flatten().chain(unplanned).collect())
    }

    pub(crate) fn address(&self, instance: &Name) -> Address {
        self.entries.iter().find(|plan| plan.source.name() == instance).map_or_else(|| Segment::Instance(instance.clone()).into(), |plan| plan.source.address())
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &Name> { self.entries.iter().map(|plan| plan.source.name()) }

    pub(crate) fn ports(&self) -> impl Iterator<Item = (&Name, NonZero<u16>)> { self.entries.iter().flat_map(|plan| ports(plan.source.placed).iter().map(|&port| (plan.source.name(), port))) }

    pub(crate) fn reserved_ports(&self) -> BTreeSet<NonZero<u16>> { self.entries.iter().filter(|plan| plan.is_proxy()).map(|_| traefik::ADMINISTRATION.port).collect() }

    const fn target<'target>(&'target self, docker: &'target Docker, stored: InstanceRecord<'target>) -> ServiceTarget<'target> {
        ServiceTarget { docker, project: self.project, stored, bound: self.bound }
    }

    // --- [CREDENTIALS]

    pub(crate) async fn credentials(
        &self,
        mut record: Record,
        volumes: &Volumes,
        machine: Option<&Name>,
        observed: &Observation,
        recovery: Option<(&Docker, &Renames)>,
    ) -> (Record, Vec<(Address, DeploymentError)>) {
        let drawing = stream::iter(&self.entries).map(async |plan| (plan.source.address(), self.drawn(plan, &record, volumes, machine, observed, recovery).await));
        let (drawn, failures) = attributed(drawing.buffer_unordered(self.bound.get()).collect::<Vec<_>>().await);
        record.instances.extend(drawn.into_iter().flat_map(|own| own.instances));
        (record, failures)
    }

    async fn drawn(
        &self,
        plan: &ServicePlan<'_>,
        record: &Record,
        volumes: &Volumes,
        machine: Option<&Name>,
        observed: &Observation,
        recovery: Option<(&Docker, &Renames)>,
    ) -> Result<Record, DeploymentError> {
        let (instance, former) = (plan.source.name(), zirbana_placement::catalog::instance(plan.source.category));
        let (unit, displaced) = (self.project.container_name(instance), self.project.container_name(&former));
        let named = plan.source.volume.as_ref().map(|id| crate::containers::volumes::name(self.project, volumes, id));
        let volume = named.as_deref().or_else(|| interface(plan.source.category).keeps_data.then_some(unit.as_str()));
        let find = |name: &str| observed.volumes.iter().find(|held| held.name == name);
        let known = record.instances.get_key_value(instance);
        let is_displaced = volume.is_some() && former != *instance && !record.instances.contains_key(&former) && find(&displaced).is_some();
        let displaced = is_displaced.then(|| format!("existing state or volume `{displaced}` may hold data for `{instance}`. Move that data explicitly before creating a new instance"));
        let owner = plan.source.address();
        let lost = volumes.lost(observed, machine).filter(|(replica, _)| replica.owner == owner).map(|(_, reason)| reason);
        RecordError::retained(displaced.into_iter().chain(lost).chain(record.storage_conflict(volumes, plan.source)))?;
        let missing = plan.requirements.secrets.iter().any(|secret| known.is_none_or(|(_, held)| !held.secrets.contains_key(secret)));
        let standing = match (named.as_deref(), recovery, missing) {
            (Some(name), Some((docker, _)), true) => docker.volume_has_entries(self.project, name).await?.then_some(name),
            _ => volume.and_then(|name| find(name).map(|_| name)),
        };
        let mut own = Record { instances: known.map(|(name, held)| (name.clone(), held.clone())).into_iter().collect() };
        let recover = match (standing, recovery, missing) {
            (Some(name), Some((docker, renames)), true) => access::recover(docker, self.project, (&owner, renames), plan.source.placed, &unit, name, observed).await?,
            _ => None,
        };
        recover.into_iter().for_each(|access| access.restore(own.instances.entry(instance.clone()).or_default()));
        let wanted = CredentialRequest { instance: instance.clone(), volume, secrets: plan.requirements.secrets };
        let needs_original = recovery.is_some() && !matches!(plan.source.placed, ServiceEngine::Valkey | ServiceEngine::Redis);
        let mut drawn = draw_secrets(own, core::slice::from_ref(&wanted), &standing.filter(|_| needs_original).map(str::to_owned).into_iter().collect(), UnwrapErr(SysRng))?;
        let stored = drawn.instances.entry(instance.clone()).or_default();
        if plan.installation.is_some() && standing.is_none() {
            stored.postgres.get_or_insert_with(Box::default);
        }
        stored.volume = named;
        stored.memory = plan.source.memory;
        stored.cpus = plan.source.cpus;
        stored.startup = plan.installation.as_ref().map_or_else(|| plan.source.settings.clone(), |_| plan.source.startup(self.postgres));
        let logins = plan.requests.iter().flat_map(|request| logins(request.share)).collect::<Vec<_>>();
        Ok(draw_credentials(drawn, instance, logins.iter().map(|(key, kind)| (key.as_str(), *kind)), UnwrapErr(SysRng)))
    }

    // --- [CHANGES]

    fn described<'run>(
        &self,
        plan: &ServicePlan<'run>,
        record: &'run Record,
        docker: &Docker,
        observed: &Observation,
    ) -> Result<(Option<(docker::Configuration, Installation)>, ServiceInstance<'run>), DeploymentError> {
        let (source, name) = (plan.source, plan.source.name());
        let stored = record.stored(name)?;
        let (image, containers, postgres) = match &plan.installation {
            None => {
                let container = container(source.placed, source.category, plan.memory, stored)?.ok_or_else(|| unserved(source, source.placed))?;
                (pinned(source.placed.image()), Definition::Described(Box::new(container)), None)
            }
            Some(requested) => {
                let unit = self.project.container_name(name);
                let is_held = stored.instance.volume.is_some() || observed.volumes.iter().any(|volume| volume.name == unit);
                let preserved = if is_held { requested.clone().preserving(stored.instance.postgres.as_deref()) } else { Ok(requested.clone()) };
                let installed = preserved.and_then(|installation| Ok((postgres::configuration(&installation, &stored.instance.startup, plan.memory, docker::Storage::Durable)?, installation)));
                let (server, installation) = installed.map_err(postgres::invalid(name))?;
                let containers = self.target(docker, stored).postgres()?.containers(&server)?;
                (server.image.clone(), Definition::Specified(containers), Some((server, installation)))
            }
        };
        Ok((postgres, ServiceInstance { stored, image, category: source.category, engine: source.placed, containers, overwrites: Overwrites::Refused }))
    }

    pub(crate) async fn changes(
        &self,
        host: &ContainerHost<'_>,
        record: &Record,
        refused: Vec<(Address, DeploymentError)>,
        mut observed: Observation,
        images: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
    ) -> Result<Operations, DeploymentError> {
        let is_accepted = |plan: &&ServicePlan<'_>| refused.iter().all(|(owner, _)| *owner != plan.source.address());
        let accepted = self.entries.iter().filter(is_accepted);
        let described = accepted.map(|plan| (plan.source.address(), self.described(plan, record, host.docker, &observed).map(|(postgres, instance)| ((plan, postgres), instance))));
        let (described, undescribed) = attributed(described);
        let (services, instances): (Vec<_>, Vec<_>) = described.into_iter().unzip();
        let mut parts = specs(self.project, instances, host.declared, host.daemon.gateway, host.lifetime)?;
        host.private.inspect(|private| private.publish(&mut parts, services.iter().map(|(plan, _)| (plan.source.name(), plan.source.category)), record, &observed));
        let asking = stream::iter(iter::zip(&services, &parts)).map(async |((plan, postgres), set)| {
            let restarting = async {
                let Some((server, _)) = postgres else { return Ok(None) };
                let target = self.target(host.docker, record.stored(plan.source.name())?);
                Ok::<_, DeploymentError>(target.postgres()?.needs_restart(set.first(), server, &observed).await?)
            };
            (plan.source.address(), restarting.await)
        });
        let (restarts, unanswered) = attributed(asking.buffered(self.bound.get()).collect::<Vec<_>>().await);
        observed.pending_restart.extend(restarts.into_iter().flatten());
        observed.serving.extend(host.ingress.into_iter().flat_map(|routed| routed.serving).cloned());
        let (plan, prepared, unspecified) = planned(self.project, host, &parts, &observed, images).await?;
        let owned = iter::zip(&services, &parts).flat_map(|((service, _), set)| set.iter().map(move |spec| (spec, service.source.address())));
        let owned = owned.flat_map(|(spec, owner)| [(spec.image.reference.whole(), owner.clone()), (spec.name.clone(), owner)]);
        let containers = host.declared.iter().filter_map(|container| {
            let address = Address::from(&container.id);
            host.environments.contains_key(&address).then(|| (self.project.container_name(container.id.name()), address))
        });
        let units = owned.chain(containers).collect();
        let storage = iter::zip(services, &parts).filter(|((service, _), _)| service.source.volume.is_some() || interface(service.source.category).keeps_data).map(|((service, postgres), set)| {
            let mounts = set.iter().flat_map(|spec| spec.body.host_config.iter().flat_map(|settings| settings.mounts.iter().flatten()));
            let volumes =
                mounts.filter(|mount| mount.typ == Some(MountType::VOLUME) && service.source.volume.is_none()).filter_map(|mount| Some((mount.target.clone()?, mount.source.clone()?))).collect();
            (service.source.address(), Installing { name: service.source.name().clone(), postgres, volumes })
        });
        Ok(Operations { plan, prepared, instances: storage.collect(), units, ports: host.ports.clone(), unread: refused.into_iter().chain(undescribed).chain(unanswered).chain(unspecified).collect() })
    }

    // --- [CONTENTS]

    pub(crate) async fn reconcile(
        &self,
        document: &Document,
        docker: &Docker,
        claim: &Claim,
        (name, retires): (&Name, bool),
        settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
    ) -> Result<bool, DeploymentError> {
        let plan = self.entries.iter().find(|plan| plan.source.name() == name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
        if plan.is_proxy() {
            return Ok(false);
        }
        let filling = Box::pin(self.fill(plan, document, docker, claim, retires, settled));
        let Some(proxy) = self.entries.iter().find(|entry| entry.is_proxy() && interface(plan.source.category).routing == Routing::Proxied) else {
            let Reconciled { leaves_databases, failures, .. } = filling.await?;
            return DeploymentError::all(failures).map(|()| leaves_databases);
        };
        let state = claim.state();
        let proxy = self.target(docker, state.services.stored(proxy.source.name())?);
        let selected = plan.requests.iter().filter(|request| request.is_selected).filter_map(|request| {
            let ShareKind::Bucket(policy) = &request.share.kind else { return None };
            Some((request.share.object(), (&request.share.owner, policy.lock)))
        });
        let selected = selected.collect::<BTreeMap<_, _>>();
        traefik::lock(proxy, name, selected.iter().filter(|(_, (_, locked))| *locked).map(|(bucket, _)| *bucket)).await?;
        if retires {
            traefik::retire(proxy, name, &selected.keys().copied().collect(), &self.instances.iter().map(|instance| AsRef::<str>::as_ref(instance.name())).collect()).await?;
        }
        let Reconciled { leaves_databases, refused, failures } = filling.await?;
        DeploymentError::all(failures)?;
        let upstream = *ports(plan.source.placed).first().ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
        let front = Front { name, listen: state.services.stored(name)?.port(upstream)?, upstream, overwrites: Overwrites::Refused };
        let unlocked = selected.iter().filter(|(_, (owner, locked))| !locked && !refused.contains(*owner));
        traefik::unlock(proxy, front, unlocked.map(|(bucket, _)| *bucket)).await?;
        Ok(leaves_databases)
    }

    async fn fill(
        &self,
        plan: &ServicePlan<'_>,
        document: &Document,
        docker: &Docker,
        claim: &Claim,
        retires: bool,
        settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
    ) -> Result<Reconciled, DeploymentError> {
        let state = claim.state();
        let (record, name) = (&state.services, plan.source.name());
        let stored = record.stored(name)?;
        let scoped = (!retires && plan.source.placed != ServiceEngine::Postgres).then(|| {
            let wanted = plan.requests.iter().flat_map(|request| logins(request.share)).map(|(login, _)| login).collect::<BTreeSet<_>>();
            let mut held = stored.instance.clone();
            held.shares.retain(|login, _| wanted.contains(login));
            held
        });
        let store = self.target(docker, InstanceRecord { name, instance: scoped.as_ref().unwrap_or(stored.instance) });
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
        let reconciled = match plan.source.placed {
            ServiceEngine::Redis | ServiceEngine::Valkey => valkey::reconcile(store, &plan.requests, retires).await.map(settle),
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => object_storage::reconcile(store, &plan.requests, retires).await.map(settle),
            ServiceEngine::Postgres => {
                let transfers = Transfers { runs_schedules: state.runs_queue_schedules(), ..transfers((docker, self.project), iter::once(name), self.instances, record, self.bound).await? };
                let databases = plan.requests.iter().filter_map(|request| request.database(&state)).collect::<Vec<_>>();
                let prepare = async |made: &BTreeSet<&Address>, _: &BTreeMap<&str, u64>| intend_seeds(document, made, claim).await.map(|()| BTreeMap::new());
                postgres::reconcile(&store.postgres()?, store.stored, &databases, (&transfers, retires), prepare, async |_, _| Ok(()), settled.as_ref()).await
            }
            ServiceEngine::Traefik | ServiceEngine::Cloudflared | ServiceEngine::Zitadel => Ok(Reconciled { failures: Vec::new(), .. }),
        };
        Ok(DeploymentError::contained(reconciled)?.unwrap_or_else(|error| Reconciled { failures: vec![error], .. }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENGINES]

fn container(engine: ServiceEngine, category: ServiceKind, memory: Option<Size>, stored: InstanceRecord<'_>) -> Result<Option<ServiceContainer>, RecordError> {
    let settings = &stored.instance.startup;
    match engine {
        ServiceEngine::Redis | ServiceEngine::Valkey => {
            let software = if engine == ServiceEngine::Redis { Engine::Redis } else { Engine::Valkey };
            valkey::container(software, category, memory, settings, stored).map(Some)
        }
        ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => object_storage::container(engine, memory, settings, stored),
        ServiceEngine::Traefik => Ok(Some(traefik::container())),
        ServiceEngine::Cloudflared | ServiceEngine::Postgres | ServiceEngine::Zitadel => Ok(None),
    }
}

pub(crate) fn readiness(engine: ServiceEngine) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> {
    match engine {
        ServiceEngine::Postgres => ports(engine).iter().map(|&port| (port, Ready { probe: Probe::Exec(docker::readiness(port)), .. })).collect(),
        ServiceEngine::Redis => BTreeMap::from([valkey::ready(Engine::Redis)]),
        ServiceEngine::Valkey => BTreeMap::from([valkey::ready(Engine::Valkey)]),
        ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => object_storage::ready(engine).into_iter().collect(),
        ServiceEngine::Traefik => BTreeMap::from([traefik::ready()]),
        ServiceEngine::Cloudflared | ServiceEngine::Zitadel => BTreeMap::new(),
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
    BucketSpec { public: *public, expiration_days: expire.map(|days| days.0.into()), append_only: *lock, origins: origins.iter().map(ToString::to_string).collect(), ..BucketSpec::default() }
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
    let (placed, refused) = record.place(sources.iter().map(|source| (source, source.placed)));
    DeploymentError::all(refused.into_iter().map(|(owner, refusal)| DeploymentError::from(refusal).at(owner)))?;
    let secrets = |source: &Instance| requirements(source.category, source.placed).map_or(&[][..], |requirements| requirements.secrets);
    let wanted = sources.iter().map(|source| CredentialRequest { instance: source.name().clone(), volume: None, secrets: secrets(source) }).collect::<Vec<_>>();
    let drawn = draw_secrets(placed, &wanted, &BTreeSet::new(), UnwrapErr(SysRng))?;
    Ok(sources.iter().fold(drawn, |drawn, source| {
        let wanted = source.shares.iter().flat_map(logins).collect::<Vec<_>>();
        draw_credentials(drawn, source.name(), wanted.iter().map(|(login, kind)| (login.as_str(), *kind)), UnwrapErr(SysRng))
    }))
}

pub(crate) fn serving(record: &Record) -> BTreeMap<Name, Serving<'_>> {
    let instances = record.instances.iter().map(|(instance, kept)| {
        let credentials = kept.shares.iter().map(|(native_name, share)| {
            let credential = match (share, kept.credentials.logins.get(native_name)) {
                (ShareCredentials::Login { .. }, Some(login)) => Credential::Login { user: &login.user, password: &login.password },
                (ShareCredentials::Login { password }, None) => Credential::Password(password),
                (ShareCredentials::Key { id, secret }, _) => Credential::Key { id, secret },
            };
            (native_name.as_str(), credential)
        });
        (instance.clone(), Serving { endpoint: ServiceEndpoint::Machine(&kept.ports), credentials: credentials.collect() })
    });
    instances.collect()
}
