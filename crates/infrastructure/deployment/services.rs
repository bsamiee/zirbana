use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::{Arc, Mutex, PoisonError};

use bollard::models::Volume;
use enum_dispatch::enum_dispatch;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use zirbana::app::process::{Probe, Ready, Restart, Start, Supervision};
use zirbana::container::Container;
use zirbana::errors::{Site, Subject};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::resource::postgres::Setting;
use zirbana_docker::containers::is_running;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_placement::catalog::{Generated, Requirements, Routing, ServiceEngine, interface, ports, requirements};
use zirbana_placement::connection::{Bindings, Credential, ServiceEndpoint, Serving};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::docker;
use zirbana_postgres::installation::Installation;
use zirbana_registry::PinnedImage;

use self::containers::{Definition, ServiceContainer, ServiceInstance, ServiceLifetime, specs};
use self::ports::{Operations, ServiceVolume};
use self::postgres::queues::{QueueRequest, roles};
use self::postgres::schemas::{SchemaInput, SchemaInputs};
use self::postgres::{DatabaseRequest, InstalledServer};
use crate::containers::{pinned, planned};
use crate::host::Host;
use crate::ingress::ContainerScope;
use crate::record::{self, CredentialKind, CredentialRequest, InstanceRecord, Record, ShareCredentials, Unrecorded, draw_credentials, draw_secrets};
use crate::state::Claim;
use crate::worker::{draining_receivers, exchanges};
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod containers;
pub(crate) mod ports;
pub(crate) mod postgres;
pub(crate) mod seaweedfs;
pub(crate) mod traefik;
pub(crate) mod valkey;

// --- [TYPES] ---------------------------------------------------------------------------

#[enum_dispatch]
trait Service {
    fn containers(&self, request: ContainerRequest<'_>) -> NEVec<ServiceContainer>;

    fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>>;

    async fn reconcile(&self, target: ServiceTarget<'_>, shares: ServiceShares<'_>) -> Vec<DeploymentError>;
}

#[enum_dispatch(Service)]
enum Provider {
    Valkey(valkey::Valkey),
    Seaweedfs(seaweedfs::Seaweedfs),
    Traefik(traefik::Traefik),
}

fn provider(engine: ServiceEngine) -> Option<Provider> {
    match engine {
        ServiceEngine::Redis | ServiceEngine::Valkey => valkey::engine(engine).map(|engine| valkey::Valkey(engine).into()),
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

    pub(crate) async fn unrecorded(self) -> Result<BTreeSet<String>, DeploymentError> {
        let ownership = self.stored.instance.ownership.as_deref();
        let known = ownership.into_iter().flat_map(|held| held.shares.keys()).map(String::as_str).collect();
        match ownership.map(|held| held.engine) {
            Some(ServiceEngine::Postgres) => Ok(self.postgres()?.other_databases(&known).await?),
            Some(ServiceEngine::Seaweedfs) => seaweedfs::others(self, &known).await,
            Some(ServiceEngine::Redis | ServiceEngine::Valkey) => valkey::others(self, &known).await,
            _ => Err(DeploymentError::Unsupported { target: self.stored.name.clone(), reason: "no question lists what this server holds".to_owned() }),
        }
    }
}

pub(crate) async fn record_unrecorded(docker: &Docker, project: &Project, name: &Name, claim: &Claim, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let (state, unit) = (claim.state(), project.container_name(name));
    let Some((server, volume)) = docker.container(&unit).await?.filter(is_running).zip(docker.volume(&unit).await?) else { return Ok(()) };
    let answered = ServiceTarget { docker, project, stored: state.services.stored(name)?, bound }.unrecorded().await;
    let answered = answered.inspect_err(|error| tracing::warn!(instance = %name, error = %Report::new(error), "cannot list what the server holds, so a removal will keep its volume")).ok();
    let unrecorded = answered.zip(record::created(&volume)).map(|(names, volume)| Unrecorded { volume, started: record::started(&server), names });
    let recording = claim.update(|next| {
        next.services.instances.get_mut(name).into_iter().for_each(|held| held.unrecorded.clone_from(&unrecorded));
        Ok(())
    });
    recording.await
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
        let ShareKind::Database { extensions, settings, limits, .. } = &self.share.kind else { return None };
        Some(DatabaseRequest { schema: self.schema.as_deref(), queues: &self.queues, ..DatabaseRequest::new(self.share, (extensions, settings), *limits) })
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
    instances: &'definition [Instance],
    entries: Vec<ServicePlan<'definition>>,
    unselected: BTreeSet<String>,
    overwritable: Vec<(Name, String)>,
    postgres: &'definition BTreeMap<String, Setting>,
}

impl<'definition> Services<'definition> {
    pub(crate) fn resolve(
        project: &'definition Project,
        instances: &'definition [Instance],
        postgres: &'definition BTreeMap<String, Setting>,
        bound: NonZero<usize>,
        inputs: &SchemaInputs,
    ) -> (Self, Vec<(Address, DeploymentError)>) {
        let bindings = Bindings::new(instances);
        let transfers = bindings.transfer_counts();
        let mut failures = Vec::new();
        let entries = instances
            .iter()
            .filter_map(|source| {
                let planned: Result<_, DeploymentError> = try {
                    let (category, engine, instance) = (source.category, source.placed, source.name());
                    let provider = provider(engine);
                    let requirements = requirements(category, engine).filter(|_| provider.is_some() || engine == ServiceEngine::Postgres).ok_or_else(|| unsupported(category, engine))?;
                    let (requests, errors): (Vec<_>, Vec<_>) = source.shares.iter().partition_map(|share| {
                        let requested = request(source, share, inputs, &bindings, transfers.get(&share.owner).copied().unwrap_or_default());
                        requested.map_or_else(|error| Either::Right((share.owner.clone(), error)), Either::Left)
                    });
                    failures.extend(errors);
                    let installation = source.postgres_installation().map_err(postgres::invalid(instance))?;
                    let volume = requirements.volume.map(|_| project.container_name(instance));
                    ServicePlan { provider, requirements, source, volume, installation, requests }
                };
                planned.map_err(|error| failures.push((source.address(), error))).ok()
            })
            .collect::<Vec<_>>();
        let overwritable = instances.iter().filter(|instance| interface(instance.category).routing == Routing::Proxied).flat_map(|instance| {
            instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Bucket(policy) if !policy.lock)).map(|share| (instance.name().clone(), share.object().to_owned()))
        });
        (Self { project, bound, instances, entries, unselected: BTreeSet::new(), overwritable: overwritable.collect(), postgres }, failures)
    }

