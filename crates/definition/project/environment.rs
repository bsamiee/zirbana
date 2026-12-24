use core::mem::discriminant;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{MapPreventDuplicates, serde_as};

use crate::app::process::{Process, Restart};
use crate::app::source::ImageRepository;
use crate::app::{App, Setting};
use crate::container::{Container, Lifetime, Volume};
use crate::daemon::{Binary, Daemon, OUTBOX_RELAY};
use crate::decoding::Distinct;
use crate::errors::{InvalidValue, Refusal, Site, Subject, grouped, listed, repeated};
use crate::hosting::{HostedService, Instance, Place, SelfHostedService};
use crate::machine::{Asset, Capacity, Disk, DiskSnapshot, Docker, Image, Machine, ReservedAddress, Retirement, check_assets, check_jumps};
use crate::names::{Domain, Key, Name};
use crate::network::{Subnet, Vpc};
use crate::project::{Declaration, Document, cycles};
use crate::provider::{DnsZone, Store};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, Origin, ProcessReference, Segment};
use crate::resource::{Request, postgres};
use crate::route::{Edge, Hostname, Ingress, Route, Target, Visibility};
use crate::schema::Annotation;
use crate::{hosting, literal, network, route};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Deployment environment with its own machines, services, application settings, and routes.")]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "environment", module: "zirbana", positional: vec!["id"] })]
pub struct Environment {
    #[schemars(description = "Environment name. The serialized ID starts with `environment:`. `local` is reserved for development.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::Environment }>,
    #[schemars(description = "Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.")]
    #[serde(default)]
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub postgres: BTreeMap<String, postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Default DNS zone for routes that omit their own zone.")]
    pub zone: Option<DnsZone> = None,
    #[schemars(description = "Label added to route subdomains so environments can share a DNS zone.")]
    pub label: Option<Name> = None,
    #[schemars(description = "Machines available to this environment. Each machine belongs to one environment.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub machines: Vec<Machine> = Vec::new(),
    #[schemars(description = "Disks owned independently of any machine.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub disks: Vec<Disk> = Vec::new(),
    #[schemars(description = "Copies of disks.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub snapshots: Vec<DiskSnapshot> = Vec::new(),
    #[schemars(description = "Public addresses owned independently of any machine.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub addresses: Vec<ReservedAddress> = Vec::new(),
    #[schemars(description = "Images captured from machines.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub images: Vec<Image> = Vec::new(),
    #[schemars(description = "Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub retire_machines: Vec<Retirement> = Vec::new(),
    #[schemars(description = "Private address spaces, subnet membership and static routes. Each network has its own routing table.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub networks: Vec<Vpc> = Vec::new(),
    #[schemars(description = "Scheduling mode. The current engine supports `machine`, which runs workloads on Docker Engine.")]
    #[serde(default)]
    pub scheduling: Scheduling = Scheduling::Machine,
    #[schemars(description = "Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.")]
    #[serde(default)]
    pub hosted: Vec<HostedService> = Vec::new(),
    #[schemars(description = "Secrets configuration name. Defaults to the environment name.")]
    pub secret_config: Option<Name> = None,
    #[schemars(description = "Overrides for default self-hosted service implementations.")]
    #[serde(default)]
    pub self_hosted: Vec<SelfHostedService> = Vec::new(),
    #[schemars(description = "Repository that receives images built for this environment. Defaults to the backend's `registry`. Publishing to it is unavailable.")]
    pub registry: Option<ImageRepository> = None,
    #[schemars(description = "Destination and schedule of database recovery copies.")]
    #[schemars(transform = Annotation::Declarations)]
    pub backup: Option<Backups> = None,
    #[schemars(description = "Named service instances that can serve requests from more than one app.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Docker volumes that outlive the containers using them.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub volumes: Vec<Volume> = Vec::new(),
    #[schemars(description = "Nonempty list of apps to run in this environment. Omit to run every app in the backend.")]
    #[serde_as(as = "Option<Distinct>")]
    #[serde(default)]
    pub apps: Option<NEVec<Id<{ Kind::App }>>> = None,
    #[schemars(description = "Explicit workload and service placement rules. Omit a rule to let the engine choose placement.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub place: Vec<Place> = Vec::new(),
    #[schemars(description = "Explicit hostname and path mappings for app processes, containers, and identity endpoints.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub routes: Vec<Route> = Vec::new(),
    #[schemars(description = "Stable entry point for routes in this environment.")]
    #[schemars(transform = Annotation::Declarations)]
    pub ingress: Option<Ingress> = None,
    #[schemars(description = "Override the telemetry collector for this environment.")]
    pub telemetry: Option<crate::telemetry::Telemetry> = None,
    #[schemars(description = "Prometheus endpoints to scrape while observing the environment.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub prometheus: Vec<crate::telemetry::Scrape> = Vec::new(),
    #[schemars(description = "Settings and native resources of one app that differ in this environment.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub overrides: Vec<Override> = Vec::new(),
    #[schemars(description = "Containers deployed in this environment.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs to run under the host service manager.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub daemons: Vec<Daemon> = Vec::new(),
}

