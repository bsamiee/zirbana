use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use enum_dispatch::enum_dispatch;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use zirbana::app::process::{Probe, Ready, Restart, Start, Supervision};
use zirbana::container::Container;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::resource::postgres::Setting;
use zirbana_docker::images::ImageReference;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_placement::catalog::{Generated, Requirements, Routing, ServiceEngine, interface, ports, requirements};
use zirbana_placement::connection::{Bindings, Credential, ServiceEndpoint, Serving};
use zirbana_placement::postgres::{EngineRole, Installation, engine_role};
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::docker::{self, Pending};
use zirbana_registry::PinnedImage;

use self::containers::{Definition, ServiceContainer, ServiceInstance, ServiceLifetime, specs};
use self::ports::{Operations, Volume};
use self::postgres::queues::{QueueRequest, roles};
use self::postgres::schemas::{SchemaInput, SchemaInputs};
use self::postgres::{DatabaseRequest, InstalledServer};
use crate::containers::pinned;
use crate::host::Host;
use crate::ingress::ContainerScope;
use crate::plan::container_plan;
use crate::record::{CredentialKind, CredentialRequest, InstanceRecord, Record, ShareCredentials, draw_credentials, draw_secrets};
use crate::worker::queue_activity;
use crate::{DeploymentError, DriverError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod containers;
pub(crate) mod ports;
pub(crate) mod postgres;
mod seaweedfs;
pub(crate) mod traefik;
pub(crate) mod valkey;

// --- [TYPES] ---------------------------------------------------------------------------

#[enum_dispatch]
trait Service {
    fn containers(&self, request: ContainerRequest<'_>) -> NEVec<ServiceContainer>;

    fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>>;

    async fn reconcile(&self, target: ServiceTarget<'_>, shares: ServiceShares<'_>) -> Vec<DriverError>;
}

#[enum_dispatch(Service)]
enum Provider {
    Valkey(valkey::Valkey),
    Seaweedfs(seaweedfs::Seaweedfs),
    Traefik(traefik::Traefik),
}

fn provider(engine: ServiceEngine) -> Option<Provider> {
    match engine {
        ServiceEngine::Redis | ServiceEngine::Valkey => Some(valkey::Valkey { engine }.into()),
        ServiceEngine::Seaweedfs => Some(seaweedfs::Seaweedfs.into()),
        ServiceEngine::Traefik => Some(traefik::Traefik.into()),
        ServiceEngine::Cloudflared | ServiceEngine::Postgres | ServiceEngine::Rustfs | ServiceEngine::Zitadel => None,
    }
}

#[derive(Clone, Copy)]
struct ContainerRequest<'request> {
    category: ServiceKind,
    secrets: &'request BTreeMap<Generated, SecretString>,
}

#[derive(Clone, Copy)]
pub(crate) struct ServiceTarget<'target> {
    pub(crate) docker: &'target Docker,
    pub(crate) project: &'target Project,
    pub(crate) stored: InstanceRecord<'target>,
    pub(crate) bound: NonZero<usize>,
}

impl<'target> ServiceTarget<'target> {
    pub(crate) fn container(self) -> String { self.project.container_name(self.stored.name) }

    fn shares(self, wanted: impl IntoIterator<Item = &'target str>) -> BTreeSet<&'target str> { iter::chain(wanted, self.stored.instance.shares.keys().map(String::as_str)).collect() }
}

#[derive(Clone, Copy)]
struct ServiceShares<'shares> {
    requests: &'shares [ShareRequest<'shares>],
    overwritable: &'shares [(Name, String)],
}

struct ShareRequest<'definition> {
    share: &'definition Share,
    schema: Option<Arc<SchemaInput>>,
    queues: QueueRequest,
}

