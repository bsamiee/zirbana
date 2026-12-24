use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use secrecy::ExposeSecret;
use serde::Serialize;
use serde_with::serde_as;
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::machine::{ExistingPolicy, Server};
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::project::Document;
use zirbana_accounts::Observation;
use zirbana_compute::machines;
use zirbana_compute::offers::Offer;
use zirbana_managed_databases::offers;
use zirbana_mesh_networks::peers::Peer;
use zirbana_object_storage::buckets::BucketState;
use zirbana_placement::placement::{Candidates, Placement, Replicas};
use zirbana_placement::services::{BucketPolicy, Hosting, ShareKind, hosted_service};
use zirbana_state::journal::OperationTarget;

use crate::DeploymentError;
use crate::accounts::credentials::{DOPPLER_TOKEN, Secret};
use crate::accounts::requirements::{Scope, input_variables, required, unheld};
use crate::accounts::{AccountError, Accounts, AssetDetails, Secrets};
use crate::host::Host;
use crate::remote::server::Access;
use crate::report::outcomes::ErrorReport;

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Default, Serialize)]
pub struct Inventory {
    pub machines: BTreeMap<Name, Machine>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<(zirbana::machine::AssetKey, Option<Observation<AssetDetails>>)>,
    pub databases: BTreeMap<Name, offers::Offer>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) managed: BTreeMap<Name, crate::hosted::Change>,
    pub buckets: Vec<BucketEvidence>,
    pub missing: Vec<String>,
    #[serde(rename = "declaredNetworks")]
    pub networks: Vec<Vpc>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub connectivity: BTreeMap<Name, crate::network::Network>,
    pub platforms: BTreeMap<String, Vec<Arch>>,
    pub zones: Vec<zirbana_dns::zones::Zone>,
    pub overlay: Option<String>,
    pub peers: Vec<Peer>,
    #[serde_as(as = "Option<ErrorReport>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unscheduled: Option<DeploymentError>,
    #[serde(rename = "quotaDiagnostics", skip_serializing_if = "Vec::is_empty")]
    quota_diagnostics: Vec<String>,
    #[serde_as(as = "Vec<ErrorReport>")]
    pub failures: Vec<Failure>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub undeclared: Vec<OperationTarget>,
}

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("{subject}")]
    Unread { subject: String, source: DeploymentError },
    #[error("{_0}")]
    Unsupported(String),
}

#[derive(Debug, Serialize)]
pub struct BucketEvidence {
    pub offering: HostedService,
    pub name: String,
    #[serde(flatten)]
    pub bucket: BucketState,
}

#[serde_as]
#[derive(Debug, Serialize)]
pub struct Machine {
    pub capacity: String,
    pub requested: Demand,
    pub observed: Option<Offer>,
    #[serde_as(as = "Option<ErrorReport>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_error: Option<Arc<AccountError>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<machines::Machine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provision: Option<Provision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<ssh::Observation>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<Name, rollout::Service>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Provision {
    #[display("allocate provider server")]
    Allocate,
    #[display("complete server initialization")]
    Initialize,
    #[display("adopt provider server")]
    Adopt,
    #[display("resize provider server with downtime")]
    Resize,
}

#[derive(Debug, Default, Clone, Copy, Serialize, derive_more::Add)]
#[serde(rename_all = "camelCase")]
pub struct Demand {
    pub replicas: u128,
    pub containers: u128,
    pub services: u128,
    pub daemons: u128,
    pub cpus: u128,
    pub memory_bytes: u128,
    pub gpus: u128,
    pub unspecified_cpu: u128,
    pub unspecified_memory: u128,
}