macro_rules! declared {
    ($scope:expr, $root:expr, $($list:ident),+ $(,)?) => {
        iter::empty()$(.chain($scope.$list.iter().enumerate().map({
            let at = $root.key(stringify!($list));
            move |(index, item)| Declaration { options: Some(&item.options), origin: &item.origin, ..Declaration::new(Address::from(&item.id), at.index(index)) }
        })))+
    };
}

impl Environment {
    #[must_use]
    pub const fn new(id: Id<{ Kind::Environment }>) -> Self { Self { id, .. } }

    pub(crate) fn asset_sites(&self) -> impl Iterator<Item = (Site, Asset<'_>)> {
        let root = Site::from(&self.id);
        let [disks, snapshots, addresses, images] = ["disks", "snapshots", "addresses", "images"].map(|list| root.key(list));
        let disks = self.disks.iter().enumerate().map(move |(index, disk)| (disks.index(index), Asset::Disk(disk)));
        let snapshots = self.snapshots.iter().enumerate().map(move |(index, snapshot)| (snapshots.index(index), Asset::Snapshot(snapshot)));
        let addresses = self.addresses.iter().enumerate().map(move |(index, address)| (addresses.index(index), Asset::Address(address)));
        let images = self.images.iter().enumerate().map(move |(index, image)| (images.index(index), Asset::Image(image)));
        disks.chain(snapshots).chain(addresses).chain(images)
    }

    pub fn assets(&self) -> impl Iterator<Item = Asset<'_>> { self.asset_sites().map(|(_, asset)| asset) }