impl ShareRequest<'_> {
    fn database(&self) -> Option<DatabaseRequest<'_>> {
        let Share { kind, owner, native_name, replicas } = self.share;
        let ShareKind::Database { extensions, settings, limits, .. } = kind else { return None };
        Some(DatabaseRequest { schema: self.schema.as_deref(), queues: &self.queues, ..DatabaseRequest::new((owner, native_name), (extensions, settings), *limits, *replicas) })
    }

    fn logins(&self) -> impl Iterator<Item = (String, CredentialKind)> {
        let native_name = &self.share.native_name;
        let owner = match self.share.kind {
            ShareKind::Bucket(_) => CredentialKind::Key,
            _ => CredentialKind::Login,
        };
        let reader = matches!(self.share.kind, ShareKind::Database { .. }).then_some(EngineRole::Reader);
        let migrator = self.schema.as_ref().map(|_| EngineRole::Migrator);
        let generated = reader.into_iter().chain(migrator).map(|role| engine_role(native_name, role)).chain(roles(self.share));
        iter::once((native_name.clone(), owner)).chain(generated.map(|role| (role, CredentialKind::Login)))
    }
}

struct ServicePlan<'definition> {
    provider: Option<Provider>,
    requirements: Requirements,
    source: &'definition Instance,
    volume: Option<String>,
    installation: Option<Installation>,
    requests: Vec<ShareRequest<'definition>>,
}

pub(crate) struct Services<'definition> {
    pub(crate) project: &'definition Project,
    bound: NonZero<usize>,
    entries: Vec<ServicePlan<'definition>>,
    overwritable: Vec<(Name, String)>,
    postgres: &'definition BTreeMap<String, Setting>,
}

