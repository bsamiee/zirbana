use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use oci_spec::image::Arch;
use secrecy::ExposeSecret;
use serde::Serialize;
use zirbana_document::{Category, Document, Environment, Form, Name, Secret, Served, Server, Slot, Subject, VirtualNetwork, aws, azure, cloudflare, doppler, google};
use zirbana_plan::{BucketPolicy, Hosting, Placement, ShareKind, form, secrets, unheld};
use zirbana_vendors::capacity::{Offering, observe};
use zirbana_vendors::doppler::{Secrets, download_secrets};
use zirbana_vendors::{Accounts, VendorsError, compute, dns, network, objects, postgres};

use crate::Host;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default, Serialize)]
pub struct Inventory {
    pub machines: BTreeMap<Name, Machine>,
    pub databases: BTreeMap<Name, postgres::Catalog>,
    pub buckets: BTreeMap<String, objects::Bucket>,
    pub missing: Vec<String>,
    #[serde(rename = "declaredNetworks")]
    pub networks: Vec<VirtualNetwork>,
    pub platforms: BTreeMap<String, Vec<Arch>>,
    pub zones: Vec<dns::Observation>,
    pub overlay: Option<String>,
    pub peers: Vec<network::Peer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unscheduled: Option<String>,
    pub failures: Vec<String>,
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
    pub server: Option<compute::Instance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) host: Option<ssh::Observation>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) services: BTreeMap<Name, rollout::Service>,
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
        self.machines.iter().try_for_each(|(name, machine)| {
            write!(f, "machine {name}: {}", machine.capacity)?;
            if let Some(offering) = &machine.observed {
                write!(f, ", {offering}")?;
            }
            if let Some(error) = &machine.catalog_error {
                write!(f, ", catalog unavailable ({error})")?;
            }
            if let Some(server) = &machine.server {
                write!(f, ", server {server}")?;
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
        self.databases.iter().try_for_each(|(name, catalog)| writeln!(f, "database {name}: {catalog}"))?;
        self.buckets.iter().try_for_each(|(name, bucket)| writeln!(f, "bucket {name}: {bucket}"))?;
        self.platforms.iter().try_for_each(|(image, arches)| writeln!(f, "{image} runs on Linux {}", arches.iter().format(", ")))?;
        self.networks.iter().try_for_each(|network| {
            writeln!(f, "declared network {}: {}", network.name, network.blocks.iter().format(", "))?;
            network.subnets.iter().try_for_each(|subnet| {
                writeln!(f, "  {}: {}", subnet.cidr, subnet.machines.iter().format(", "))?;
                subnet.routes.iter().try_for_each(|route| writeln!(f, "    {} via {}", route.to, route.via))
            })
        })?;
        self.zones.iter().try_for_each(|zone| writeln!(f, "zone {zone}"))?;
        self.overlay.iter().try_for_each(|overlay| writeln!(f, "access: {overlay}"))?;
        self.peers.iter().try_for_each(|peer| {
            let connected = peer.connected.map_or("unknown", |value| if value { "connected" } else { "disconnected" });
            writeln!(f, "  candidate {} [{}] ({connected}): {}", peer.name, peer.id, peer.addresses.iter().format(", "))
        })?;
        self.unscheduled.iter().chain(&self.failures).try_for_each(|error| writeln!(f, "unresolved: {error}"))?;
        self.missing.iter().try_for_each(|item| writeln!(f, "missing: {item}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn inputs(document: &Document, named: &Environment, placement: &Placement, host: &Host) -> (Secrets, Vec<String>, bool) {
    let wanted = secrets(document, named, placement);
    let managed = matches!(form(document, named, Served::Slot(Slot::SecretStore)), Some(Form::DopplerProject));
    let (project, config) = (&document.backend, named.id.name());
    let empty = || Secrets { names: BTreeMap::new(), docker_auth_config: None };
    let mut missing = Vec::new();
    let held = match (managed, &host.doppler_token) {
        (true, _) if wanted.is_empty() => empty(),
        (true, Some(token)) => download_secrets(project, config, token).await.unwrap_or_else(|error| {
            missing.push(error.to_string());
            empty()
        }),
        (true, None) => {
            missing.push(format!("{} for Doppler project {project}, config {config}", doppler::TOKEN));
            empty()
        }
        (false, _) => {
            let keys = wanted
                .iter()
                .flat_map(|(secret, _)| match secret {
                    Secret::Named(name) => itertools::Either::Left(iter::once(name.as_ref())),
                    Secret::Credential(sets) => itertools::Either::Right(sets.iter().flat_map(|set| set.iter().copied())),
                })
                .chain([aws::SESSION_TOKEN, cloudflare::SESSION_TOKEN])
                .collect::<BTreeSet<_>>();
            let values = keys.into_iter().filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?.into())));
            Secrets { names: values.collect(), docker_auth_config: host.auth_config.clone() }
        }
    };
    if !missing.is_empty() {
        missing.extend(wanted.into_iter().map(|(name, subject)| format!("{name} required by {subject} could not be read")));
        return (held, missing, false);
    }
    let within = if managed { Subject::Config { project: project.clone(), config: config.clone() } } else { Subject::Backend };
    let present = |name: &str| held.names.get(name).is_some_and(|value| !value.expose_secret().is_empty());
    let required = wanted.into_iter().filter(|(secret, _)| match secret {
        Secret::Credential(options) if !managed => ![aws::CREDENTIAL, azure::CREDENTIAL, google::CREDENTIAL].contains(options),
        _ => true,
    });
    missing.extend(unheld(required, present, &within).err().iter().flatten().map(ToString::to_string));
    (held, missing, !managed)
}

pub(crate) async fn inventory(document: &Document, named: &Environment, placement: &Placement, accounts: &Accounts<'_>, bound: NonZero<usize>, missing: Vec<String>) -> Inventory {
    let requests = named.machines.iter().filter(|machine| !matches!(machine.server, Some(Server::Existing { .. }))).map(|machine| &machine.capacity).collect::<BTreeSet<_>>();
    let capacities = stream::iter(requests).map(async |capacity| (capacity, observe(capacity, accounts).await)).buffered(bound.get()).collect::<BTreeMap<_, _>>();
    let authorities = iter::chain(named.zone.iter(), named.routes.iter().filter_map(|route| route.zone.as_ref())).collect::<BTreeSet<_>>();
    let dns = stream::iter(authorities)
        .map(async |zone| match dns::observe(zone, accounts).await {
            Err(dns::LookupError::Vendor(VendorsError::MissingCredential { .. })) => None,
            answer => Some(answer.map_err(|error| format!("{}: {error}", zone.id()))),
        })
        .buffered(bound.get())
        .filter_map(core::future::ready)
        .collect::<Vec<_>>();
    let overlay = document.network.as_ref();
    let access = OptionFuture::from(overlay.map(|network| network::peers(network, accounts)));
    let hosted = placement.resources.instances.iter().filter_map(|instance| match &instance.placed.form {
        Hosting::Vendor(form) => Some((instance, form)),
        Hosting::Machine { .. } => None,
    });
    let relational = hosted.clone().filter(|(instance, _)| instance.category == Category::RelationalDatabase).map(|(instance, form)| ((form, instance.placed.major), [instance.name().clone()]));
    let catalogs = stream::iter(zirbana_document::grouped::<_, _, Vec<_>>(relational))
        .map(async |((form, major), names)| (names, postgres::observe(form, major, accounts).await))
        .buffered(bound.get())
        .collect::<Vec<_>>();
    let bucket_requests = hosted.flat_map(|(instance, form)| {
        instance.shares.iter().filter_map(move |share| {
            let ShareKind::Bucket(policy) = &share.kind else { return None };
            Some(((form, &share.spelling), [policy]))
        })
    });
    let objects = stream::iter(zirbana_document::grouped::<_, _, Vec<&BucketPolicy>>(bucket_requests))
        .map(async |((form, name), policies)| {
            (
                (form, name),
                async {
                    let found = objects::observe(form, name, accounts).await?;
                    let Some(mut observed) = found else { return Ok(None) };
                    if policies.iter().any(|policy| policy.lock) {
                        observed.unresolved.push("Version retention alone cannot prevent a new upload or delete marker from hiding an object".to_owned());
                    }
                    if policies.iter().any(|policy| policy.public) {
                        observed.unresolved.push("Bucket policy status alone cannot establish anonymous object reads".to_owned());
                    }
                    if policies.iter().any(|policy| !observed.expiration_days.iter().copied().map(u64::from).eq(policy.expire.map(|days| days.0.get()))) {
                        observed.unresolved.push("Current bucket expiration differs from the request".to_owned());
                    }
                    Ok::<_, VendorsError>(Some(observed))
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
            let (observed, catalog_error) = match capacities.get(&machine.capacity) {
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
            Ok(Some(catalog)) => databases.extend(names.into_iter().map(|name| (name, catalog.clone()))),
            Ok(None) | Err(VendorsError::MissingCredential { .. }) => {}
            Err(error) => failures.push(format!("{}: {error}", names.iter().format(", "))),
        }
    }
    let mut buckets = BTreeMap::new();
    for ((form, name), observation) in objects {
        match observation {
            Ok(Some(bucket)) => match buckets.entry(name.clone()) {
                std::collections::btree_map::Entry::Vacant(vacant) => {
                    vacant.insert(bucket);
                }
                std::collections::btree_map::Entry::Occupied(_) => failures.push(format!("Bucket {name} in {form} shares a name with another observed bucket")),
            },
            Ok(None) | Err(VendorsError::MissingCredential { .. }) => {}
            Err(error) => failures.push(format!("bucket {name}: {error}")),
        }
    }
    let peers = match access {
        Some(Ok(peers)) => {
            let candidates = peers.into_iter().filter(|peer| machines.contains_key(peer.name.as_str())).collect::<Vec<_>>();
            let counts = candidates.iter().map(|peer| peer.name.as_str()).counts();
            failures.extend(machines.keys().filter_map(|machine| match counts.get(machine.as_ref()).copied().unwrap_or_default() {
                1 => None,
                0 => Some(format!("no private-network peer named {machine}")),
                count => Some(format!("{count} private-network peers named {machine}. A name alone cannot identify the machine")),
            }));
            candidates
        }
        Some(Err(VendorsError::MissingCredential { .. })) | None => Vec::new(),
        Some(Err(error)) => {
            failures.push(error.to_string());
            Vec::new()
        }
    };
    Inventory {
        machines,
        databases,
        buckets,
        missing,
        networks: named.networks.clone(),
        platforms: BTreeMap::new(),
        zones,
        overlay: overlay.map(ToString::to_string),
        peers,
        unscheduled: None,
        failures,
    }
}

impl Inventory {
    #[must_use]
    pub fn partial(&self) -> bool {
        self.unscheduled.is_some()
            || !self.missing.is_empty()
            || !self.failures.is_empty()
            || self.databases.values().any(|catalog| !catalog.unresolved.is_empty())
            || self.buckets.values().any(|bucket| !bucket.unresolved.is_empty())
            || self.machines.values().any(|machine| {
                !machine.constraints.is_empty() || machine.server.is_none() && (machine.catalog_error.is_some() || machine.observed.as_ref().is_some_and(|catalog| !catalog.unresolved.is_empty()))
            })
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod demand;
mod rollout;
pub(crate) mod ssh;