    pub(crate) fn declarations(&self) -> Vec<Declaration<'_>> {
        let root = &Site::from(&self.id);
        let networks = self.networks.iter().enumerate().flat_map(|(position, network)| {
            let (at, address) = (root.key("networks").index(position).key("subnets"), Address::from(&network.id));
            network.subnets.iter().enumerate().flat_map(move |(index, subnet)| {
                let (at, address) = (at.index(index), address.child(Segment::Subnet(subnet.cidr)));
                let nat = subnet.nat.as_ref().map(|nat| Declaration { options: Some(&nat.options), origin: &nat.origin, ..Declaration::new(address.child(Segment::Gateway), at.key("nat")) });
                iter::once(Declaration { options: Some(&subnet.options), origin: &subnet.origin, ..Declaration::new(address, at) }).chain(nat)
            })
        });
        let routes = self.routes.iter().enumerate().flat_map(|(index, route)| {
            let at = root.key("routes").index(index);
            let address = self.route_address(route).ok().flatten().map(|address| Address::from(Segment::Route(address.fqdn)));
            let tunnel = route.edge.as_ref().zip(address.as_ref()).map(|(Edge::Tunnel(tunnel), address)| Declaration {
                options: Some(&tunnel.options),
                origin: &tunnel.origin,
                ..Declaration::new(address.child(Segment::Tunnel), at.keys(&["edge", "cloudflare.tunnel"]))
            });
            let own = address.map(|address| Declaration { options: Some(&route.options), ..Declaration::new(address, at) });
            own.into_iter().chain(tunnel)
        });
        let own = self.zone.iter().map(|zone| (root.key("zone"), zone));
        let zones = own.chain(self.routes.iter().enumerate().filter_map(|(index, route)| Some((root.key("routes").index(index).key("zone"), route.zone.as_ref()?))));
        let zones = zones.map(|(at, zone)| {
            let (origin, options) = zone.managed().unzip();
            Declaration { options, origin: origin.unwrap_or(&Origin::Create), ..Declaration::new(Address::from(zone.id()), at) }
        });
        declared!(self, root, machines, disks, snapshots, addresses, images, networks, instances, volumes, containers, daemons).chain(networks).chain(routes).chain(zones).collect()
    }

    #[must_use]
    pub fn secret_configuration(&self) -> &Name { self.secret_config.as_ref().unwrap_or_else(|| self.id.name()) }

    pub fn subnets_for<'environment>(&'environment self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'environment Vpc, &'environment Subnet)> {
        self.networks.iter().flat_map(move |network| network.subnets.iter().filter(move |subnet| subnet.machines.contains(machine)).map(move |subnet| (network, subnet)))
    }

    pub fn public_ssh_ports<'environment>(&'environment self, network: &'environment Vpc) -> impl Iterator<Item = NonZero<u16>> + 'environment { self.public_ssh(network).map(|(_, port)| port) }

    pub(crate) fn public_ssh<'environment>(&'environment self, network: &'environment Vpc) -> impl Iterator<Item = (&'environment Machine, NonZero<u16>)> {
        self.machines.iter().filter(|machine| network.contains(&machine.id)).filter_map(|machine| {
            let connection = machine.server_connection()?;
            (!connection.private).then_some((machine, connection.port))
        })
    }

    pub(crate) fn absent(&self, id: impl Into<Address>) -> Option<String> {
        let address = id.into();
        self.declarations().iter().all(|held| held.address != address).then(|| format!("`{}` holds no `{address}`", self.id))
    }

    pub(crate) fn machine(&self, id: &Id<{ Kind::Machine }>) -> Option<&Machine> { self.machines.iter().find(|machine| machine.id == *id) }

    pub(crate) fn runs(&self, app: &Id<{ Kind::App }>) -> bool { self.apps.as_ref().is_none_or(|runs| runs.contains(app)) }

    pub(crate) fn app<'document>(&self, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&'document App>>, app: &Id<{ Kind::App }>) -> Result<Option<&'document App>, String> {
        match declared.get(app) {
            None => Err(format!("`{app}` is not declared")),
            Some(_) if !self.runs(app) => Err(format!("`{app}` does not run in `{}`", self.id)),
            Some(found) => Ok(*found),
        }
    }

    pub(crate) fn process<'document>(
        &self,
        declared: &BTreeMap<&Id<{ Kind::App }>, Option<&'document App>>,
        reference: &ProcessReference,
    ) -> Result<Option<(&'document App, &'document Process)>, String> {
        let missing = || format!("`{}` has no process `{}`", reference.app, reference.process);
        self.app(declared, &reference.app)?.map(|app| app.process(&reference.process).map(|process| (app, process)).ok_or_else(missing)).transpose()
    }

    #[must_use]
    pub fn route_zone<'zone>(&'zone self, route: &'zone Route) -> Option<&'zone DnsZone> { route.zone.as_ref().or(self.zone.as_ref()) }

    pub fn route_address(&self, route: &Route) -> Result<Option<Hostname>, InvalidValue> {
        self.route_zone(route)
            .map(|zone| {
                let subdomain = match (&self.label, &route.subdomain, matches!(route.target, Target::Identity)) {
                    (None, Some(subdomain), _) => Some(subdomain.clone()),
                    (None, None, true) => Some(literal!(Domain, "auth")),
                    (None, None, false) => None,
                    (Some(label), Some(subdomain), _) => Some(Domain::try_new(format!("{label}-{subdomain}"))?),
                    (Some(label), None, true) => Some(Domain::try_new(format!("auth-{label}"))?),
                    (Some(label), None, false) => Some(Domain::try_new(label.to_string())?),
                };
                let fqdn = match &subdomain {
                    Some(subdomain) => Domain::try_new(format!("{subdomain}.{}", zone.id().domain))?,
                    None => zone.id().domain.clone(),
                };
                Ok(Hostname { zone: zone.id().clone(), subdomain, fqdn })
            })
            .transpose()
    }

    #[must_use]
    pub fn addressed_routes(&self, apps: &[App]) -> (Vec<(Site, AddressedRoute)>, Vec<Refusal>) {
        let list = Site::from(&self.id).key("routes");
        let stated = self.routes.iter().enumerate().map(|(index, route)| (list.index(index), route.clone()));
        let derived = apps.iter().filter(|app| self.runs(&app.id)).filter_map(|app| {
            let (process, _) = app.processes().filter(|(_, process)| app.serving_port(process).is_some()).exactly_one().ok()?;
            let reference = Address::from(&app.id).child(Segment::Process(process.clone()));
            Some((Site::from(reference.clone()), Route { target: Target::Declared(reference), .. }))
        });
        let resolve = |(at, route): (Site, Route)| match self.route_address(&route) {
            Ok(address) => Ok(address.map(|address| (at, AddressedRoute { address, route }))),
            Err(invalid) => Err(at.refuse(invalid.to_string())),
        };
        let (stated, unnamed): (Vec<_>, Vec<_>) = stated.map(resolve).partition_result();
        let (derived, unaddressed): (Vec<_>, Vec<_>) = derived.map(resolve).partition_result();
        let stated = stated.into_iter().flatten().collect_vec();
        let hosts = stated.iter().map(|(_, route)| &route.address.fqdn).collect::<BTreeSet<_>>();
        let derived = derived.into_iter().flatten().filter(|(_, route)| !hosts.contains(&route.address.fqdn)).collect_vec();
        let same = repeated(derived.iter().map(|(at, route)| (&route.address.fqdn, at.clone())), |host| format!("`{host}` is the derived address of more than one app. State a route for each"));
        (iter::chain(stated, derived).collect(), iter::chain(unnamed, unaddressed).chain(same).collect())
    }

    pub fn public_ingress<'route>(&self, routes: impl IntoIterator<Item = &'route AddressedRoute>) -> Option<&Ingress> {
        self.ingress.as_ref().filter(|_| routes.into_iter().any(|entry| entry.route.visibility == Visibility::Public && entry.route.edge.is_none()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AddressedRoute {
    pub address: Hostname,
    #[serde(flatten)]
    pub route: Route,
}

impl fmt::Display for AddressedRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { address, route: Route { target, path, timeout, visibility, edge, .. } } = self;
        write!(f, "{visibility} route {}", address.fqdn)?;
        path.iter().try_for_each(|path| write!(f, "{path}"))?;
        write!(f, " to {target}")?;
        edge.iter().try_for_each(|edge| write!(f, " via {edge}"))?;
        timeout.iter().try_for_each(|limit| write!(f, " with a timeout of {limit}"))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Scheduling mode for environment workloads.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Scheduling {
    #[schemars(description = "Place workloads directly on the environment's Docker hosts.")]
    #[default]
    Machine,
    #[schemars(description = "Schedule workloads on a shared K3s cluster. Cluster scheduling is unavailable in the current engine.")]
    Cluster,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Values of one app that differ in an environment.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "override", module: "zirbana", positional: vec!["app"] })]
pub struct Override {
    #[schemars(description = "App receiving the overrides.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Replacement values keyed by the app's plain setting names.")]
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub settings: BTreeMap<Key, postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Existing databases and buckets by the app's resource key. Using them is unavailable.")]
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub resources: BTreeMap<Key, Origin> = BTreeMap::new(),
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Development configuration for the computer running the engine.")]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "local", module: "zirbana", positional: Vec::new() })]
pub struct Local {
    #[schemars(description = "Overrides for default self-hosted service implementations on the development computer.")]
    #[serde(rename = "selfHosted")]
    pub self_hosted: Vec<SelfHostedService> = Vec::new(),
    #[schemars(description = "Named local service instances. Individual requests without an assignment get their own instance.")]
    #[schemars(transform = Annotation::Declarations)]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Docker startup and macOS Linux guest settings.")]
    pub docker: Docker = Docker { .. },
    #[schemars(description = "Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.")]
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub postgres: BTreeMap<String, postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Docker volumes that outlive the containers using them.")]
    #[schemars(transform = Annotation::Declarations)]
    pub volumes: Vec<Volume> = Vec::new(),
    #[schemars(description = "Containers to run on the development computer.")]
    #[schemars(transform = Annotation::Declarations)]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs to run under the development computer's service manager.")]
    #[schemars(transform = Annotation::Declarations)]
    pub daemons: Vec<Daemon> = Vec::new(),
}

impl Local {
    pub(crate) fn declarations(&self) -> impl Iterator<Item = Declaration<'_>> {
        let root = Site::from(Subject::Local);
        declared!(self, root, instances, volumes, containers, daemons)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Bucket and schedule for database recovery copies.")]
#[schemars(transform = Annotation::Builder { name: "backups", module: "zirbana", positional: vec!["store"] })]
pub struct Backups {
    #[schemars(description = "Existing bucket, separate from the backend's state.")]
    pub store: Store,
    #[schemars(description = "Copies to take while the engine keeps running. Omit to take copies on request.")]
    pub schedule: Option<BackupSchedule> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "An explicit schedule and retention policy for database recovery copies in the selected bucket.")]
pub struct BackupSchedule {
    #[schemars(description = "Time between scheduled backup attempts for one database.")]
    pub every: Duration,
    #[schemars(description = "Number of completed recovery copies kept for each database.")]
    pub keep: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(document: &Document, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let environments = || document.environments.iter().map(|environment| (Site::from(&environment.id), environment));
    let hosts = repeated(environments().flat_map(|(root, environment)| route::hosts(&root, environment)), |(_, host)| format!("`{host}` answers in more than one environment"));
    hosts.into_iter().chain(environments().flat_map(|(root, environment)| check_environment(document, environment, declared, &root))).collect()
}

fn check_environment(document: &Document, environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>, root: &Site) -> Vec<Refusal> {
    let apps = environment.apps.iter().flatten().enumerate().filter_map(|(index, app)| environment.app(declared, app).err().map(|reason| root.key("apps").index(index).refuse(reason)));
    let prometheus = root.key("prometheus");
    let endpoints = |field: &'static str, read: fn(&crate::telemetry::Scrape) -> String| {
        let rows = environment.prometheus.iter().enumerate().map(|(index, scrape)| (read(scrape), prometheus.index(index).key(field)));
        repeated(rows, |value| format!("`{value}` is stated more than once"))
    };
    let ingress = environment.ingress.iter().map(|ingress| (root.keys(&["ingress", "machine"]), &ingress.machine));
    let volumes = environment.volumes.iter().enumerate().filter_map(|(index, volume)| Some((root.key("volumes").index(index).key("on"), volume.on.as_ref()?)));
    let unlocated = ingress.chain(volumes).filter_map(|(at, machine)| Some(at.refuse(environment.absent(machine)?)));
    let directories = environment.ingress.iter().filter_map(|stated| stated.certificates.as_ref()?.directory.as_ref());
    let directory = directories
        .filter(|directory| directory.as_ref().scheme() != "https")
        .map(|directory| root.keys(&["ingress", "certificates", "directory"]).refuse(format!("`{directory}` answers over `http`, where ACME takes `https` alone")));
    let retiring = root.key("retireMachines");
    let retirements = environment.retire_machines.iter().enumerate().filter_map(|(index, retired)| {
        let at = retiring.index(index);
        match (environment.machine(&retired.machine).is_some(), &retired.capacity) {
            (true, _) => Some(Refusal { related: Box::new([Site::from(&retired.machine)]), ..at.key("machine").refuse("a machine to retire is still declared") }),
            (false, Capacity::Ssh(_)) => Some(at.key("capacity").refuse("a machine reached over SSH alone has no provider to retire it")),
            (false, _) => None,
        }
    });
    let overrides = root.key("overrides");
    let machines = root.key("machines");
    let machine_faults = environment.machines.iter().enumerate().flat_map(|(index, machine)| machine.check(&machines.index(index), environment));
    let zone = environment.zone.as_ref().and_then(|zone| zone.check(&root.key("zone")));
    let reserved = environment
        .daemons
        .iter()
        .enumerate()
        .filter(|(_, daemon)| daemon.id.name().as_ref() == OUTBOX_RELAY)
        .map(|(index, _)| root.key("daemons").index(index).key("id").refuse(format!("named environments reserve `{OUTBOX_RELAY}` for PostgreSQL message delivery")));
    check_workloads(root, &environment.containers, &environment.daemons)
        .into_iter()
        .chain(reserved)
        .chain(apps)
        .chain(endpoints("service", |scrape| scrape.service.to_string()))
        .chain(endpoints("endpoint", |scrape| scrape.endpoint.to_string()))
        .chain(directory)
        .chain(listed(&retiring, environment.retire_machines.iter().map(|retired| &retired.machine)))
        .chain(retirements)
        .chain(machine_faults)
        .chain(unlocated)
        .chain(zone)
        .chain(check_jumps(environment))
        .chain(check_assets(environment))
        .chain(network::check(root, environment, &document.apps))
        .chain(hosting::check(root, environment, &document.apps, declared))
        .chain(listed(&overrides, environment.overrides.iter().map(|row| &row.app)))
        .chain(environment.overrides.iter().enumerate().flat_map(|(index, row)| check_override(environment, declared, &overrides.index(index), row)))
        .chain(route::check(root, environment, declared))
        .collect()
}

fn check_override(environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>, at: &Site, Override { app, settings, resources }: &Override) -> Vec<Refusal> {
    let found = match environment.app(declared, app) {
        Ok(Some(found)) => found,
        Ok(None) => return Vec::new(),
        Err(reason) => return vec![at.key("app").refuse(reason)],
    };
    let settings = settings.iter().filter_map(|(key, value)| {
        let reason = match found.settings.get(key) {
            Some(Setting::Plain(default)) if discriminant(default) == discriminant(value) => return None,
            Some(Setting::Plain(_)) => format!("`{key}` holds another type of value in `{app}`, whose generated reader expects that type"),
            Some(Setting::Secret {}) => format!("`{key}` is a secret, never written in code"),
            None => format!("`{app}` has no setting `{key}`"),
        };
        Some(at.key("settings").key(key).refuse(reason))
    });
    let resources = resources.iter().filter_map(|(key, origin)| {
        let reason = match (found.resources.get(key), origin) {
            (Some(Request::Postgres(_) | Request::Bucket(_)), Origin::Existing(_) | Origin::Adopt(_)) => return None,
            (Some(Request::Postgres(_) | Request::Bucket(_)), Origin::Create) => format!("state the native ID of `{key}` as `existing` or `adopt`"),
            (Some(_), _) => format!("`{key}` is neither a database nor a bucket"),
            (None, _) => format!("`{app}` requests no `{key}`"),
        };
        Some(at.key("resources").key(key).refuse(reason))
    });
    settings.chain(resources).collect()
}

pub(crate) fn check_workloads(within: &Site, containers: &[Container], daemons: &[Daemon]) -> Vec<Refusal> {
    let (held, supervised) = (within.key("containers"), within.key("daemons"));
    let restarts = containers.iter().enumerate().filter(|(_, container)| container.lifetime == Lifetime::Ephemeral && container.keep.restart.is_some_and(|restart| restart != Restart::Never));
    let restarts = restarts.map(|(index, container)| held.index(index).keys(&["keep", "restart"]).refuse(format!("`{}` is ephemeral and restarts `never`", container.id)));
    let renamed = daemons.iter().enumerate().filter_map(|(index, daemon)| match (&daemon.binary, daemon.command.program.bare()) {
        (Binary::File(_), None) =>
            Some(supervised.index(index).key("command").index(0).refuse(format!("`{}` uploads a binary. Use its filename as the command or omit `binary` to run an installed program", daemon.id))),
        (Binary::File(file), Some(program)) if Path::new(file).file_name().is_none_or(|name| name != program) =>
            Some(supervised.index(index).key("command").index(0).refuse(format!("`{}` runs `{program}`, where `binary` uploads a file of another name", daemon.id))),
        (_, _) => None,
    });
    let after = grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| (&daemon.id, &daemon.after)));
    let looped = cycles(after.iter().flat_map(|(&daemon, ids)| ids.iter().map(move |&id| (daemon.name(), id.name()))));
    let ordered = daemons.iter().enumerate().flat_map(|(index, daemon)| {
        let at = supervised.index(index).key("after");
        let absent = daemon.after.iter().filter(|&id| !after.contains_key(id)).map(|id| format!("`{}` starts after `{id}`, which is not declared beside it", daemon.id));
        absent.chain(looped.contains(daemon.id.name()).then(|| format!("`{}` starts after itself", daemon.id))).map(|reason| at.clone().refuse(reason)).collect_vec()
    });
    ordered.chain(restarts).chain(renamed).collect()
}