impl<'definition> Services<'definition> {
    pub(crate) async fn resolve(
        root: &Path,
        project: &'definition Project,
        instances: &'definition [Instance],
        postgres: &'definition BTreeMap<String, Setting>,
        bound: NonZero<usize>,
    ) -> Result<Self, DeploymentError> {
        let (inputs, failures) = SchemaInputs::capture(root, instances, bound).await;
        NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors)))?;
        Self::resolve_captured(project, instances, postgres, bound, &inputs)
    }

    pub(crate) fn resolve_captured(
        project: &'definition Project,
        instances: &'definition [Instance],
        postgres: &'definition BTreeMap<String, Setting>,
        bound: NonZero<usize>,
        inputs: &SchemaInputs,
    ) -> Result<Self, DeploymentError> {
        let bindings = Bindings::new(instances);
        let transfers = bindings.transfer_counts();
        let mut failures = Vec::new();
        let entries = instances
            .iter()
            .map(|source| {
                let (category, engine, instance) = (source.category, source.placed, source.name());
                let provider = provider(engine);
                let requirements = requirements(category, engine).filter(|_| provider.is_some() || engine == ServiceEngine::Postgres).ok_or(DeploymentError::UnsupportedEngine { category, engine })?;
                let (requests, errors): (Vec<_>, Vec<_>) =
                    source.shares.iter().map(|share| request(source, share, inputs, &bindings, transfers.get(&share.owner).copied().unwrap_or_default())).partition_result();
                failures.extend(errors);
                let installation = source.postgres_installation().map_err(postgres::invalid(instance))?;
                let volume = requirements.volume.map(|_| project.container_name(instance));
                Ok::<_, DeploymentError>(ServicePlan { provider, requirements, source, volume, installation, requests })
            })
            .collect::<Result<Vec<_>, _>>()?;
        NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors)))?;
        let overwritable = instances.iter().filter(|instance| interface(instance.category).routing == Routing::Proxied).flat_map(|instance| {
            instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Bucket(policy) if !policy.lock)).map(|share| (instance.name().clone(), share.native_name.clone()))
        });
        Ok(Self { project, bound, entries, overwritable: overwritable.collect(), postgres })
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &Name> { self.entries.iter().map(|plan| plan.source.name()) }

    pub(crate) fn volumes(&self) -> impl Iterator<Item = &Name> { self.entries.iter().filter(|plan| plan.volume.is_some()).map(|plan| plan.source.name()) }

    pub(crate) fn ports(&self) -> impl Iterator<Item = (&Name, NonZero<u16>)> { self.entries.iter().flat_map(|plan| ports(plan.source.placed).iter().map(|&port| (plan.source.name(), port))) }

    pub(crate) fn reserved_ports(&self) -> BTreeSet<NonZero<u16>> { self.entries.iter().filter(|plan| plan.source.placed == ServiceEngine::Traefik).flat_map(|_| traefik::RESERVED_PORTS).collect() }

    pub(crate) fn credentials(&self, previous: Record, observed: &Observation) -> Result<Record, RecordError> {
        let volumes = observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect::<BTreeMap<_, _>>();
        let kept = self.entries.iter().filter_map(|plan| Some((plan.source, plan.volume.as_deref()?)));
        let displaced = kept.clone().filter_map(|(source, _)| {
            let (instance, default) = (source.name(), zirbana_placement::catalog::instance(source.category));
            let volume = self.project.container_name(&default);
            (default != *instance && !previous.instances.contains_key(&default) && volumes.contains_key(volume.as_str()))
                .then(|| format!("existing state or volume `{volume}` may hold data for `{instance}`. Move that data explicitly before creating a new instance"))
        });
        let replaced = kept.filter_map(|(source, volume)| previous.instances.get(source.name())?.volume_conflict(volume, volumes.get(volume).copied()));
        RecordError::retained(displaced.chain(replaced))?;
        let wanted = self.entries.iter().map(|plan| CredentialRequest { instance: plan.source.name().clone(), volume: plan.volume.as_deref(), secrets: plan.requirements.secrets });
        let claimed = volumes.keys().map(|volume| (*volume).to_owned()).collect();
        let mut drawn = draw_secrets(previous, &wanted.collect::<Vec<_>>(), &claimed, UnwrapErr(SysRng))?;
        self.entries.iter().filter(|plan| plan.installation.is_some() && plan.volume.as_deref().is_some_and(|volume| !volumes.contains_key(volume))).for_each(|plan| {
            drawn.instances.entry(plan.source.name().clone()).or_default().postgres = Some(Box::default());
        });
        Ok(self.entries.iter().fold(drawn, |pending, plan| {
            let logins = plan.requests.iter().flat_map(ShareRequest::logins).collect::<Vec<_>>();
            draw_credentials(pending, plan.source.name(), logins.iter().map(|(key, kind)| (key.as_str(), *kind)), UnwrapErr(SysRng))
        }))
    }

    pub(crate) async fn changes(
        &self,
        record: &Record,
        (host, docker, daemon): (&Host, &Docker, &Daemon),
        (declared, ingress, private): (&[Container<Supervision<Start, Restart, NonZero<u16>>>], Option<ContainerScope<'_>>, Option<&crate::network::connectivity::Publications>),
        mut observed: Observation,
        lifetime: ServiceLifetime<'_>,
        images: Option<&HashMap<Reference, PinnedImage>>,
    ) -> Result<Operations, DeploymentError> {
        let servers = self.entries.iter().filter(|plan| plan.installation.is_some()).count();
        let memory = (ingress.and_then(|_| u64::try_from(daemon.info.mem_total?).ok()), servers);
        let mut postgres = BTreeMap::new();
        let mut volumes = Vec::new();
        let instances = self.entries.iter().map(|plan| {
            let (name, category, engine) = (plan.source.name(), plan.source.category, plan.source.placed);
            let stored = record.stored(name)?;
            let undrawn = plan.requirements.secrets.iter().filter(|secret| !stored.instance.secrets.contains_key(secret)).copied().collect();
            NEVec::try_from_vec(undrawn).map_or(Ok(()), |secrets| Err(DeploymentError::Undrawn { instance: name.clone(), secrets }))?;
            let (image, installation, containers) = match (&plan.installation, &plan.provider) {
                (Some(requested), _) => {
                    let (unit, invalid) = (self.project.container_name(name), postgres::invalid(name));
                    let installation = if observed.volumes.iter().any(|volume| volume.name == unit) {
                        requested.clone().preserving(stored.instance.postgres.as_deref()).map_err(&invalid)?
                    } else {
                        requested.clone()
                    };
                    let installed = InstalledServer::new(&installation, self.postgres, memory).map_err(invalid)?;
                    let server = ServiceTarget { docker, project: self.project, stored, bound: self.bound }.postgres()?;
                    let (image, containers) = (installed.image.clone(), server.containers(&installed.configuration()));
                    postgres.insert(unit, (server, installed));
                    (image, Some(installation), Definition::Specified(containers))
                }
                (None, Some(provider)) => (pinned(engine.image()), None, Definition::Described(provider.containers(ContainerRequest { category, secrets: &stored.instance.secrets }))),
                (None, None) => return Err(DeploymentError::UnsupportedEngine { category, engine }),
            };
            volumes.extend(plan.volume.as_ref().map(|unit| Volume { instance: name.clone(), unit: unit.clone(), postgres: installation }));
            Ok::<_, DeploymentError>((ServiceInstance { name: name.clone(), image: ImageReference::from(&image), category, engine, containers, ports: &stored.instance.ports }, image))
        });
        let (instances, members): (Vec<_>, Vec<_>) = instances.collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
        let mut parts = specs(self.project, instances, declared, daemon, lifetime)?;
        private.inspect(|private| private.publish(&mut parts, self.entries.iter().map(|plan| (plan.source.name(), plan.source.category)), record, &observed));
        let live = &observed;
        let pending = stream::iter(parts.iter().filter_map(|group| Some((group.first(), postgres.get(&group.first().name)?))))
            .map(async |(spec, (server, installed))| server.pending(spec, &installed.configuration(), live).await)
            .buffered(self.bound.get())
            .collect::<Vec<_>>()
            .await;
        let (pending, unread): (Vec<_>, Vec<_>) = pending.into_iter().filter_map(Result::transpose).partition_result();
        NEVec::try_from_vec(unread).map_or(Ok(()), Err)?;
        let (restarts, reloads): (Vec<_>, Vec<_>) = pending.into_iter().partition_map(|change| match change {
            Pending::Restart { container } => Either::Left(container),
            Pending::Reload(reload) => Either::Right(reload),
        });
        observed.pending_restart.extend(restarts);
        observed.retained_containers.extend(ingress.and_then(|scope| scope.retained).into_iter().flatten().cloned());
        let origin = ingress.and_then(|scope| Some((scope.origin?, scope.routed)));
        let (pulled, plan) = container_plan(self.project, (declared, origin), &parts, &observed, (host, docker, daemon), lifetime, (images, self.bound)).await?;
        let handovers = ingress
            .into_iter()
            .flat_map(|scope| {
                let retained = observed.containers.iter().filter(move |container| scope.protects(container)).filter_map(|container| ContainerScope::declared(self.project, container));
                scope.routed.iter().cloned().chain(retained)
            })
            .map(|id| self.project.container_name(id.name()))
            .collect();
        Ok(Operations { images: plan.images(iter::chain(&pulled, &members))?, plan, reloads, volumes, handovers })
    }

    pub(crate) async fn reconcile(
        &self,
        docker: &Docker,
        record: &Record,
        omitted_receivers: &BTreeSet<String>,
        before: impl AsyncFn(&Name, &BTreeSet<String>) -> Result<(), DeploymentError>,
    ) -> Result<(BTreeSet<(Name, String)>, Option<NEVec<DriverError>>), DeploymentError> {
        let activity = &queue_activity(docker, self.entries.iter().map(|plan| plan.source), record, omitted_receivers, self.bound).await?;
        let empty = &BTreeMap::new();
        let before = &before;
        let mut failures = Vec::new();
        let mut proxies = Vec::new();
        for plan in self.entries.iter().filter(|plan| matches!(plan.provider, Some(Provider::Traefik(_)))) {
            let target = ServiceTarget { docker, project: self.project, stored: record.stored(plan.source.name())?, bound: self.bound };
            match traefik::tighten_buckets(target, &self.overwritable).await {
                Ok(retained) => proxies.push((plan, target, retained)),
                Err(error) => failures.push(error),
            }
        }
        let fenced = failures.is_empty();
        let independent = self.entries.iter().filter(|plan| match plan.provider {
            Some(Provider::Traefik(_)) => false,
            Some(Provider::Seaweedfs(_)) => fenced,
            Some(Provider::Valkey(_)) | None => true,
        });
        let results = stream::iter(independent)
            .map(async |plan| {
                let name = plan.source.name();
                let target = ServiceTarget { docker, project: self.project, stored: record.stored(name)?, bound: self.bound };
                let (created, errors) = match &plan.provider {
                    Some(provider) => (BTreeSet::new(), provider.reconcile(target, ServiceShares { requests: &plan.requests, overwritable: &[] }).await),
                    None => {
                        let databases = plan.requests.iter().filter_map(ShareRequest::database).collect::<Vec<_>>();
                        postgres::reconcile(target, &databases, activity.get(name).unwrap_or(empty), async |created| before(name, created).await).await?
                    }
                };
                Ok::<_, DeploymentError>((name, created, errors))
            })
            .buffered(self.bound.get())
            .collect::<Vec<_>>()
            .await;
        let (mut ready, mut created) = (BTreeSet::new(), BTreeSet::new());
        for result in results {
            let (name, databases, errors) = result?;
            ready.extend(errors.is_empty().then_some(name));
            created.extend(databases.into_iter().map(|database| (name.clone(), database)));
            failures.extend(errors);
        }
        for (plan, target, retained) in proxies {
            let enabled = self.overwritable.iter().filter(|entry| ready.contains(&entry.0) || retained.contains(entry)).cloned().collect::<Vec<_>>();
            if enabled.len() == retained.len() {
                continue;
            }
            failures.extend(
                OptionFuture::from(plan.provider.as_ref().map(|provider| provider.reconcile(target, ServiceShares { requests: &plan.requests, overwritable: &enabled }))).await.into_iter().flatten(),
            );
        }
        Ok((created, NEVec::try_from_vec(failures)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn request<'definition>(
    source: &Instance,
    share: &'definition Share,
    inputs: &SchemaInputs,
    bindings: &Bindings<'_, ServiceEngine>,
    relay_targets: usize,
) -> Result<ShareRequest<'definition>, DriverError> {
    let (instance, owner) = (source.name(), &share.owner);
    match &share.kind {
        ShareKind::Database { structure, queues, streams, .. } => {
            let captured = |requested| inputs.get(instance, owner, requested).ok_or_else(|| std::io::Error::other(format!("no matching captured schema for {owner} on {instance}")));
            let queued = QueueRequest::resolve(&share.native_name, queues, streams, bindings, relay_targets)?;
            Ok(ShareRequest { share, schema: structure.as_ref().map(captured).transpose()?, queues: queued })
        }
        ShareKind::Identity(_) => Err(DriverError::Unshared { owner: owner.clone(), category: source.category }),
        ShareKind::Bucket(_) | ShareKind::Prefix => Ok(ShareRequest { share, schema: None, queues: QueueRequest::default() }),
    }
}

pub(crate) fn readiness(engine: ServiceEngine) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> {
    match engine {
        ServiceEngine::Postgres => ports(engine).iter().map(|&port| (port, Ready::Probe { probe: Probe::Exec(docker::readiness(port)), .. })).collect(),
        _ => provider(engine).map_or_else(BTreeMap::new, |service| service.readiness()),
    }
}

pub(crate) fn raised<E>(failures: NEVec<E>) -> NEVec<DriverError>
where DriverError: From<E> {
    failures.into_nonempty_iter().map(DriverError::from).collect()
}

pub(crate) fn serving(record: &Record) -> BTreeMap<Name, Serving<'_>> {
    let instances = record.instances.iter().map(|(instance, kept)| {
        let credentials = kept.shares.iter().map(|(native_name, share)| {
            let credential = match share {
                ShareCredentials::Login { password } => Credential::Password(password),
                ShareCredentials::Key { id, secret } => Credential::Key { id, secret },
            };
            (native_name.as_str(), credential)
        });
        (instance.clone(), Serving { endpoint: ServiceEndpoint::Machine(&kept.ports), credentials: credentials.collect() })
    });
    instances.collect()
}
