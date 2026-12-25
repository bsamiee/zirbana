use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use bollard::models::Volume;
use futures::{StreamExt, stream};
use itertools::Itertools;
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use zirbana::app::process::{Probe, Ready};
use zirbana::errors::{Site, Subject};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::resource::postgres::Setting;
use zirbana_docker::containers::is_running;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::{Generated, Requirements, Routing, ServiceEngine, interface, ports, requirements};
use zirbana_placement::connection::{Bindings, Credential, ServiceEndpoint, Serving};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_postgres::installation::Installation;
use zirbana_postgres::{Server, docker};
use zirbana_registry::PinnedImage;
use zirbana_valkey::container::Engine;
use self::containers::{Definition, ServiceContainer, ServiceInstance, specs};
use self::ports::{Installing, Operations};
use self::postgres::queues::{QueueRequest, roles};
use self::postgres::schemas::{SchemaInput, SchemaInputs};
use self::postgres::{DatabaseRequest, InstalledServer};
use crate::containers::{ContainerHost, pinned, planned};
use crate::record::{CredentialKind, CredentialRequest, InstanceRecord, Record, ShareCredentials, draw_credentials, draw_secrets};
use std::error::Report;
use crate::record::{self, CredentialKind, CredentialRequest, InstanceRecord, Record, ShareCredentials, Unrecorded, draw_credentials, draw_secrets};
use crate::worker::{draining_receivers, exchanges};
use crate::{DeploymentError, FailureClass, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod containers;
pub(crate) mod ports;
pub(crate) mod postgres;
pub(crate) mod seaweedfs;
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

struct ShareRequest<'definition> {
    share: &'definition Share,
    schema: Option<Arc<SchemaInput>>,
    queues: QueueRequest,
}

impl<'definition> ShareRequest<'definition> {
    fn new(source: &Instance, share: &'definition Share, inputs: &SchemaInputs, bindings: &Bindings<'_, ServiceEngine>, relay_targets: usize) -> Result<Self, DeploymentError> {
        let (instance, owner) = (source.name(), &share.owner);
        match &share.kind {
            ShareKind::Database { structure, queues, streams, .. } => {
                let captured = |requested| inputs.get(instance, owner, requested).ok_or_else(|| std::io::Error::other(format!("no matching captured schema for {owner} on {instance}")));
                let queued = QueueRequest::resolve(&share.native_name, queues, streams, bindings, relay_targets)?;
                Ok(Self { share, schema: structure.as_ref().map(captured).transpose()?, queues: queued })
            }
            ShareKind::Identity(_) => Err(Site::from(owner.clone()).refuse(format!("requests a {}, which this engine cannot provision", source.category)).into()),
            ShareKind::Bucket(_) | ShareKind::Prefix => Ok(Self { share, schema: None, queues: QueueRequest::default() }),
        }
    }

    fn database(&self) -> Option<DatabaseRequest<'_>> {
        let ShareKind::Database { extensions, settings, limits, .. } = &self.share.kind else { return None };
        Some(DatabaseRequest { schema: self.schema.as_deref(), queues: &self.queues, ..DatabaseRequest::new(self.share, (extensions, settings), *limits) })
    }

    fn logins(&self) -> impl Iterator<Item = (String, CredentialKind)> {
        let native_name = &self.share.native_name;
        let owner = if matches!(self.share.kind, ShareKind::Bucket(_)) { CredentialKind::Key } else { CredentialKind::Login };
        let reader = matches!(self.share.kind, ShareKind::Database { .. }).then_some(EngineRole::Reader);
        let migrator = self.schema.as_ref().map(|_| EngineRole::Migrator);
        let generated = reader.into_iter().chain(migrator).map(|role| engine_role(native_name, role)).chain(roles(self.share));
        iter::once((native_name.clone(), owner)).chain(generated.map(|role| (role, CredentialKind::Login)))
    }
}

struct ServicePlan<'definition> {
    source: &'definition Instance,
    requirements: Requirements,
    volume: Option<String>,
    installation: Option<Installation>,
    requests: Vec<ShareRequest<'definition>>,
}

impl ServicePlan<'_> {
    fn is_proxy(&self) -> bool { self.source.placed == ServiceEngine::Traefik }
}

