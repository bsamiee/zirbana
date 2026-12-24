use core::net::IpAddr;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use secrecy::ExposeSecret;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::machine::{ExistingPolicy, Server};
use zirbana::names::Name;
use zirbana::network::Vpc;
use zirbana::project::Document;
use zirbana_accounts::{Observation, Refusal};
use zirbana_compute::machines;
use zirbana_managed_databases::offers;
use zirbana_mesh_networks::peers::Peer;
use zirbana_object_storage::buckets::Bucket;
use zirbana_placement::placement::{Candidates, Placement, Replicas};
use zirbana_placement::services::{BucketPolicy, Hosting, ShareKind, hosted_service};
use zirbana_state::journal::OperationTarget;

use crate::DeploymentError;
use crate::accounts::credentials::{DOPPLER_TOKEN, Secret};
use crate::accounts::requirements::{Scope, input_variables, required, unheld};
use crate::accounts::{AccountError, Accounts, AssetDetails, Offering, Secrets};
use crate::host::Host;
use crate::remote::server::Access;

// --- [MODELS] --------------------------------------------------------------------------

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
    pub zones: Vec<Observation<zirbana_dns::zones::Zone>>,
    pub overlay: Option<String>,
    pub peers: Vec<Observation<Peer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unscheduled: Option<String>,
    #[serde(rename = "quotaDiagnostics", skip_serializing_if = "Vec::is_empty")]
    quota_diagnostics: Vec<String>,
    pub failures: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub undeclared: Vec<OperationTarget>,
}

