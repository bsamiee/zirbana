use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use tokio::sync::Mutex;
use zirbana::app::process::{Probe, Ready};
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Segment};
use zirbana::resource::postgres::Setting;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Project};
use zirbana_object_storage::buckets::BucketSpec;
use zirbana_placement::catalog::{Generated, Requirements, Routing, ServiceEngine, interface, ports, requirements};
use zirbana_placement::connection::{Bindings, Credential, ServiceEndpoint, Serving};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{BucketPolicy, Instance, Share, ShareKind};
use zirbana_postgres::docker;
use zirbana_postgres::installation::Installation;
use zirbana_registry::PinnedImage;
use zirbana_valkey::container::Engine;

use self::containers::{Definition, ServiceContainer, ServiceInstance, specs};
use self::ports::{Installing, Operations};
use self::postgres::queues::{QueueRequest, roles};
use self::postgres::schemas::{SchemaInput, SchemaInputs};
use self::postgres::{DatabaseRequest, InstalledServer, Reconciled};
use crate::application::task::intend_seeds;
use crate::containers::{ContainerHost, pinned, planned};
use crate::record::{CredentialKind, CredentialRequest, InstanceRecord, Record, ShareCredentials, Volumes, draw_credentials, draw_secrets};
use crate::state::Claim;
use crate::worker::transfers;
use crate::{DeploymentError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod containers;
pub(crate) mod ports;
pub(crate) mod postgres;
mod removal;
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

    fn shares<'request>(self, requests: &'request [ShareRequest<'_>]) -> BTreeSet<&'request str>
    where 'target: 'request {
        let unselected = requests.iter().filter(|request| !request.is_selected).map(|request| request.share.native_name.as_str()).collect::<BTreeSet<_>>();
        let known = requests.iter().map(|request| request.share.native_name.as_str()).chain(self.stored.instance.shares.keys().map(String::as_str));
        known.filter(|name| !unselected.contains(name)).collect()
    }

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

struct ShareRequest<'definition> {
    share: &'definition Share,
    is_selected: bool,
    schema: Option<SchemaInput>,
    queues: QueueRequest,
}

impl<'definition> ShareRequest<'definition> {
    fn new(source: &Instance, share: &'definition Share, inputs: &SchemaInputs, bindings: &Bindings<'_, ServiceEngine>) -> Result<Self, DeploymentError> {
        let (instance, owner) = (source.name(), &share.owner);
        match &share.kind {
            ShareKind::Database { structure, queues, streams, .. } => {
                let captured = |requested| inputs.get(instance, owner, requested).ok_or_else(|| std::io::Error::other(format!("no matching captured schema for {owner} on {instance}")));
                let queued = QueueRequest::resolve(&share.native_name, queues, streams, bindings)?;
                Ok(Self { share, is_selected: true, schema: structure.as_ref().map(captured).transpose()?, queues: queued })
            }
            ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_) => Ok(Self { share, is_selected: true, schema: None, queues: QueueRequest::default() }),
        }
    }

    fn database(&self) -> Option<DatabaseRequest<'_>> {
        let ShareKind::Database { extensions, settings, limits, .. } = &self.share.kind else { return None };
        Some(DatabaseRequest { is_selected: self.is_selected, schema: self.schema.as_ref(), queues: &self.queues, ..DatabaseRequest::new(self.share, (extensions, settings), *limits) })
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
    postgres: &'definition BTreeMap<String, Setting>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENGINES]

fn container(engine: ServiceEngine, category: ServiceKind, memory: Option<Size>, secrets: &BTreeMap<Generated, SecretString>) -> Option<ServiceContainer> {
    match engine {
        ServiceEngine::Redis => Some(valkey::container(Engine::Redis, category, memory, secrets)),
        ServiceEngine::Valkey => Some(valkey::container(Engine::Valkey, category, memory, secrets)),
        ServiceEngine::Seaweedfs => Some(seaweedfs::container(memory, secrets)),
        ServiceEngine::Traefik => Some(traefik::container()),
        ServiceEngine::Cloudflared | ServiceEngine::Postgres | ServiceEngine::Rustfs | ServiceEngine::Zitadel => None,
    }
}

pub(crate) fn readiness(engine: ServiceEngine) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> {
    match engine {
        ServiceEngine::Postgres => ports(engine).iter().map(|&port| (port, Ready::Probe { probe: Probe::Exec(docker::readiness(port)), .. })).collect(),
        ServiceEngine::Redis => BTreeMap::from([valkey::ready(Engine::Redis)]),
        ServiceEngine::Valkey => BTreeMap::from([valkey::ready(Engine::Valkey)]),
        ServiceEngine::Seaweedfs => BTreeMap::from([seaweedfs::ready()]),
        ServiceEngine::Traefik => BTreeMap::from([traefik::ready()]),
        ServiceEngine::Cloudflared | ServiceEngine::Rustfs | ServiceEngine::Zitadel => BTreeMap::new(),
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

impl<'definition> Services<'definition> {
    pub(crate) fn resolve(
        project: &'definition Project,
        instances: &'definition [Instance],
        postgres: &'definition BTreeMap<String, Setting>,
        bound: NonZero<usize>,
        inputs: &SchemaInputs,
        memory: impl Fn(&Instance) -> Option<Size>,
    ) -> (Self, Vec<(Address, DeploymentError)>) {
        let bindings = Bindings::new(instances);
        let resolved = instances.iter().map(|source| {
            let (requests, refused) = attributed(source.shares.iter().map(|share| (share.owner.clone(), ShareRequest::new(source, share, inputs, &bindings))));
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

    pub(crate) fn contents(self, instance: &Name, is_included: impl Fn(&Address) -> bool) -> Self {
        let is_proxied = self.entries.iter().any(|plan| plan.source.name() == instance && interface(plan.source.category).routing == Routing::Proxied);
        let consulted = self.entries.into_iter().filter(|plan| if plan.is_proxy() { is_proxied } else { plan.source.name() == instance });
        let selected = |requests: Vec<ShareRequest<'definition>>| requests.into_iter().map(|request| ShareRequest { is_selected: is_included(&request.share.owner), ..request }).collect();
        Self { entries: consulted.map(|plan| ServicePlan { requests: selected(plan.requests), ..plan }).collect(), ..self }
    }

    pub(crate) fn address(&self, instance: &Name) -> Address {
        self.entries.iter().find(|plan| plan.source.name() == instance).map_or_else(|| Segment::Instance(instance.clone()).into(), |plan| plan.source.address())
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &Name> { self.entries.iter().map(|plan| plan.source.name()) }

    pub(crate) fn volumes(&self) -> impl Iterator<Item = &Name> { self.entries.iter().filter(|plan| interface(plan.source.category).keeps_data).map(|plan| plan.source.name()) }

    pub(crate) fn ports(&self) -> impl Iterator<Item = (&Name, NonZero<u16>)> { self.entries.iter().flat_map(|plan| ports(plan.source.placed).iter().map(|&port| (plan.source.name(), port))) }

    pub(crate) fn reserved_ports(&self) -> BTreeSet<NonZero<u16>> { self.entries.iter().filter(|plan| plan.is_proxy()).map(|_| traefik::ADMINISTRATION.port).collect() }

    const fn target<'target>(&'target self, docker: &'target Docker, stored: InstanceRecord<'target>) -> ServiceTarget<'target> {
        ServiceTarget { docker, project: self.project, stored, bound: self.bound }
    }

    // --- [CREDENTIALS]

    pub(crate) fn credentials(&self, mut record: Record, volumes: &Volumes, observed: &Observation) -> (Record, Vec<(Address, DeploymentError)>) {
        let (drawn, failures) = attributed(self.entries.iter().map(|plan| (plan.source.address(), self.drawn(plan, &record, volumes, observed))));
        record.instances.extend(drawn.into_iter().flat_map(|own| own.instances));
        (record, failures)
    }

    fn drawn(&self, plan: &ServicePlan<'_>, record: &Record, volumes: &Volumes, observed: &Observation) -> Result<Record, DeploymentError> {
        let (instance, former) = (plan.source.name(), zirbana_placement::catalog::instance(plan.source.category));
        let (unit, displaced) = (self.project.container_name(instance), self.project.container_name(&former));
        let volume = interface(plan.source.category).keeps_data.then_some(unit.as_str());
        let find = |name: &str| observed.volumes.iter().find(|held| held.name == name);
        let (standing, known) = (volume.and_then(find), record.instances.get_key_value(instance));
        let is_displaced = volume.is_some() && former != *instance && !record.instances.contains_key(&former) && find(&displaced).is_some();
        let displaced = is_displaced.then(|| format!("existing state or volume `{displaced}` may hold data for `{instance}`. Move that data explicitly before creating a new instance"));
        let owner = plan.source.address();
        RecordError::retained(displaced.into_iter().chain(volumes.lost(observed, |point| point.owner == owner).map(|(.., reason)| reason)))?;
        let own = Record { instances: known.map(|(name, held)| (name.clone(), held.clone())).into_iter().collect() };
        let wanted = CredentialRequest { instance: instance.clone(), volume, secrets: plan.requirements.secrets };
        let mut drawn = draw_secrets(own, core::slice::from_ref(&wanted), &standing.map(|held| held.name.clone()).into_iter().collect(), UnwrapErr(SysRng))?;
        if plan.installation.is_some() && standing.is_none() {
            drawn.instances.entry(instance.clone()).or_default().postgres = Some(Box::default());
        }
        let logins = plan.requests.iter().flat_map(ShareRequest::logins).collect::<Vec<_>>();
        Ok(draw_credentials(drawn, instance, logins.iter().map(|(key, kind)| (key.as_str(), *kind)), UnwrapErr(SysRng)))
    }

    // --- [CHANGES]

    fn described<'run>(
        &self,
        plan: &ServicePlan<'run>,
        record: &'run Record,
        docker: &Docker,
        observed: &Observation,
    ) -> Result<(Option<(InstalledServer, Installation)>, ServiceInstance<'run>), DeploymentError> {
        let (source, name) = (plan.source, plan.source.name());
        let stored = record.stored(name)?;
        let (image, containers, postgres) = match &plan.installation {
            None => {
                let container = container(source.placed, source.category, plan.memory, &stored.instance.secrets).ok_or_else(|| unserved(source, source.placed))?;
                (pinned(source.placed.image()), Definition::Described(Box::new(container)), None)
            }
            Some(requested) => {
                let unit = self.project.container_name(name);
                let is_held = observed.volumes.iter().any(|volume| volume.name == unit);
                let preserved = if is_held { requested.clone().preserving(stored.instance.postgres.as_deref()) } else { Ok(requested.clone()) };
                let installed = preserved.and_then(|installation| Ok((InstalledServer::new(&installation, self.postgres, plan.memory)?, installation)));
                let (server, installation) = installed.map_err(postgres::invalid(name))?;
                let containers = self.target(docker, stored).postgres()?.containers(&server.configuration())?;
                (server.image.clone(), Definition::Specified(containers), Some((server, installation)))
            }
        };
        Ok((postgres, ServiceInstance { name: name.clone(), image, category: source.category, engine: source.placed, containers, ports: &stored.instance.ports }))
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
                Ok::<_, DeploymentError>(target.postgres()?.needs_restart(set.first(), &server.configuration(), &observed).await?)
            };
            (plan.source.address(), restarting.await)
        });
        let (restarts, unanswered) = attributed(asking.buffered(self.bound.get()).collect::<Vec<_>>().await);
        observed.pending_restart.extend(restarts.into_iter().flatten());
        observed.serving.extend(host.ingress.into_iter().flat_map(|routed| routed.serving).cloned());
        let (plan, unspecified) = planned(self.project, host, &parts, &observed, images).await?;
        let owned = iter::zip(&services, &parts).flat_map(|((service, _), set)| set.iter().map(move |spec| (spec, service.source.address())));
        let owned = owned.flat_map(|(spec, owner)| [(spec.image.reference.clone(), owner.clone()), (spec.name.clone(), owner)]);
        let containers = host.declared.iter().map(|container| (self.project.container_name(container.id.name()), Address::from(&container.id)));
        let units = owned.chain(containers).collect();
        let stateful = iter::zip(services, &parts).filter(|((service, _), _)| interface(service.source.category).keeps_data).map(|(service, set)| {
            let mounts = set.iter().flat_map(|spec| spec.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()));
            (service, mounts.filter(|mount| mount.typ == Some(MountType::VOLUME)).filter_map(|mount| Some((mount.target.clone()?, mount.source.clone()?))).collect())
        });
        Ok(Operations {
            plan,
            instances: stateful.map(|((service, postgres), volumes)| (service.source.address(), Installing { name: service.source.name().clone(), postgres, volumes })).collect(),
            units,
            unread: refused.into_iter().chain(undescribed).chain(unanswered).chain(unspecified).collect(),
        })
    }

    // --- [CONTENTS]

    pub(crate) async fn reconcile(
        &self,
        document: &Document,
        docker: &Docker,
        proxies: &Mutex<()>,
        claim: &Claim,
        retires: bool,
        settled: impl Fn(&Address, Result<(), DeploymentError>),
    ) -> Result<bool, DeploymentError> {
        let Some(plan) = self.entries.iter().find(|plan| !plan.is_proxy()) else { return Ok(false) };
        let filling = Box::pin(self.fill(plan, document, docker, claim, retires, settled));
        let Some(proxy) = self.entries.iter().find(|entry| entry.is_proxy()) else {
            let Reconciled { leaves_databases, failures } = filling.await?;
            return DeploymentError::all(failures).map(|()| leaves_databases);
        };
        let _writing = proxies.lock().await;
        let state = claim.state();
        let proxy = self.target(docker, state.services.stored(proxy.source.name())?);
        let overwritable = self.instances.iter().flat_map(|instance| {
            let shares = instance.shares.iter().filter(|share| matches!(&share.kind, ShareKind::Bucket(policy) if !policy.lock));
            shares.map(|share| (instance.name().clone(), share.object().to_owned()))
        });
        let overwritable = overwritable.collect::<Vec<_>>();
        let retained = traefik::tighten_buckets(proxy, &overwritable).await?;
        let Reconciled { leaves_databases, failures: failed } = filling.await?;
        let enabled = overwritable.iter().filter(|entry| failed.is_empty() && entry.0 == *plan.source.name() || retained.contains(entry)).collect::<Vec<_>>();
        let opened = if enabled.len() == retained.len() { Ok(()) } else { traefik::load_buckets(proxy, enabled).await };
        DeploymentError::all(failed.into_iter().chain(opened.err())).map(|()| leaves_databases)
    }

    async fn fill(
        &self,
        plan: &ServicePlan<'_>,
        document: &Document,
        docker: &Docker,
        claim: &Claim,
        retires: bool,
        settled: impl Fn(&Address, Result<(), DeploymentError>),
    ) -> Result<Reconciled, DeploymentError> {
        let state = claim.state();
        let (record, name) = (&state.services, plan.source.name());
        let movers = plan.requests.iter().map(|request| engine_role(&request.share.native_name, EngineRole::Mover));
        let wanted = plan.requests.iter().flat_map(ShareRequest::logins).map(|(login, _)| login).chain(movers).collect::<BTreeSet<_>>();
        let mut held = record.stored(name)?.instance.clone();
        held.shares.retain(|login, _| retires || wanted.contains(login));
        let store = self.target(docker, InstanceRecord { name, instance: &held });
        let others = |failures| Reconciled { failures, .. };
        let reconciled = match plan.source.placed {
            ServiceEngine::Redis | ServiceEngine::Valkey => valkey::reconcile(store, &plan.requests).await.map(others),
            ServiceEngine::Seaweedfs => seaweedfs::reconcile(store, &plan.requests).await.map(others),
            ServiceEngine::Postgres => {
                let transfers = transfers((docker, self.project), self.names(), self.instances, record, self.bound).await?;
                let databases = plan.requests.iter().filter_map(ShareRequest::database).map(|request| request.beside(&state)).collect::<Vec<_>>();
                let created = async |made: &BTreeSet<&Address>| intend_seeds(document, made, claim).await;
                postgres::reconcile(&store.postgres()?, store.stored, &databases, (&transfers, retires), created, async |_, _| Ok(()), settled).await
            }
            ServiceEngine::Traefik | ServiceEngine::Cloudflared | ServiceEngine::Rustfs | ServiceEngine::Zitadel => Ok(others(Vec::new())),
        };
        Ok(DeploymentError::contained(reconciled)?.unwrap_or_else(|error| others(vec![error])))
    }
}

pub(crate) fn bucket_spec(BucketPolicy { public, expire, lock, origins }: &BucketPolicy) -> BucketSpec {
    BucketSpec { public: *public, expiration_days: expire.map(|days| days.0.into()), append_only: *lock, origins: origins.iter().map(ToString::to_string).collect(), ..BucketSpec::default() }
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