struct Described<'run> {
    plan: &'run ServicePlan<'run>,
    installing: Installing,
    server: Option<Server<'run>>,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENGINES]

fn container(engine: ServiceEngine, category: ServiceKind, secrets: &BTreeMap<Generated, SecretString>) -> Option<ServiceContainer> {
    match engine {
        ServiceEngine::Redis => Some(valkey::container(Engine::Redis, category, secrets)),
        ServiceEngine::Valkey => Some(valkey::container(Engine::Valkey, category, secrets)),
        ServiceEngine::Seaweedfs => Some(seaweedfs::container(secrets)),
        ServiceEngine::Traefik => Some(traefik::container()),
        ServiceEngine::Cloudflared | ServiceEngine::Postgres | ServiceEngine::Rustfs | ServiceEngine::Zitadel => None,
    }
}

pub(crate) fn readiness(engine: ServiceEngine) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> {
    match engine {
        ServiceEngine::Postgres => ports(engine).iter().map(|&port| (port, Ready::Probe { probe: Probe::Exec(docker::readiness(port)), .. })).collect(),
        ServiceEngine::Redis => BTreeMap::from([valkey::ready(Engine::Redis)]),
        ServiceEngine::Valkey => BTreeMap::from([valkey::ready(Engine::Valkey)]),
        ServiceEngine::Seaweedfs => BTreeMap::from([seaweedfs::READY]),
        ServiceEngine::Traefik => BTreeMap::from([traefik::READY]),
        ServiceEngine::Cloudflared | ServiceEngine::Rustfs | ServiceEngine::Zitadel => BTreeMap::new(),
    }
}

fn unsupported(source: &Instance) -> DeploymentError { Site::from(Subject::Backend).refuse(format!("cannot run {} on a machine for {}", source.placed, source.category)).into() }