impl fmt::Display for Inventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.managed.iter().try_for_each(|(name, operation)| writeln!(f, "database {name} {operation}"))?;
        self.machines.iter().try_for_each(|(name, machine)| {
            write!(f, "machine {name}: {}", machine.capacity)?;
            machine.observed.iter().try_for_each(|offering| write!(f, ", {offering}"))?;
            machine.catalog_error.iter().try_for_each(|error| write!(f, ", catalog unavailable ({error})"))?;
            machine.server.iter().try_for_each(|server| write!(f, ", server {server}"))?;
            machine.provision.iter().try_for_each(|provision| write!(f, ", {provision}"))?;
            machine.host.iter().try_for_each(|host| write!(f, ", {host}"))?;
            let Demand { replicas, containers, services, daemons, cpus, memory_bytes, gpus, unspecified_cpu, unspecified_memory } = machine.requested;
            writeln!(
                f,
                "\n  {replicas} process replicas, {containers} containers, {services} services, {daemons} daemons \
                request {cpus} CPUs, {memory_bytes} bytes, {gpus} GPUs ({unspecified_cpu} CPU and {unspecified_memory} memory limits unset)"
            )?;
            machine.services.iter().try_for_each(|(instance, change)| writeln!(f, "  service {instance} {change}"))
        })?;
        for (asset, resource) in &self.assets {
            match resource {
                Some(resource) => writeln!(f, "{asset} at {} is {}", resource.identity.id, if resource.ready { "ready" } else { "pending" })?,
                None => writeln!(f, "{asset} is absent")?,
            }
        }
        self.databases.iter().try_for_each(|(name, offer)| writeln!(f, "database {name}: {offer}"))?;
        self.buckets.iter().try_for_each(|BucketEvidence { offering, name, bucket }| writeln!(f, "bucket {name} in {offering}: {bucket}"))?;
        self.platforms.iter().try_for_each(|(image, arches)| writeln!(f, "{image} runs on Linux {}", arches.iter().format(", ")))?;
        self.networks.iter().try_for_each(|network| {
            writeln!(f, "declared network {}: {}", network.name, network.blocks.iter().format(", "))?;
            network.subnets.iter().try_for_each(|subnet| {
                writeln!(f, "  {}: {}", subnet.cidr, subnet.machines.iter().format(", "))?;
                subnet.routes.iter().try_for_each(|route| writeln!(f, "    {} via {}", route.to, route.via))
            })?;
            self.connectivity.get(&network.name).and_then(|observed| observed.internet_access.as_ref()).iter().try_for_each(|access| write!(f, "network {}: {access}", network.name))
        })?;
        self.zones.iter().try_for_each(|zone| writeln!(f, "zone {zone}"))?;
        self.overlay.iter().try_for_each(|overlay| writeln!(f, "access: {overlay}"))?;
        self.peers.iter().try_for_each(|peer| {
            let connected = peer.connected.map_or("unknown", |value| if value { "connected" } else { "disconnected" });
            writeln!(f, "  candidate {} [{}] ({connected}): {}", peer.name, peer.id, peer.addresses.iter().format(", "))
        })?;
        self.undeclared.iter().try_for_each(|target| writeln!(f, "undeclared: {target} left the definition and stays"))?;
        self.quota_diagnostics.iter().try_for_each(|error| writeln!(f, "quota: {error}"))?;
        self.unscheduled.iter().try_for_each(|error| writeln!(f, "unresolved: {}", Report::new(error)))?;
        self.failures.iter().try_for_each(|error| writeln!(f, "unresolved: {}", Report::new(error)))?;
        self.missing.iter().try_for_each(|item| writeln!(f, "missing: {item}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn inputs<Machines, Processes>(document: &Document, named: &Environment, placement: &Placement<Machines, Processes>, host: &Host) -> (Secrets, Vec<String>, bool) {
    load_inputs(document, named, required(document, named, Scope::deploy(placement)), host).await
}

pub(crate) async fn access_inputs(document: &Document, named: &Environment, host: &Host) -> (Secrets, bool) {
    let (held, _, native) = load_inputs(document, named, required(document, named, Scope::Access), host).await;
    (held, native)
}

pub(crate) async fn load_inputs(document: &Document, named: &Environment, wanted: BTreeSet<(Secret, Subject)>, host: &Host) -> (Secrets, Vec<String>, bool) {
    let managed = matches!(hosted_service(document, named, ServiceKind::SecretStore), Some(HostedService::DopplerProject));
    let (project, config) = (&document.backend, named.secret_configuration());
    let empty = || Secrets::default();
    let mut missing = Vec::new();
    let mut held = match (managed, &host.doppler_token) {
        (true, _) if wanted.is_empty() => empty(),
        (true, Some(token)) => Secrets::read(token, project, config).await.unwrap_or_else(|error| {
            missing.push(error.to_string());
            empty()
        }),
        (true, None) => {
            missing.push(format!("{DOPPLER_TOKEN} for Doppler project {project}, config {config}"));
            empty()
        }
        (false, _) => {
            let values = input_variables(&wanted).into_iter().filter_map(|name| {
                let value = std::env::var(name.as_ref()).ok()?;
                Some((name.into_owned(), value.into()))
            });
            Secrets { docker_auth_config: host.auth_config.clone(), names: values.collect() }
        }
    };
    held.names.retain(|_, value| !value.expose_secret().is_empty());
    if !missing.is_empty() {
        missing.extend(wanted.into_iter().map(|(name, subject)| format!("{name} required by {subject} could not be read")));
        return (held, missing, false);
    }
    let present = |name: &str| held.names.contains_key(name);
    missing.extend(unheld(wanted, present, !managed).err().iter().flatten().map(ToString::to_string));
    (held, missing, !managed)
}

pub(crate) async fn inventory<Machines, Processes>(
    document: &Document,
    named: &Environment,
    placement: &Placement<Machines, Processes>,
    accounts: &Accounts,
    bound: NonZero<usize>,
    missing: Vec<String>,
) -> Inventory {
    let skips_catalog = |machine: &zirbana::machine::Machine| matches!(machine.server, Some(Server::Existing { policy: ExistingPolicy::Observe | ExistingPolicy::Adopt, .. }));
    let requests = named.machines.iter().filter(|machine| !skips_catalog(machine)).map(|machine| &machine.capacity).collect::<BTreeSet<_>>();
    let at = Timestamp::now();
    let capacities = stream::iter(requests).map(async |capacity| (capacity, accounts.offer(capacity, at).await)).buffered(bound.get()).collect::<BTreeMap<_, _>>();
    let authorities = iter::chain(named.zone.iter(), named.routes.iter().filter_map(|route| route.zone.as_ref())).collect::<BTreeSet<_>>();
    let dns = stream::iter(authorities).map(async |zone| (zone.id(), accounts.zone_client(zone).await.map(|client| client.zone().clone()))).buffered(bound.get()).collect::<Vec<_>>();
    let overlay = document.network.as_ref();
    let access = OptionFuture::from(overlay.map(async |network| Ok::<_, AccountError>(accounts.mesh_peers(network)?.list().await?)));
    let hosted = placement.resources.instances.iter().filter_map(|instance| match &instance.placed.hosting {
        Hosting::Provider(offering) => Some((instance, offering)),
        Hosting::Machine { .. } => None,
    });
    let relational =
        hosted.clone().filter(|(instance, _)| instance.category == ServiceKind::RelationalDatabase).map(|(instance, offering)| ((offering, instance.placed.major), [instance.name().clone()]));
    let catalogs = stream::iter(zirbana::errors::grouped::<_, _, Vec<_>>(relational))
        .map(async |((offering, major), names)| (names, accounts.database_offer(offering, major, at).await))
        .buffered(bound.get())
        .collect::<Vec<_>>();
    let bucket_requests = hosted.flat_map(|(instance, offering)| {
        instance.shares.iter().filter_map(move |share| {
            let ShareKind::Bucket(policy) = &share.kind else { return None };
            Some(((offering, &share.native_name), [policy]))
        })
    });
    let objects = stream::iter(zirbana::errors::grouped::<_, _, Vec<&BucketPolicy>>(bucket_requests))
        .map(async |((offering, name), policies)| {
            (
                (offering, name),
                async {
                    let Some(storage) = accounts.service_storage(offering).await? else { return Ok(None) };
                    let mut observed = Box::pin(storage.observe_bucket(name)).await?;
                    if policies.iter().any(|policy| policy.lock) {
                        observed.unresolved.push("Version retention alone cannot prevent a new upload or delete marker from hiding an object".to_owned());
                    }
                    if policies.iter().any(|policy| policy.public) {
                        observed.unresolved.push("Bucket policy status alone cannot establish anonymous object reads".to_owned());
                    }
                    if policies.iter().any(|policy| !observed.expiration_days.iter().copied().map(u64::from).eq(policy.expire.map(|days| days.0.get()))) {
                        observed.unresolved.push("Current bucket expiration differs from the request".to_owned());
                    }
                    Ok::<_, DeploymentError>(Some(observed))
                }
                .await,
            )
        })
        .buffered(bound.get())
        .collect::<Vec<_>>();
    let (capacities, dns, access, catalogs, objects) = tokio::join!(capacities, dns, access, catalogs, objects);
    let capacities = capacities.into_iter().map(|(capacity, offer)| (capacity, offer.map_err(Arc::new))).collect::<BTreeMap<_, _>>();
    let machines = named.machines.iter().map(|machine| {
        let (observed, catalog_error) = match capacities.get(&machine.capacity).filter(|_| !skips_catalog(machine)) {
            Some(Ok(offering)) => (offering.clone(), None),
            Some(Err(error)) => (None, Some(Arc::clone(error))),
            None => (None, None),
        };
        let capacity = machine.capacity.to_string();
        (machine.id.name().clone(), Machine { capacity, requested: Demand::default(), observed, catalog_error, server: None, provision: None, host: None, services: BTreeMap::new() })
    });
    let mut inventory = Inventory { machines: machines.collect(), missing, networks: named.networks.clone(), overlay: overlay.map(ToString::to_string), ..Inventory::default() };
    inventory.zones = dns.into_iter().filter_map(|(zone, answer)| inventory.settle(zone, credentialed(answer))?).collect();
    for (names, offer) in catalogs {
        let offer = inventory.settle(names.iter().format(", "), credentialed(offer)).flatten().flatten();
        inventory.databases.extend(names.into_iter().filter_map(|name| Some((name, offer.clone()?))));
    }
    let observed = objects.into_iter().filter_map(|((offering, name), bucket)| {
        let bucket = inventory.settle(format_args!("bucket {name} in {offering}"), credentialed(bucket))???;
        Some(BucketEvidence { offering: offering.clone(), name: name.clone(), bucket })
    });
    inventory.buckets = observed.collect();
    if let Some(Some(Some(mut peers))) = inventory.settle("private network", credentialed(access.transpose())) {
        peers.retain(|peer| inventory.machines.contains_key(peer.name.as_str()));
        let counts = peers.iter().map(|peer| peer.name.as_str()).counts();
        inventory.failures.extend(inventory.machines.keys().filter_map(|machine| match counts.get(machine.as_ref()).copied().unwrap_or_default() {
            1 => None,
            0 => Some(Failure::Unsupported(format!("no private-network peer named {machine}"))),
            count => Some(Failure::Unsupported(format!("{count} private-network peers named {machine}. A name alone cannot identify the machine"))),
        }));
        inventory.peers = peers.into_iter().collect();
    }
    inventory
}

fn credentialed<T>(answer: Result<T, impl Into<DeploymentError>>) -> Result<Option<T>, DeploymentError> {
    match answer.map_err(Into::into) {
        Err(DeploymentError::Account(AccountError::MissingCredential { .. })) => Ok(None),
        answer => answer.map(Some),
    }
}

impl Inventory {
    pub(crate) fn settle<T>(&mut self, subject: impl fmt::Display, reading: Result<T, impl Into<DeploymentError>>) -> Option<T> {
        reading.map_err(|source| self.failures.push(Failure::Unread { subject: subject.to_string(), source: source.into() })).ok()
    }

    pub(crate) async fn observe_machines(
        &mut self,
        reached: BTreeMap<Name, Result<Access, DeploymentError>>,
        requested: &Placement<Candidates, Candidates>,
        project: &zirbana_docker::Project,
        bound: NonZero<usize>,
    ) -> BTreeMap<Name, zirbana_ssh::Client> {
        let mut machines = BTreeMap::new();
        let seen = stream::iter(reached)
            .map(async |(name, access)| {
                let observed = async {
                    let Access { instance, connection, provision } = access?;
                    let evidence = match &connection {
                        Ok(Some(connection)) => {
                            let useful = requested.processes.iter().filter(|run| run.on.machines.iter().any(|machine| machine.name() == &name));
                            let workloads = ssh::GpuWorkloads::from_runs(
                                project,
                                useful.map(|run| {
                                    let copies = match run.on.replicas {
                                        Replicas::Every => NonZero::<usize>::MIN,
                                        Replicas::Count(count) => NonZero::<usize>::from(count),
                                    };
                                    (run, copies)
                                }),
                            );
                            Some(ssh::observe(connection, project, &workloads, bound).await)
                        }
                        Ok(None) | Err(_) => None,
                    };
                    Ok::<_, DeploymentError>((instance, connection, provision, evidence))
                }
                .await;
                (name, observed)
            })
            .buffered(bound.get());
        let mut seen = core::pin::pin!(seen);
        while let Some((name, observed)) = seen.next().await {
            let Some((server, connection, provision, evidence)) = self.settle(&name, observed) else { continue };
            let host = self.settle(&name, evidence.transpose()).flatten();
            let connection = self.settle(&name, connection).flatten();
            if let Some(machine) = self.machines.get_mut(&name) {
                let unavailable = provision == Some(Provision::Allocate) && machine.observed.as_ref().is_some_and(Offer::is_unavailable);
                self.failures.extend(unavailable.then(|| Failure::Unsupported(format!("{name}: the provider reports no available location for this allocation"))));
                (machine.server, machine.provision, machine.host) = (server, provision, host);
                machines.extend(connection.map(|connection| (name, connection)));
            }
        }
        machines
    }

    pub(crate) fn excludes_operators(&self) -> bool {
        self.networks.iter().any(|network| {
            let access = self.connectivity.get(&network.name).and_then(|observed| observed.internet_access.as_ref());
            let mut members = network.subnets.iter().flat_map(|subnet| &subnet.machines).filter_map(|id| self.machines.get(id.name()));
            access.is_some_and(|access| !access.admits_operators()) && members.any(|machine| machine.server.is_some() && machine.provision.is_none() && machine.host.is_none())
        })
    }

    #[must_use]
    pub fn partial(&self) -> bool {
        self.unscheduled.is_some()
            || !self.missing.is_empty()
            || !self.failures.is_empty()
            || self.databases.values().any(|offer| !offer.warnings.is_empty())
            || self.buckets.iter().any(|evidence| !evidence.bucket.unresolved.is_empty())
            || self.machines.values().any(|machine| {
                (machine.server.is_none() || machine.provision == Some(Provision::Resize))
                    && (machine.catalog_error.is_some() || machine.observed.as_ref().is_some_and(|offer| !offer.warnings.is_empty()))
            })
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod demand;
pub mod rollout;
pub mod ssh;