    pub(crate) fn contents(self, instance: &Name, is_included: impl Fn(&Address) -> bool) -> Self {
        let is_proxied = self.entries.iter().any(|plan| plan.source.name() == instance && interface(plan.source.category).routing == Routing::Proxied);
        let is_kept = |plan: &ServicePlan<'_>| match plan.provider {
            Some(Provider::Traefik(_)) => is_proxied,
            _ => plan.source.name() == instance,
        };
        let entries = self.entries.into_iter().filter(is_kept).collect::<Vec<_>>();
        let unselected = entries.iter().flat_map(|plan| &plan.source.shares).filter(|share| !is_included(&share.owner)).map(|share| share.object().to_owned()).collect();
        Self { entries, unselected, ..self }
    }

    pub(crate) fn shares_a_proxy(&self) -> bool { self.entries.iter().any(|plan| matches!(plan.provider, Some(Provider::Traefik(_)))) }

    pub(crate) fn address(&self, instance: &Name) -> Address {
        self.entries.iter().find(|plan| plan.source.name() == instance).map_or_else(|| Segment::Instance(instance.clone()).into(), |plan| plan.source.address())
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &Name> { self.entries.iter().map(|plan| plan.source.name()) }

    pub(crate) fn volumes(&self) -> impl Iterator<Item = &Name> { self.entries.iter().filter(|plan| plan.volume.is_some()).map(|plan| plan.source.name()) }

    pub(crate) fn ports(&self) -> impl Iterator<Item = (&Name, NonZero<u16>)> { self.entries.iter().flat_map(|plan| ports(plan.source.placed).iter().map(|&port| (plan.source.name(), port))) }

    pub(crate) fn reserved_ports(&self) -> BTreeSet<NonZero<u16>> { self.entries.iter().filter(|plan| plan.source.placed == ServiceEngine::Traefik).flat_map(|_| traefik::RESERVED_PORTS).collect() }

    pub(crate) fn credentials(&self, previous: Record, observed: &Observation) -> (Record, Vec<(Address, DeploymentError)>) {
        let volumes = observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect::<BTreeMap<_, _>>();
        let claimed = volumes.keys().map(|volume| (*volume).to_owned()).collect();
        let default = |source: &Instance| zirbana_placement::catalog::instance(source.category);
        let unclaimed = |source: &Instance| !previous.instances.contains_key(&default(source));
        let displaced = self.entries.iter().filter(|plan| plan.volume.is_some() && default(plan.source) != *plan.source.name() && unclaimed(plan.source)).map(|plan| plan.source.name().clone());
        let displaced = displaced.collect::<BTreeSet<_>>();
        self.entries.iter().fold((previous, Vec::new()), |(held, mut failures), plan| match self.drawn(plan, &held, (&volumes, &claimed), displaced.contains(plan.source.name())) {
            Ok(drawn) => (drawn, failures),
            Err(error) => {
                failures.push((plan.source.address(), error.into()));
                (held, failures)
            }
        })
    }

    fn drawn(&self, plan: &ServicePlan<'_>, held: &Record, (volumes, claimed): (&BTreeMap<&str, &Volume>, &BTreeSet<String>), is_displaced: bool) -> Result<Record, RecordError> {
        let (instance, volume) = (plan.source.name(), plan.volume.as_deref());
        let former = self.project.container_name(zirbana_placement::catalog::instance(plan.source.category));
        let displaced = (is_displaced && volumes.contains_key(former.as_str()))
            .then(|| format!("existing state or volume `{former}` may hold data for `{instance}`. Move that data explicitly before creating a new instance"));
        let replaced = volume.and_then(|volume| held.instances.get(instance)?.volume_conflict(volume, volumes.get(volume).copied()));
        RecordError::retained(displaced.into_iter().chain(replaced))?;
        let wanted = CredentialRequest { instance: instance.clone(), volume, secrets: plan.requirements.secrets };
        let mut drawn = draw_secrets(held.clone(), core::slice::from_ref(&wanted), claimed, UnwrapErr(SysRng))?;
        if plan.installation.is_some() && volume.is_some_and(|volume| !volumes.contains_key(volume)) {
            drawn.instances.entry(instance.clone()).or_default().postgres = Some(Box::default());
        }
        let logins = plan.requests.iter().flat_map(ShareRequest::logins).collect::<Vec<_>>();
        Ok(draw_credentials(drawn, instance, logins.iter().map(|(key, kind)| (key.as_str(), *kind)), UnwrapErr(SysRng)))
    }

    pub(crate) async fn changes(
        &self,
        (record, refused): (&Record, Vec<(Address, DeploymentError)>),
        (host, docker, daemon): (&Host, &Docker, &Daemon),
        (declared, ingress, private): (&[Container<Supervision<Start, Restart, NonZero<u16>>>], Option<ContainerScope<'_>>, Option<&crate::network::connectivity::Publications>),
        mut observed: Observation,
        lifetime: ServiceLifetime<'_>,
        images: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
    ) -> Result<Operations, DeploymentError> {
        let servers = self.entries.iter().filter(|plan| plan.installation.is_some()).count();
        let memory = (ingress.and_then(|_| u64::try_from(daemon.info.mem_total?).ok()), servers);
        let mut postgres = BTreeMap::new();
        let mut volumes = Vec::new();
        let standing = self.entries.iter().filter(|plan| refused.iter().all(|(owner, _)| *owner != plan.source.address()));
        let describing = standing.map(|plan| {
            let described: Result<_, DeploymentError> = try {
                let (name, category, engine) = (plan.source.name(), plan.source.category, plan.source.placed);
                let stored = record.stored(name).map_err(DeploymentError::from)?;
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
                        let server = ServiceTarget { docker, project: self.project, stored, bound: self.bound }.postgres().map_err(DeploymentError::from)?;
                        let (image, containers) = (installed.image.clone(), server.containers(&installed.configuration()).map_err(DeploymentError::from)?);
                        postgres.insert(unit, (name, server, installed));
                        (image, Some(installation), Definition::Specified(containers))
                    }
                    (None, Some(provider)) => (pinned(engine.image()), None, Definition::Described(provider.containers(ContainerRequest { category, secrets: &stored.instance.secrets }))),
                    (None, None) => Err(unsupported(category, engine))?,
                };
                volumes.extend(plan.volume.as_ref().map(|unit| ServiceVolume { instance: name.clone(), unit: unit.clone(), postgres: installation }));
                (plan, ServiceInstance { name: name.clone(), image, category, engine, containers, ports: &stored.instance.ports })
            };
            described.map_err(|error| Box::new((plan.source.address(), error)))
        });
        let (described, undescribed): (Vec<_>, Vec<_>) = describing.partition_result();
        let (entries, instances): (Vec<_>, Vec<_>) = described.into_iter().unzip();
        let mut unread = refused.into_iter().chain(undescribed.into_iter().map(|undescribed| *undescribed)).collect::<Vec<_>>();
        let mut parts = specs(self.project, instances, declared, daemon, lifetime)?;
        private.inspect(|private| private.publish(&mut parts, entries.iter().map(|plan| (plan.source.name(), plan.source.category)), record, &observed));
        let live = &observed;
        let pending = stream::iter(parts.iter().filter_map(|group| Some((group.first(), postgres.get(&group.first().name)?))))
            .map(async |(spec, (name, server, installed))| {
                let restarts = server.needs_restart(spec, &installed.configuration(), live).await;
                restarts.map_err(|error| (self.address(name), DeploymentError::from(error)))
            })
            .buffered(self.bound.get())
            .collect::<Vec<_>>()
            .await;
        let (restarts, unanswered): (Vec<_>, Vec<_>) = pending.into_iter().partition_result();
        unread.extend(unanswered);
        observed.pending_restart.extend(restarts.into_iter().flatten());
        observed.serving.extend(ingress.and_then(|scope| scope.retained).into_iter().flatten().cloned());
        let (plan, unspecified) = planned(self.project, (declared, ingress), &parts, &observed, (host, docker, daemon), lifetime, images).await?;
        unread.extend(unspecified);
        let services = iter::zip(entries, &parts).flat_map(|(entry, set)| {
            let front = self.project.container_name(entry.source.name());
            set.iter().flat_map(|spec| [spec.name.clone(), spec.image.reference.clone()]).chain([front]).map(|unit| (unit, entry.source.address()))
        });
        let containers = declared.iter().map(|container| (self.project.container_name(container.id.name()), Address::from(&container.id)));
        let installed = postgres.into_values().map(|(name, _, installed)| (name.clone(), installed));
        Ok(Operations {
            plan,
            servers: installed.collect(),
            volumes,
            instances: self.entries.iter().map(|entry| (entry.source.name().clone(), entry.source.address())).collect(),
            units: services.chain(containers).collect(),
            unread,
        })
    }

    pub(crate) async fn reconcile(
        &self,
        docker: &Docker,
        record: &Record,
        retires: bool,
        before: impl AsyncFn(&Name, &BTreeSet<String>) -> Result<(), DeploymentError>,
        settled: impl AsyncFn((&Name, &str), &Address, Result<(), DeploymentError>),
    ) -> Result<Vec<(Address, DeploymentError)>, DeploymentError> {
        let kept = self.entries.iter().filter(|_| !retires).fold(record.clone(), |mut kept, plan| {
            let wanted = plan.requests.iter().flat_map(ShareRequest::logins).map(|(login, _)| login).collect::<BTreeSet<_>>();
            kept.instances.entry(plan.source.name().clone()).and_modify(|held| held.shares.retain(|login, _| wanted.contains(login)));
            kept
        });
        let is_exchanging = self.entries.iter().any(|plan| exchanges(plan.source, record));
        let is_own = |instance: &Instance| self.entries.iter().any(|plan| plan.source.name() == instance.name());
        let consulted = self.instances.iter().filter(|instance| is_own(instance) || is_exchanging && exchanges(*instance, record));
        let draining = &draining_receivers((docker, self.project), consulted, record, self.bound).await?;
        let (empty, before, settled) = (&BTreeSet::new(), &before, &settled);
        let mut failures = Vec::new();
        let mut proxies = Vec::new();
        for plan in self.entries.iter().filter(|plan| matches!(plan.provider, Some(Provider::Traefik(_)))) {
            let target = ServiceTarget { docker, project: self.project, stored: kept.stored(plan.source.name())?, bound: self.bound };
            match traefik::tighten_buckets(target, &self.overwritable).await {
                Ok(retained) => proxies.push((plan, target, retained)),
                Err(error) => failures.push((plan.source.address(), error)),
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
                let target = ServiceTarget { docker, project: self.project, stored: kept.stored(name)?, bound: self.bound };
                let errors = match &plan.provider {
                    Some(provider) => provider.reconcile(target, ServiceShares { requests: &plan.requests, overwritable: &[] }).await,
                    None => {
                        let databases = plan.requests.iter().filter_map(ShareRequest::database).collect::<Vec<_>>();
                        let undeclared = Mutex::new(Vec::new());
                        let finished = async |database: &str, result: Result<(), DeploymentError>| match plan.requests.iter().find(|request| request.share.object() == database) {
                            Some(request) => settled((name, database), &request.share.owner, result).await,
                            None => undeclared.lock().unwrap_or_else(PoisonError::into_inner).extend(result.err()),
                        };
                        let reconciled = postgres::reconcile(target, (&databases, &self.unselected), draining.get(name).unwrap_or(empty), async |created| before(name, created).await, finished).await;
                        let left = DeploymentError::contained(reconciled)?.unwrap_or_else(|error| vec![error]);
                        left.into_iter().chain(undeclared.into_inner().unwrap_or_else(PoisonError::into_inner)).collect()
                    }
                };
                Ok::<_, DeploymentError>((plan, errors))
            })
            .buffered(self.bound.get())
            .collect::<Vec<_>>()
            .await;
        let mut ready = BTreeSet::new();
        for result in results {
            let (plan, errors) = result?;
            ready.extend(errors.is_empty().then_some(plan.source.name()));
            failures.extend(errors.into_iter().map(|error| (plan.source.address(), error)));
        }
        for (plan, target, retained) in proxies {
            let enabled = self.overwritable.iter().filter(|entry| ready.contains(&entry.0) || retained.contains(entry)).cloned().collect::<Vec<_>>();
            if enabled.len() == retained.len() {
                continue;
            }
            let reconciling = plan.provider.as_ref().map(|provider| provider.reconcile(target, ServiceShares { requests: &plan.requests, overwritable: &enabled }));
            failures.extend(OptionFuture::from(reconciling).await.into_iter().flatten().map(|error| (plan.source.address(), error)));
        }
        Ok(failures)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn request<'definition>(
    source: &Instance,
    share: &'definition Share,
    inputs: &SchemaInputs,
    bindings: &Bindings<'_, ServiceEngine>,
    relay_targets: usize,
) -> Result<ShareRequest<'definition>, DeploymentError> {
    let (instance, owner) = (source.name(), &share.owner);
    match &share.kind {
        ShareKind::Database { structure, queues, streams, .. } => {
            let captured = |requested| inputs.get(instance, owner, requested).ok_or_else(|| std::io::Error::other(format!("no matching captured schema for {owner} on {instance}")));
            let queued = QueueRequest::resolve(&share.native_name, queues, streams, bindings, relay_targets)?;
            Ok(ShareRequest { share, schema: structure.as_ref().map(captured).transpose()?, queues: queued })
        }
        ShareKind::Identity(_) => Err(Site::from(owner.clone()).refuse(format!("requests a {}, which this engine cannot provision", source.category)).into()),
        ShareKind::Bucket(_) | ShareKind::Prefix => Ok(ShareRequest { share, schema: None, queues: QueueRequest::default() }),
    }
}

fn unsupported(category: ServiceKind, engine: ServiceEngine) -> DeploymentError { Site::from(Subject::Backend).refuse(format!("cannot run {engine} on a machine for {category}")).into() }

pub(crate) fn readiness(engine: ServiceEngine) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> {
    match engine {
        ServiceEngine::Postgres => ports(engine).iter().map(|&port| (port, Ready::Probe { probe: Probe::Exec(docker::readiness(port)), .. })).collect(),
        _ => provider(engine).map_or_else(BTreeMap::new, |service| service.readiness()),
    }
}

pub(crate) async fn record_instance(claim: &Claim, name: &Name, held: &record::Instance) -> Result<(), DeploymentError> {
    claim
        .update(|state| {
            state.services.instances.insert(name.clone(), held.clone());
            Ok(())
        })
        .await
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