// --- [RESOLUTION]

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
        let resolved = instances.iter().map(|source| {
            let targets = |share: &Share| transfers.get(&share.owner).copied().unwrap_or_default();
            let requested = source.shares.iter().map(|share| ShareRequest::new(source, share, inputs, &bindings, targets(share)).map_err(|error| Box::new((share.owner.clone(), error))));
            let (requests, refused): (Vec<_>, Vec<_>) = requested.partition_result();
            let is_run = matches!(source.placed, ServiceEngine::Postgres | ServiceEngine::Redis | ServiceEngine::Valkey | ServiceEngine::Seaweedfs | ServiceEngine::Traefik);
            let requirements = requirements(source.category, source.placed).filter(|_| is_run).ok_or_else(|| unsupported(source));
            let plan = requirements.and_then(|requirements| {
                let installation = source.postgres_installation().map_err(postgres::invalid(source.name()))?;
                let volume = requirements.volume.map(|_| project.container_name(source.name()));
                Ok(ServicePlan { source, requirements, volume, installation, requests })
            });
            (plan.map_err(|error| Box::new((source.address(), error))), refused)
        });
        let (plans, refused): (Vec<_>, Vec<_>) = resolved.unzip();
        let (entries, unplanned): (Vec<_>, Vec<_>) = plans.into_iter().partition_result();
        let proxied = instances.iter().filter(|instance| interface(instance.category).routing == Routing::Proxied);
        let overwritable = proxied.flat_map(|instance| {
            let shares = instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Bucket(policy) if !policy.lock));
            shares.map(|share| (instance.name().clone(), share.object().to_owned()))
        });
        let failures = refused.into_iter().flatten().chain(unplanned).map(|failure| *failure).collect();
        (Self { project, bound, instances, entries, unselected: BTreeSet::new(), overwritable: overwritable.collect(), postgres }, failures)
    }

    pub(crate) fn contents(self, instance: &Name, is_included: impl Fn(&Address) -> bool) -> Self {
        let is_proxied = self.entries.iter().any(|plan| plan.source.name() == instance && interface(plan.source.category).routing == Routing::Proxied);
        let entries = self.entries.into_iter().filter(|plan| if plan.is_proxy() { is_proxied } else { plan.source.name() == instance }).collect::<Vec<_>>();
        let unselected = entries.iter().flat_map(|plan| &plan.source.shares).filter(|share| !is_included(&share.owner)).map(|share| share.object().to_owned()).collect();
        Self { entries, unselected, ..self }
    }

    pub(crate) fn shares_a_proxy(&self) -> bool { self.entries.iter().any(ServicePlan::is_proxy) }

    pub(crate) fn address(&self, instance: &Name) -> Address {
        self.entries.iter().find(|plan| plan.source.name() == instance).map_or_else(|| Segment::Instance(instance.clone()).into(), |plan| plan.source.address())
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &Name> { self.entries.iter().map(|plan| plan.source.name()) }

    pub(crate) fn volumes(&self) -> impl Iterator<Item = &Name> { self.entries.iter().filter(|plan| plan.volume.is_some()).map(|plan| plan.source.name()) }

    pub(crate) fn ports(&self) -> impl Iterator<Item = (&Name, NonZero<u16>)> { self.entries.iter().flat_map(|plan| ports(plan.source.placed).iter().map(|&port| (plan.source.name(), port))) }

    pub(crate) fn reserved_ports(&self) -> BTreeSet<NonZero<u16>> { self.entries.iter().filter(|plan| plan.is_proxy()).flat_map(|_| traefik::RESERVED_PORTS).collect() }

    // --- [CREDENTIALS]

    pub(crate) fn credentials(&self, previous: Record, observed: &Observation) -> (Record, Vec<(Address, DeploymentError)>) {
        let volumes = observed.volumes.iter().map(|volume| (volume.name.as_str(), volume)).collect::<BTreeMap<_, _>>();
        let claimed = volumes.keys().map(|volume| (*volume).to_owned()).collect();
        let default = |source: &Instance| zirbana_placement::catalog::instance(source.category);
        let is_displaced = |plan: &&ServicePlan<'_>| {
            let former = default(plan.source);
            plan.volume.is_some() && former != *plan.source.name() && !previous.instances.contains_key(&former) && volumes.contains_key(self.project.container_name(&former).as_str())
        };
        let displaced = self.entries.iter().filter(is_displaced).map(|plan| (plan.source.name().clone(), self.project.container_name(default(plan.source)))).collect::<BTreeMap<_, _>>();
        self.entries.iter().fold((previous, Vec::new()), |(held, mut failures), plan| match Self::drawn(plan, &held, &volumes, &claimed, displaced.get(plan.source.name())) {
            Ok(drawn) => (drawn, failures),
            Err(error) => {
                failures.push((plan.source.address(), error.into()));
                (held, failures)
            }
        })
    }

    fn drawn(plan: &ServicePlan<'_>, held: &Record, volumes: &BTreeMap<&str, &Volume>, claimed: &BTreeSet<String>, former: Option<&String>) -> Result<Record, RecordError> {
        let (instance, volume) = (plan.source.name(), plan.volume.as_deref());
        let displaced = former.map(|former| format!("existing state or volume `{former}` may hold data for `{instance}`. Move that data explicitly before creating a new instance"));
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

    // --- [CHANGES]

    fn described<'run>(
        &'run self,
        plan: &'run ServicePlan<'run>,
        record: &'run Record,
        host: &ContainerHost<'run>,
        observed: &Observation,
    ) -> Result<(Described<'run>, ServiceInstance<'run>), DeploymentError> {
        let (source, name) = (plan.source, plan.source.name());
        let stored = record.stored(name)?;
        let undrawn = plan.requirements.secrets.iter().filter(|secret| !stored.instance.secrets.contains_key(secret)).join(", ");
        undrawn.is_empty().ok_or_else(|| DeploymentError::foreign(FailureClass::Defect, RecordError::Missing { instance: name.clone(), field: undrawn }))?;
        let (image, containers, server, installed, installation) = match &plan.installation {
            None => {
                let container = container(source.placed, source.category, &stored.instance.secrets).ok_or_else(|| unsupported(source))?;
                (pinned(source.placed.image()), Definition::Described(Box::new(container)), None, None, None)
            }
            Some(requested) => {
                let is_held = plan.volume.as_ref().is_some_and(|unit| observed.volumes.iter().any(|volume| volume.name == *unit));
                let preserved = if is_held { requested.clone().preserving(stored.instance.postgres.as_deref()) } else { Ok(requested.clone()) };
                let installation = preserved.map_err(postgres::invalid(name))?;
                let servers = self.entries.iter().filter(|other| other.installation.is_some()).count();
                let memory = host.ingress.and_then(|_| u64::try_from(host.daemon.info.mem_total?).ok());
                let installed = InstalledServer::new(&installation, self.postgres, (memory, servers)).map_err(postgres::invalid(name))?;
                let server = ServiceTarget { docker: host.docker, project: self.project, stored, bound: self.bound }.postgres()?;
                let containers = Definition::Specified(server.containers(&installed.configuration())?);
                (installed.image.clone(), containers, Some(server), Some(installed), Some(installation))
            }
        };
        let instance = ServiceInstance { name: name.clone(), image, category: source.category, engine: source.placed, volume: plan.requirements.volume, containers, ports: &stored.instance.ports };
        let installing = Installing { name: name.clone(), server: installed, volume: plan.volume.clone().map(|unit| (unit, installation)) };
        Ok((Described { plan, installing, server }, instance))
    }

    pub(crate) async fn changes(
        &self,
        host: &ContainerHost<'_>,
        record: &Record,
        refused: Vec<(Address, DeploymentError)>,
        observed: Observation,
        images: impl Fn(&Reference) -> Result<PinnedImage, DeploymentError>,
    ) -> Result<Operations, DeploymentError> {
        let is_accepted = |plan: &&ServicePlan<'_>| refused.iter().all(|(owner, _)| *owner != plan.source.address());
        let describing = self.entries.iter().filter(is_accepted).map(|plan| self.described(plan, record, host, &observed).map_err(|error| Box::new((plan.source.address(), error))));
        let (described, undescribed): (Vec<_>, Vec<_>) = describing.partition_result();
        let (entries, instances): (Vec<_>, Vec<_>) = described.into_iter().unzip();
        let mut parts = specs(self.project, instances, host.declared, host.daemon.gateway, host.lifetime)?;
        host.private.inspect(|private| private.publish(&mut parts, entries.iter().map(|entry| (entry.plan.source.name(), entry.plan.source.category)), record, &observed));
        let live = &observed;
        let servers = iter::zip(&entries, &parts).filter_map(|(entry, set)| Some((entry, entry.server.as_ref()?, entry.installing.server.as_ref()?, set.first())));
        let pending = stream::iter(servers).map(async |(entry, server, installed, spec)| {
            let restarts = server.needs_restart(spec, &installed.configuration(), live).await;
            restarts.map_err(|error| Box::new((entry.plan.source.address(), DeploymentError::from(error))))
        });
        let (restarts, unanswered): (Vec<_>, Vec<_>) = pending.buffered(self.bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
        let retained = host.ingress.and_then(|scope| scope.retained).into_iter().flatten().cloned();
        let observed = Observation {
            pending_restart: observed.pending_restart.into_iter().chain(restarts.into_iter().flatten()).collect(),
            serving: observed.serving.into_iter().chain(retained).collect(),
            ..observed
        };
        let (plan, unspecified) = planned(self.project, host, &parts, &observed, images).await?;
        let services = iter::zip(&entries, &parts).flat_map(|(entry, set)| {
            let (address, front) = (entry.plan.source.address(), self.project.container_name(entry.plan.source.name()));
            set.iter().flat_map(|spec| [spec.name.clone(), spec.image.reference.clone()]).chain([front]).map(move |unit| (unit, address.clone())).collect::<Vec<_>>()
        });
        let containers = host.declared.iter().map(|container| (self.project.container_name(container.id.name()), Address::from(&container.id)));
        let units = services.chain(containers).collect();
        let unchanged = self.entries.iter().map(|entry| (entry.source.address(), Installing { name: entry.source.name().clone(), server: None, volume: None }));
        let failures = undescribed.into_iter().chain(unanswered).map(|failure| *failure);
        Ok(Operations {
            plan,
            instances: unchanged.chain(entries.into_iter().map(|entry| (entry.plan.source.address(), entry.installing))).collect(),
            units,
            unread: refused.into_iter().chain(failures).chain(unspecified).collect(),
        })
    }

    // --- [CONTENTS]

    pub(crate) async fn reconcile(
        &self,
        docker: &Docker,
        record: &Record,
        retires: bool,
        before: impl AsyncFn(&Name, &BTreeSet<String>) -> Result<(), DeploymentError>,
        settled: impl Fn(&Address, Result<(), DeploymentError>),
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
        let targets = self.entries.iter().map(|plan| Ok((plan, ServiceTarget { docker, project: self.project, stored: kept.stored(plan.source.name())?, bound: self.bound })));
        let (proxies, stores): (Vec<_>, Vec<_>) = targets.collect::<Result<Vec<_>, DeploymentError>>()?.into_iter().partition(|(plan, _)| plan.is_proxy());
        let tightening = stream::iter(proxies).then(async |(plan, target)| match traefik::tighten_buckets(target, &self.overwritable).await {
            Ok(retained) => Ok((plan, target, retained)),
            Err(error) => Err((plan.source.address(), error)),
        });
        let (fronts, unfenced): (Vec<_>, Vec<_>) = tightening.collect::<Vec<_>>().await.into_iter().partition_result();
        let independent = stores.into_iter().filter(|(plan, _)| unfenced.is_empty() || plan.source.placed != ServiceEngine::Seaweedfs);
        let (before, settled) = (&before, &settled);
        let reconciling = stream::iter(independent).map(async |(plan, target)| {
            let reconciled = match plan.source.placed {
                ServiceEngine::Redis | ServiceEngine::Valkey => valkey::reconcile(target, &plan.requests).await,
                ServiceEngine::Seaweedfs => seaweedfs::reconcile(target, &plan.requests).await,
                ServiceEngine::Postgres => self.databases(plan, target, draining.get(plan.source.name()), before, settled).await,
                ServiceEngine::Traefik | ServiceEngine::Cloudflared | ServiceEngine::Rustfs | ServiceEngine::Zitadel => Ok(Vec::new()),
            };
            Ok::<_, DeploymentError>((plan, DeploymentError::contained(reconciled)?.unwrap_or_else(|error| vec![error])))
        });
        let reconciled = reconciling.buffered(self.bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let ready = reconciled.iter().filter(|(_, errors)| errors.is_empty()).map(|(plan, _)| plan.source.name()).collect::<BTreeSet<_>>();
        let opening = stream::iter(fronts).filter_map(async |(plan, target, retained)| {
            let enabled = self.overwritable.iter().filter(|entry| ready.contains(&entry.0) || retained.contains(entry)).collect::<Vec<_>>();
            let loading = (enabled.len() != retained.len()).then(|| traefik::load_buckets(target, enabled));
            futures::future::OptionFuture::from(loading).await?.err().map(|error| (plan.source.address(), error))
        });
        let unopened = opening.collect::<Vec<_>>().await;
        let failed = reconciled.into_iter().flat_map(|(plan, errors)| errors.into_iter().map(|error| (plan.source.address(), error)));
        Ok(unfenced.into_iter().chain(failed).chain(unopened).collect())
    }

    async fn databases(
        &self,
        plan: &ServicePlan<'_>,
        target: ServiceTarget<'_>,
        draining: Option<&BTreeSet<String>>,
        before: &impl AsyncFn(&Name, &BTreeSet<String>) -> Result<(), DeploymentError>,
        settled: &impl Fn(&Address, Result<(), DeploymentError>),
    ) -> Result<Vec<DeploymentError>, DeploymentError> {
        let databases = plan.requests.iter().filter_map(ShareRequest::database).collect::<Vec<_>>();
        let undeclared = Mutex::new(Vec::new());
        let finished = async |database: &str, result: Result<(), DeploymentError>| match plan.requests.iter().find(|request| request.share.object() == database) {
            Some(request) => settled(&request.share.owner, result),
            None => undeclared.lock().extend(result.err()),
        };
        let left = postgres::reconcile(target, &databases, &self.unselected, draining, async |created| before(plan.source.name(), created).await, finished).await?;
        Ok(left.into_iter().chain(undeclared.into_inner()).collect())
    }
}

// --- [RECORDS]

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
