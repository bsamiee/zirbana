use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use zirbana::app::process::{Ready, Restart, Start, Supervision};
use zirbana::container::Container;
use zirbana::names::Name;
use zirbana::reference::Owner;
use zirbana::resource::postgres::Setting;
use zirbana::service::ServiceKind;
use zirbana_docker::images::ImageReference;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, Member, Requirements, Routing, interface, ports, requirements};
use zirbana_placement::connection::{Bindings, Credential, ServiceEndpoint, Serving};
use zirbana_placement::postgres::{EngineRole, Installation, engine_role};
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_registry::PinnedImage;

use self::containers::{ServiceContainer, ServiceInstance, ServiceLifetime, specs};
use self::ports::{Operations, Volume};
use self::postgres::DatabaseRequest;
use self::postgres::queues::{QueueRequest, queue_definitions, roles};
use self::postgres::schemas::{SchemaInput, SchemaInputs};
use crate::containers::pinned;
use crate::host::Host;
use crate::ingress::ContainerScope;
use crate::plan::container_plan;
use crate::record::{CredentialKind, CredentialRequest, InstanceRecord, Record, ShareCredentials, draw_credentials, draw_secrets};
use crate::{DeploymentError, DriverError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod containers;
pub(crate) mod ports;
pub(crate) mod postgres;
mod seaweedfs;
pub(crate) mod traefik;
pub(crate) mod valkey;

// --- [TYPES] ---------------------------------------------------------------------------

trait Service {
    fn containers(&self, request: ContainerRequest<'_>) -> NEVec<ServiceContainer>;

    fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>>;

    async fn reconcile(
        &self,
        target: ServiceTarget<'_>,
        shares: ServiceShares<'_>,
        before: impl AsyncFnOnce(&BTreeSet<String>) -> Result<(), DeploymentError>,
    ) -> Result<(BTreeSet<String>, Vec<DriverError>), DeploymentError>;
}

macro_rules! service {
    ($member:expr, | $service:ident | $call:expr) => {
        match $member {
            Member::Postgres => Some({
                let $service = postgres::Postgres;
                $call
            }),
            member @ (Member::Redis | Member::Valkey) => Some({
                let $service = valkey::Valkey { member };
                $call
            }),
            Member::Seaweedfs => Some({
                let $service = seaweedfs::Seaweedfs;
                $call
            }),
            Member::Traefik => Some({
                let $service = traefik::Traefik;
                $call
            }),
            Member::Cloudflared | Member::Rustfs | Member::Zitadel => None,
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServiceMode {
    Deployed,
    Fixture,
}

#[derive(Clone, Copy)]
struct ContainerRequest<'request> {
    instance: &'request Name,
    category: ServiceKind,
    mode: ServiceMode,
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
    pub(crate) fn container(self, unit: Option<&str>) -> Result<String, PlanError> { Ok(crate::ownership::unit(self.project, self.stored.name, unit)?) }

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
        let Share { kind, owner, spelling, replicas } = self.share;
        let ShareKind::Database { extensions, settings, limits, .. } = kind else { return None };
        Some(DatabaseRequest { schema: self.schema.as_deref(), queues: &self.queues, ..DatabaseRequest::new((owner, spelling), (extensions, settings), *limits, *replicas) })
    }

    fn logins(&self) -> impl Iterator<Item = (String, CredentialKind)> {
        let spelling = &self.share.spelling;
        let owner = match self.share.kind {
            ShareKind::Bucket(_) => CredentialKind::Key,
            _ => CredentialKind::Login,
        };
        let reader = matches!(self.share.kind, ShareKind::Database { .. }).then_some(EngineRole::Reader);
        let migrator = self.schema.as_ref().map(|_| EngineRole::Migrator);
        let generated = reader.into_iter().chain(migrator).map(|role| engine_role(spelling, role)).chain(roles(spelling, &self.queues.definitions));
        iter::once((spelling.clone(), owner)).chain(generated.map(|role| (role, CredentialKind::Login)))
    }
}

struct ServicePlan<'definition> {
    source: &'definition Instance,
    requirements: Requirements,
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
        let transfers = Bindings::new(instances).transfer_counts();
        let mut failures = Vec::new();
        let entries = instances
            .iter()
            .map(|source| {
                let (category, member, instance) = (source.category, source.placed, source.name());
                let requirements = requirements(category, member).ok_or(DeploymentError::Formless { category, member })?;
                service!(member, |_service| ()).ok_or(RecordError::Tenants { member })?;
                let (requests, errors): (Vec<_>, Vec<_>) = source.shares.iter().map(|share| request(source, share, inputs, &transfers)).partition_result();
                failures.extend(errors);
                let databases = source.shares.iter().filter_map(|share| match &share.kind {
                    ShareKind::Database { extensions, .. } => Some((share.spelling.as_str(), extensions)),
                    _ => None,
                });
                let installation = (member == Member::Postgres).then(|| Installation::requested(databases)).transpose().map_err(postgres::invalid(instance))?;
                let volume = requirements.volume.map(|_| project.container_name(instance));
                Ok::<_, DeploymentError>(ServicePlan { source, requirements, volume, installation, requests })
            })
            .collect::<Result<Vec<_>, _>>()?;
        NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors)))?;
        let overwritable = instances
            .iter()
            .filter(|instance| interface(instance.category).routing == Routing::Proxied)
            .flat_map(|instance| instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Bucket(policy) if !policy.lock)).map(|share| (instance.name().clone(), share.spelling.clone())));
        Ok(Self { project, bound, entries, overwritable: overwritable.collect(), postgres })
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &Name> { self.entries.iter().map(|part| part.source.name()) }

    pub(crate) fn volumes(&self) -> impl Iterator<Item = &Name> { self.entries.iter().filter(|part| part.volume.is_some()).map(|part| part.source.name()) }

    pub(crate) fn ports(&self) -> impl Iterator<Item = (&Name, NonZero<u16>)> { self.entries.iter().flat_map(|part| ports(part.source.placed).iter().map(|&port| (part.source.name(), port))) }

    pub(crate) fn reserved_ports(&self) -> BTreeSet<NonZero<u16>> { self.entries.iter().filter(|part| part.source.placed == Member::Traefik).flat_map(|_| traefik::RESERVED_PORTS).collect() }

    pub(crate) fn credentials(&self, previous: Record, observed: &Observation) -> Result<Record, RecordError> {
        let volumes = observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect::<BTreeMap<_, _>>();
        let kept = self.entries.iter().filter_map(|part| Some((part.source, part.volume.as_deref()?)));
        let displaced = kept.clone().filter_map(|(source, _)| {
            let (instance, default) = (source.name(), zirbana_placement::catalog::instance(source.category));
            let volume = self.project.container_name(&default);
            (default != *instance && !previous.instances.contains_key(&default) && volumes.contains_key(volume.as_str()))
                .then(|| format!("existing state or volume `{volume}` may hold data for `{instance}`. Move that data explicitly before creating a new instance"))
        });
        let replaced = kept.filter_map(|(source, volume)| previous.instances.get(source.name())?.volume_conflict(volume, volumes.get(volume).copied()));
        RecordError::retained(displaced.chain(replaced))?;
        let wanted = self.entries.iter().map(|part| CredentialRequest { instance: part.source.name().clone(), volume: part.volume.as_deref(), secrets: part.requirements.secrets });
        let claimed = volumes.keys().map(|volume| (*volume).to_owned()).collect();
        let mut drawn = draw_secrets(previous, &wanted.collect::<Vec<_>>(), &claimed, UnwrapErr(SysRng))?;
        self.entries.iter().filter(|part| part.installation.is_some() && part.volume.as_deref().is_some_and(|volume| !volumes.contains_key(volume))).for_each(|part| {
            drawn.instances.entry(part.source.name().clone()).or_default().postgres = Some(Box::default());
        });
        Ok(self.entries.iter().fold(drawn, |pending, part| {
            let logins = part.requests.iter().flat_map(ShareRequest::logins).collect::<Vec<_>>();
            draw_credentials(pending, part.source.name(), logins.iter().map(|(key, kind)| (key.as_str(), *kind)), UnwrapErr(SysRng))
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
        let mut servers = BTreeMap::new();
        let mut volumes = Vec::new();
        let instances = self.entries.iter().map(|part| {
            let (name, category, member) = (part.source.name(), part.source.category, part.source.placed);
            let stored = record.stored(name)?;
            let mut containers = service_containers((category, member), name, ServiceMode::Deployed, &stored.instance.secrets)?;
            let (image, installation) = match &part.installation {
                Some(requested) => {
                    let (unit, invalid) = (self.project.container_name(name), postgres::invalid(name));
                    let installation = if observed.volumes.iter().any(|volume| volume.name == unit) {
                        requested.clone().preserving(stored.instance.postgres.as_deref()).map_err(&invalid)?
                    } else {
                        requested.clone()
                    };
                    let settings = installation.parameters(self.postgres).map_err(invalid)?;
                    servers.insert(unit, postgres::configuration::Server { settings, system: stored.instance.system_identifier, endpoints: postgres::endpoints(stored)? });
                    postgres::configuration::startup(containers.first_mut());
                    (pinned(&installation.image()), Some(installation))
                }
                None => (pinned(member.image()), None),
            };
            volumes.extend(part.volume.as_ref().map(|unit| Volume { instance: name.clone(), unit: unit.clone(), postgres: installation }));
            Ok::<_, DeploymentError>((ServiceInstance { name: name.clone(), image: ImageReference::from(&image), category, member, containers, ports: &stored.instance.ports }, image))
        });
        let (instances, members): (Vec<_>, Vec<_>) = instances.collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
        let mut parts = specs(self.project, instances, declared, daemon, lifetime)?;
        private.inspect(|private| private.publish(&mut parts, self.entries.iter().map(|part| (part.source.name(), part.source.category)), record, &observed));
        let reloads = postgres::configuration::configure(docker, &mut parts, &mut observed, servers, self.bound).await?;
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
        before: impl AsyncFn(&Name, &BTreeSet<String>) -> Result<(), DeploymentError>,
    ) -> Result<(BTreeSet<(Name, String)>, Option<NEVec<DriverError>>), DeploymentError> {
        let before = &before;
        let results = stream::iter(&self.entries)
            .map(async |part| {
                let (name, member) = (part.source.name(), part.source.placed);
                let target = ServiceTarget { docker, project: self.project, stored: record.stored(name)?, bound: self.bound };
                let shares = ServiceShares { requests: &part.requests, overwritable: &self.overwritable };
                let (created, failures) = service!(member, |service| service.reconcile(target, shares, async |created| before(name, created).await).await).ok_or(RecordError::Tenants { member })??;
                Ok::<_, DeploymentError>((created.into_iter().map(|database| (name.clone(), database)).collect::<Vec<_>>(), failures))
            })
            .buffered(self.bound.get())
            .collect::<Vec<_>>()
            .await;
        let (created, failures): (Vec<_>, Vec<_>) = results.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().unzip();
        Ok((created.into_iter().flatten().collect(), NEVec::try_from_vec(failures.into_iter().flatten().collect())))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn request<'definition>(source: &Instance, share: &'definition Share, inputs: &SchemaInputs, transfers: &BTreeMap<&Owner, usize>) -> Result<ShareRequest<'definition>, DriverError> {
    let (instance, owner) = (source.name(), &share.owner);
    match &share.kind {
        ShareKind::Database { structure, queues, streams, .. } => {
            let captured = || inputs.get(instance, owner).cloned().ok_or_else(|| std::io::Error::other(format!("no matching captured schema for {owner} on {instance}")));
            let (definitions, producers) = queue_definitions(queues, streams);
            let queued = QueueRequest { definitions, relay_targets: transfers.get(owner).copied().unwrap_or_default(), producers };
            Ok(ShareRequest { share, schema: structure.as_ref().map(|_| captured()).transpose()?, queues: queued })
        }
        ShareKind::Identity(_) => Err(DriverError::Unshared { owner: owner.clone(), category: source.category }),
        ShareKind::Bucket(_) | ShareKind::Prefix => Ok(ShareRequest { share, schema: None, queues: QueueRequest::default() }),
    }
}

pub(crate) fn service_containers(
    (category, member): (ServiceKind, Member),
    instance: &Name,
    mode: ServiceMode,
    secrets: &BTreeMap<Generated, SecretString>,
) -> Result<NEVec<ServiceContainer>, DeploymentError> {
    let required = requirements(category, member).ok_or(DeploymentError::Formless { category, member })?;
    let undrawn = required.secrets.iter().filter(|secret| !secrets.contains_key(secret)).copied().collect();
    NEVec::try_from_vec(undrawn).map_or(Ok(()), |missing| Err(DeploymentError::Undrawn { instance: instance.clone(), secrets: missing }))?;
    let request = ContainerRequest { instance, category, mode, secrets };
    let containers = service!(member, |service| service.containers(request)).ok_or(DeploymentError::Formless { category, member })?;
    Ok(containers.into_nonempty_iter().map(|container| ServiceContainer { volume: container.volume.filter(|_| mode == ServiceMode::Deployed), ..container }).collect())
}

pub(crate) fn readiness(member: Member) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> { service!(member, |service| service.readiness()).unwrap_or_default() }

pub(crate) fn raised<E>(failures: NEVec<E>) -> NEVec<DriverError>
where DriverError: From<E> {
    failures.into_nonempty_iter().map(DriverError::from).collect()
}

pub(crate) fn serving(record: &Record) -> BTreeMap<Name, Serving<'_>> {
    let instances = record.instances.iter().map(|(instance, kept)| {
        let credentials = kept.shares.iter().map(|(spelling, share)| {
            let credential = match share {
                ShareCredentials::Login { password } => Credential::Password(password),
                ShareCredentials::Key { id, secret } => Credential::Key { id, secret },
            };
            (spelling.as_str(), credential)
        });
        (instance.clone(), Serving { endpoint: ServiceEndpoint::Machine(&kept.ports), credentials: credentials.collect() })
    });
    instances.collect()
}