#[derive(Debug, Serialize)]
pub struct BucketEvidence {
    pub offering: HostedService,
    pub name: String,
    #[serde(flatten)]
    pub bucket: Bucket,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Machine {
    pub capacity: String,
    pub requested: Demand,
    pub constraints: Vec<String>,
    pub observed: Option<Offering>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<Observation<machines::Machine>>,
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
            if let Some(offering) = &machine.observed {
                write!(f, ", {offering}")?;
            }
            if let Some(error) = &machine.catalog_error {
                write!(f, ", catalog unavailable ({error})")?;
            }
            if let Some(server) = &machine.server {
                write!(f, ", server {}, {}", server.identity.id, server.observed)?;
            }
            if let Some(provision) = &machine.provision {
                write!(f, ", {provision}")?;
            }
            if let Some(host) = &machine.host {
                write!(f, ", {host}")?;
            }
            let Demand { replicas, containers, services, daemons, cpus, memory_bytes, gpus, unspecified_cpu, unspecified_memory } = machine.requested;
            writeln!(
                f,
                "\n  {replicas} process replicas, {containers} containers, {services} services, {daemons} daemons \
                request {cpus} CPUs, {memory_bytes} bytes, {gpus} GPUs ({unspecified_cpu} CPU and {unspecified_memory} memory limits unset)"
            )?;
            machine.services.iter().try_for_each(|(instance, change)| writeln!(f, "  service {instance} {change}"))?;
            machine.constraints.iter().try_for_each(|reason| writeln!(f, "  cannot place: {reason}"))
        })?;
        for (asset, resource) in &self.assets {
            match resource {
                Some(resource) => writeln!(f, "{asset} at {} is {}", resource.identity.id, if resource.ready { "ready" } else { "pending" })?,
                None => writeln!(f, "{asset} is absent")?,
            }
        }
        self.databases.iter().try_for_each(|(name, offer)| writeln!(f, "database {name}: {offer}"))?;
        self.buckets.iter().try_for_each(|BucketEvidence { offering, name, bucket, notes }| {
            writeln!(f, "bucket {name} in {offering}: {bucket}")?;
            notes.iter().try_for_each(|note| writeln!(f, "  unresolved: {note}"))
        })?;
        self.platforms.iter().try_for_each(|(image, arches)| writeln!(f, "{image} runs on Linux {}", arches.iter().format(", ")))?;
        self.networks.iter().try_for_each(|network| {
            writeln!(f, "declared network {}: {}", network.name, network.blocks.iter().format(", "))?;
            network.subnets.iter().try_for_each(|subnet| {
                writeln!(f, "  {}: {}", subnet.cidr, subnet.machines.iter().format(", "))?;
                subnet.routes.iter().try_for_each(|route| writeln!(f, "    {} via {}", route.to, route.via))
            })?;
            let observed = self.connectivity.get(&network.name);
            observed.into_iter().flat_map(|observed| &observed.changes).try_for_each(|(key, action)| writeln!(f, "  {action} {key}"))?;
            observed.and_then(|observed| observed.internet_access.as_ref()).iter().try_for_each(|access| write!(f, "network {}: {access}", network.name))
        })?;
        self.zones.iter().try_for_each(|zone| writeln!(f, "zone {}", zone.observed))?;
        self.overlay.iter().try_for_each(|overlay| writeln!(f, "access: {overlay}"))?;
        self.peers.iter().try_for_each(|peer| {
            let connected = peer.observed.connected.map_or("unknown", |value| if value { "connected" } else { "disconnected" });
            writeln!(f, "  candidate {} [{}] ({connected}): {}", peer.name.as_deref().unwrap_or_default(), peer.identity.id, peer.observed.addresses.iter().format(", "))
        })?;
        self.undeclared.iter().try_for_each(|target| writeln!(f, "undeclared: {target} left the definition and stays"))?;
        self.quota_diagnostics.iter().try_for_each(|error| writeln!(f, "quota: {error}"))?;
        self.unscheduled.iter().chain(&self.failures).try_for_each(|error| writeln!(f, "unresolved: {error}"))?;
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
    let capacities = stream::iter(requests).map(async |capacity| (capacity, accounts.offering(capacity, at).await)).buffered(bound.get()).collect::<BTreeMap<_, _>>();
    let authorities = iter::chain(named.zone.iter(), named.routes.iter().filter_map(|route| route.zone.as_ref())).collect::<BTreeSet<_>>();
    let dns = stream::iter(authorities)
        .map(async |zone| match accounts.zone_client(zone).await {
            Err(AccountError::MissingCredential { .. }) => None,
            answer => Some(answer.map(|client| client.zone().clone()).map_err(|error| format!("{}: {error}", zone.id()))),
        })
        .buffered(bound.get())
        .filter_map(core::future::ready)
        .collect::<Vec<_>>();
    let overlay = document.network.as_ref();
    let access = OptionFuture::from(overlay.map(async |network| Ok::<_, AccountError>(accounts.mesh_peers(network)?.discover().try_collect::<Vec<_>>().await?)));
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
                    let found = Box::pin(storage.bucket(name)).await?.ok_or_else(|| zirbana_accounts::Scope::provider(&storage).refuse(name, Refusal::Absent))?;
                    let (expiration_days, _) = found.observed.expiration_days();
                    let differs = policies.iter().any(|policy| !expiration_days.iter().copied().map(u64::from).eq(policy.expire.map(|days| days.0.get())));
                    let notes = [
                        policies.iter().any(|policy| policy.lock).then_some("Version retention alone cannot prevent a new upload or delete marker from hiding an object"),
                        policies.iter().any(|policy| policy.public).then_some("Bucket policy status alone cannot establish anonymous object reads"),
                        differs.then_some("Current bucket expiration differs from the request"),
                    ];
                    Ok::<_, DeploymentError>(Some((found.observed, notes.into_iter().flatten().map(str::to_owned).collect::<Vec<_>>())))
                }
                .await,
            )
        })
        .buffered(bound.get())
        .collect::<Vec<_>>();
    let (capacities, answers, access, catalogs, objects) = tokio::join!(capacities, dns, access, catalogs, objects);
    let machines = named
        .machines
        .iter()
        .map(|machine| {
            let (observed, catalog_error) = match (!skips_catalog(machine)).then(|| capacities.get(&machine.capacity)).flatten() {
                Some(Ok(offering)) => (offering.clone(), None),
                None => (None, None),
                Some(Err(error)) => (None, Some(error.to_string())),
            };
            let capacity = machine.capacity.to_string();
            (
                machine.id.name().clone(),
                Machine { capacity, requested: Demand::default(), constraints: Vec::new(), observed, catalog_error, server: None, provision: None, host: None, services: BTreeMap::new() },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let (zones, mut failures): (Vec<_>, Vec<_>) = answers.into_iter().partition_result();
    let mut databases = BTreeMap::new();
    for (names, observation) in catalogs {
        match observation {
            Ok(Some(offer)) => databases.extend(names.into_iter().map(|name| (name, offer.clone()))),
            Ok(None) | Err(AccountError::MissingCredential { .. }) => {}
            Err(error) => failures.push(format!("{}: {error}", names.iter().format(", "))),
        }
    }
    let (buckets, buckets_unread): (Vec<_>, Vec<_>) = objects
        .into_iter()
        .filter_map(|((offering, name), observation)| match observation {
            Ok(Some((bucket, notes))) => Some(Ok(BucketEvidence { offering: offering.clone(), name: name.clone(), bucket, notes })),
            Ok(None) | Err(DeploymentError::Account(AccountError::MissingCredential { .. })) => None,
            Err(error) => Some(Err(format!("bucket {name} in {offering}: {}", Report::new(error)))),
        })
        .partition_result();
    failures.extend(buckets_unread);
    let peers = match access {
        Some(Ok(peers)) => {
            let candidates = peers.into_iter().filter(|peer| peer.name.as_deref().is_some_and(|name| machines.contains_key(name))).collect::<Vec<_>>();
            let counts = candidates.iter().filter_map(|peer| peer.name.as_deref()).counts();
            failures.extend(machines.keys().filter_map(|machine| match counts.get(machine.as_ref()).copied().unwrap_or_default() {
                1 => None,
                0 => Some(format!("no private-network peer named {machine}")),
                count => Some(format!("{count} private-network peers named {machine}. A name alone cannot identify the machine")),
            }));
            candidates
        }
        Some(Err(AccountError::MissingCredential { .. })) | None => Vec::new(),
        Some(Err(error)) => {
            failures.push(error.to_string());
            Vec::new()
        }
    };
    Inventory { machines, databases, buckets, missing, networks: named.networks.clone(), zones, overlay: overlay.map(ToString::to_string), peers, failures, ..Inventory::default() }
}

impl Inventory {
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
            match (self.machines.get_mut(&name), observed) {
                (Some(machine), Ok((instance, connection, provision, evidence))) => {
                    machine.server = instance;
                    machine.provision = provision;
                    machine.constraints.extend(
                        (provision == Some(Provision::Allocate) && machine.observed.as_ref().is_some_and(|offering| offering.offer.is_unavailable()))
                            .then(|| "the provider reports no available location for this allocation".to_owned()),
                    );
                    match evidence {
                        Some(Ok(host)) => machine.host = Some(host),
                        Some(Err(error)) => self.failures.push(format!("{name}: {}", Report::new(error))),
                        None => {}
                    }
                    match connection {
                        Ok(Some(connection)) => {
                            machines.insert(name, connection);
                        }
                        Err(error) => self.failures.push(format!("{name}: {}", Report::new(error))),
                        Ok(None) => {}
                    }
                }
                (_, Err(error)) => self.failures.push(format!("{name}: {}", Report::new(error))),
                (None, Ok(_)) => {}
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
            || self.buckets.iter().any(|evidence| !evidence.notes.is_empty() || evidence.bucket.unread().next().is_some() || !evidence.bucket.expiration_days().1.is_empty())
            || self.machines.values().any(|machine| {
                !machine.constraints.is_empty()
                    || (machine.server.is_none() || machine.provision == Some(Provision::Resize))
                        && (machine.catalog_error.is_some() || machine.observed.as_ref().is_some_and(|offering| !offering.offer.warnings.is_empty()))
            })
    }
}

pub(crate) fn overlay_addresses<'peers>(addresses: &BTreeMap<Name, BTreeSet<IpAddr>>, peers: impl IntoIterator<Item = &'peers Observation<Peer>>) -> BTreeMap<Name, BTreeSet<IpAddr>> {
    let peers = peers.into_iter().filter_map(|peer| Some((peer.name.as_deref()?, peer))).into_group_map();
    addresses
        .iter()
        .filter_map(|(name, addresses)| {
            let peer = peers.get(name.as_ref())?.iter().copied().exactly_one().ok()?;
            let shared = (peer.observed.connected != Some(false)).then(|| addresses.intersection(&peer.observed.addresses).copied().collect::<BTreeSet<_>>())?;
            (!shared.is_empty()).then_some((name.clone(), shared))
        })
        .collect()
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod demand;
pub mod rollout;
pub mod ssh;
