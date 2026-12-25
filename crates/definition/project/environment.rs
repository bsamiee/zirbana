use core::mem::discriminant;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use serde::Serialize;

use crate::app::process::Process;
use crate::app::source::ImageRepository;
use crate::app::{App, Setting};
use crate::container::{Container, Volume};
use crate::daemon::{Binary, Daemon, OUTBOX_RELAY};
use crate::errors::{InvalidValue, Refusal, Site, Subject, grouped, led, listed, repeated};
use crate::hosting::{HostedService, Instance, Place, SelfHostedService};
use crate::machine::{Asset, Capacity, Disk, DiskSnapshot, Docker, Image, Machine, ReservedAddress, Retirement, check_assets, check_jumps};
use crate::names::{Domain, Key, Name};
use crate::network::{Subnet, Vpc};
use crate::project::{Declaration, Document, cycles};
use crate::provider::{DnsZone, Store};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, Origin, ProcessReference, Segment};
use crate::resource::queue::Role;
use crate::resource::{Request, postgres};
use crate::route::{Edge, Hostname, Ingress, Route, Target, Visibility};
use crate::schema::{builder, record, words};
use crate::telemetry::{Scrape, Telemetry};
use crate::{hosting, literal, network, route};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Deployment environment with its own machines, services, application settings, and routes.", transform = builder(&["id"]))]
pub struct Environment {
    pub id: Id<{ Kind::Environment }>,
    #[schemars(description = "Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.")]
    pub postgres: BTreeMap<String, postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Default DNS zone for routes that omit their own zone.")]
    pub zone: Option<DnsZone> = None,
    #[schemars(description = "Label added to route subdomains so environments can share a DNS zone.")]
    pub label: Option<Name> = None,
    #[schemars(description = "Machines available to this environment. Each machine belongs to one environment.")]
    pub machines: Vec<Machine> = Vec::new(),
    #[schemars(description = "Disks owned independently of any machine.")]
    pub disks: Vec<Disk> = Vec::new(),
    #[schemars(description = "Copies of disks.")]
    pub snapshots: Vec<DiskSnapshot> = Vec::new(),
    #[schemars(description = "Public addresses owned independently of any machine.")]
    pub addresses: Vec<ReservedAddress> = Vec::new(),
    #[schemars(description = "Images captured from machines.")]
    pub images: Vec<Image> = Vec::new(),
    #[schemars(description = "Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place.")]
    pub retire_machines: Vec<Retirement> = Vec::new(),
    #[schemars(description = "Private address spaces, subnet membership and static routes. Each network has its own routing table.")]
    pub networks: Vec<Vpc> = Vec::new(),
    #[schemars(description = "Scheduling mode. The current engine supports `machine`, which runs workloads on Docker Engine.")]
    pub scheduling: Scheduling = Scheduling::Machine,
    #[schemars(description = "Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.")]
    pub hosted: Vec<HostedService> = Vec::new(),
    #[schemars(description = "Secrets configuration name. Defaults to the environment name.")]
    pub secret_config: Option<Name> = None,
    #[schemars(description = "Overrides for default self-hosted service implementations.")]
    pub self_hosted: Vec<SelfHostedService> = Vec::new(),
    #[schemars(description = "Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.")]
    pub registry: Option<ImageRepository> = None,
    #[schemars(description = "Destination and schedule of database recovery copies.")]
    pub backup: Option<Backups> = None,
    #[schemars(description = "Named service instances that can serve requests from more than one app.")]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Docker volumes that outlive the containers using them.")]
    pub volumes: Vec<Volume> = Vec::new(),
    #[schemars(description = "Nonempty list of apps to run in this environment. Omit to run every app in the backend.", with = "Option<Vec<Id<{ Kind::App }>>>", length(min = 1))]
    pub apps: Option<NEVec<Id<{ Kind::App }>>> = None,
    #[schemars(description = "Explicit workload and service placement rules. Omit a rule to let the engine choose placement.")]
    pub place: Vec<Place> = Vec::new(),
    #[schemars(description = "Explicit hostname and path mappings for app processes, containers, and identity endpoints.")]
    pub routes: Vec<Route> = Vec::new(),
    #[schemars(description = "Stable entry point for routes in this environment.")]
    pub ingress: Option<Ingress> = None,
    #[schemars(description = "Override the telemetry collector for this environment.")]
    pub telemetry: Option<Telemetry> = None,
    #[schemars(description = "Prometheus endpoints to scrape while observing the environment.")]
    pub prometheus: Vec<Scrape> = Vec::new(),
    #[schemars(description = "Settings and native resources of one app that differ in this environment.")]
    pub overrides: Vec<Override> = Vec::new(),
    #[schemars(description = "Containers deployed in this environment.")]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs to run under the host service manager.")]
    pub daemons: Vec<Daemon> = Vec::new(),
}

macro_rules! declared {
    ($scope:expr, $root:expr, $($list:ident),+ $(,)?) => {
        iter::empty()$(.chain($root.rows(stringify!($list), &$scope.$list).map(|(at, item)| Declaration::new(Address::from(&item.id), at).managed(&item.origin, &item.options))))+
    };
}

impl Environment {
    #[must_use]
    pub const fn new(id: Id<{ Kind::Environment }>) -> Self { Self { id, .. } }

    pub(crate) fn asset_sites(&self) -> impl Iterator<Item = (Site, Asset<'_>)> {
        let root = Site::from(&self.id);
        let disks = root.rows("disks", &self.disks).map(|(at, disk)| (at, Asset::Disk(disk)));
        let snapshots = root.rows("snapshots", &self.snapshots).map(|(at, snapshot)| (at, Asset::Snapshot(snapshot)));
        let addresses = root.rows("addresses", &self.addresses).map(|(at, address)| (at, Asset::Address(address)));
        let images = root.rows("images", &self.images).map(|(at, image)| (at, Asset::Image(image)));
        disks.chain(snapshots).chain(addresses).chain(images)
    }

    pub fn assets(&self) -> impl Iterator<Item = Asset<'_>> { self.asset_sites().map(|(_, asset)| asset) }

    pub(crate) fn declarations(&self) -> Vec<Declaration<'_>> {
        let root = &Site::from(&self.id);
        let subnets = root.rows("networks", &self.networks).flat_map(|(at, network)| at.rows("subnets", &network.subnets).map(|(at, subnet)| (at, Address::from(&network.id), subnet)));
        let networks = subnets.flat_map(|(at, network, subnet)| {
            let address = network.child(Segment::Subnet(subnet.cidr));
            let nat = subnet.nat.as_ref().map(|nat| Declaration::new(address.child(Segment::Gateway), at.key("nat")).managed(&nat.origin, &nat.options));
            iter::once(Declaration::new(address, at).managed(&subnet.origin, &subnet.options)).chain(nat)
        });
        let routes = root.rows("routes", &self.routes).flat_map(|(at, route)| {
            let address = self.route_address(route).ok().flatten().map(|address| Address::from(Segment::Route(address.fqdn)));
            let tunnel = route
                .edge
                .as_ref()
                .zip(address.as_ref())
                .map(|(Edge::Tunnel(tunnel), address)| Declaration::new(address.child(Segment::Tunnel), at.keys(&["edge", "cloudflare.tunnel"])).managed(&tunnel.origin, &tunnel.options));
            address.map(|address| Declaration::new(address, at).managed(&Origin::Create, &route.options)).into_iter().chain(tunnel)
        });
        let overriding = root.rows("routes", &self.routes).filter_map(|(at, route)| Some((at.key("zone"), route.zone.as_ref()?)));
        let zones = self.zone.iter().map(|zone| (root.key("zone"), zone)).chain(overriding).map(|(at, zone)| {
            let declaration = Declaration::new(Address::from(zone.id()), at);
            zone.managed().map_or(declaration.clone(), |(origin, options)| declaration.managed(origin, options))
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
        let root = Site::from(&self.id);
        let stated = root
            .rows("routes", self.routes.iter().cloned())
            .map(|(at, route)| self.addressed(route).map_err(|invalid| at.key("subdomain").refuse(invalid.to_string())).map(|found| Some((at, found?))));
        let derived = apps.iter().filter(|app| self.runs(&app.id)).filter_map(|app| {
            let (process, _) = app.processes().filter(|(_, process)| app.serving_port(process).is_some()).exactly_one().ok()?;
            let reference = Address::from(&app.id).child(Segment::Process(process.clone()));
            let route = self.addressed(Route { target: Target::Declared(reference), .. });
            Some(route.map_err(|invalid| root.key("label").refuse(invalid.to_string())).map(|found| Some((Site::from(&app.id), found?))))
        });
        let (stated, unnamed): (Vec<_>, Vec<_>) = stated.partition_result();
        let (derived, unaddressed): (Vec<_>, Vec<_>) = derived.partition_result();
        let stated = stated.into_iter().flatten().collect_vec();
        let hosts = stated.iter().map(|(_, route)| &route.address.fqdn).collect::<BTreeSet<_>>();
        let derived = derived.into_iter().flatten().filter(|(_, route)| !hosts.contains(&route.address.fqdn)).collect_vec();
        let same = repeated(derived.iter().map(|(at, route)| (&route.address.fqdn, at.clone())), |host| {
            format!("more than one app of `{}` would answer at `{host}`, where an app with no route of its own does. State a route for each", self.id)
        });
        let derived = derived.into_iter().map(|(_, route)| (root.key("zone"), route));
        (iter::chain(stated, derived).collect(), iter::chain(unnamed, unaddressed.into_iter().take(1)).chain(same).collect())
    }

    fn addressed(&self, route: Route) -> Result<Option<AddressedRoute>, InvalidValue> { Ok(self.route_address(&route)?.map(|address| AddressedRoute { address, route })) }

    #[must_use]
    pub fn served_zones(&self, apps: &[App]) -> BTreeSet<&DnsZone> {
        let (routes, _) = self.addressed_routes(apps);
        let is_private = |zone: &DnsZone| {
            let mut uses = routes.iter().filter(|(_, route)| route.address.zone == *zone.id()).map(|(_, route)| route.route.visibility).peekable();
            uses.peek().is_some() && uses.all(|visibility| visibility == Visibility::Private)
        };
        self.zone.iter().chain(self.routes.iter().filter_map(|route| route.zone.as_ref())).filter(|zone| !is_private(zone)).collect()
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
        let (path, edge, timeout) = (led("", path.as_ref()), led(" via ", edge.as_ref()), led(" with a timeout of ", *timeout));
        write!(f, "{visibility} route {}{path} to {target}{edge}{timeout}", address.fqdn)
    }
}

#[words(Default)]
#[schemars(description = "Scheduling mode for environment workloads.")]
pub enum Scheduling {
    #[schemars(description = "Place workloads directly on the environment's Docker hosts.")]
    #[default]
    Machine,
    #[schemars(description = "Schedule workloads on a shared K3s cluster. Cluster scheduling is unavailable in the current engine.")]
    Cluster,
}

#[record]
#[schemars(description = "Values of one app that differ in an environment.", transform = builder(&["app"]))]
pub struct Override {
    #[schemars(description = "App receiving the overrides.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Replacement values keyed by the app's plain setting names.")]
    pub settings: BTreeMap<Key, postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Databases and buckets made elsewhere on the server that serves the app, by the app's resource key. \
        `existing` gives the app a login and changes nothing else. `adopt` takes over the object and the login with its name.")]
    pub resources: BTreeMap<Key, Origin> = BTreeMap::new(),
}

#[record(Default)]
#[schemars(description = "Development configuration for the computer running the engine.", transform = builder(&[]))]
pub struct Local {
    #[schemars(description = "Overrides for default self-hosted service implementations on the development computer.")]
    pub self_hosted: Vec<SelfHostedService> = Vec::new(),
    #[schemars(description = "Named local service instances. Individual requests without an assignment get their own instance.")]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Docker startup and macOS Linux guest settings.")]
    pub docker: Docker = Docker { .. },
    #[schemars(description = "Startup settings for local PostgreSQL servers. Idle transactions time out after one minute by default.")]
    pub postgres: BTreeMap<String, postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Docker volumes that outlive the containers using them.")]
    pub volumes: Vec<Volume> = Vec::new(),
    #[schemars(description = "Containers to run on the development computer.")]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs to run under the development computer's service manager.")]
    pub daemons: Vec<Daemon> = Vec::new(),
}

impl Local {
    pub(crate) fn declarations(&self) -> impl Iterator<Item = Declaration<'_>> {
        let root = Site::from(Subject::Local);
        declared!(self, root, instances, volumes, containers, daemons)
    }
}

#[record]
#[schemars(description = "Bucket and schedule for database recovery copies.", transform = builder(&["store"]))]
pub struct Backups {
    #[schemars(description = "Existing bucket, separate from the backend's state.")]
    pub store: Store,
    #[schemars(description = "Copies to take while the engine keeps running. Omit to take copies on request.")]
    pub schedule: Option<BackupSchedule> = None,
}

#[record(Copy)]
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
    route::hosts(&document.environments, &document.apps).into_iter().chain(environments().flat_map(|(root, environment)| check_environment(document, environment, declared, &root))).collect()
}

fn check_environment(document: &Document, environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>, root: &Site) -> Vec<Refusal> {
    let apps = root.rows("apps", environment.apps.iter().flatten()).filter_map(|(at, app)| Some(at.refuse(environment.app(declared, app).err()?)));
    let running = || document.apps.iter().filter(|app| environment.runs(&app.id));
    let (here, elsewhere): (BTreeSet<_>, BTreeSet<_>) = document
        .apps
        .iter()
        .flat_map(|app| app.queues().filter(|&(_, role, _)| role == Role::Receiver).map(move |(.., queue)| (app, queue)))
        .partition_map(|(app, queue)| if environment.runs(&app.id) { Either::Left(queue) } else { Either::Right(queue) });
    let unreceived = running().flat_map(|app| {
        let requests = app.queues().filter(|(.., queue)| elsewhere.contains(queue) && !here.contains(queue));
        requests.map(|(key, _, queue)| app.request_site(key).refuse(format!("`{}` runs no app that receives `{queue}`", environment.id))).collect_vec()
    });
    let scraped = |field: &'static str, read: fn(&Scrape) -> String| {
        repeated(root.rows("prometheus", &environment.prometheus).map(|(at, scrape)| (read(scrape), at.key(field))), |value| format!("`{value}` is stated more than once"))
    };
    let ingress = environment.ingress.iter().map(|ingress| (root.keys(&["ingress", "machine"]), &ingress.machine));
    let volumes = root.rows("volumes", &environment.volumes).filter_map(|(at, volume)| Some((at.key("on"), volume.on.as_ref()?)));
    let unlocated = ingress.chain(volumes).filter_map(|(at, machine)| Some(at.refuse(environment.absent(machine)?)));
    let retirements = root.rows("retireMachines", &environment.retire_machines).filter_map(|(at, retired)| match (environment.machine(&retired.machine), &retired.capacity) {
        (Some(live), _) => Some(Refusal { related: Box::new([Site::from(&live.id)]), ..at.key("machine").refuse("a machine to retire is still declared") }),
        (None, Capacity::Ssh(_)) => Some(at.key("capacity").refuse("a machine reached over SSH alone has no provider to retire it")),
        (None, _) => None,
    });
    let machines = root.rows("machines", &environment.machines).flat_map(|(at, machine)| machine.check(&at, environment));
    let reserved = root.rows("daemons", &environment.daemons).filter(|(_, daemon)| daemon.id.name().as_ref() == OUTBOX_RELAY);
    let reserved = reserved.map(|(at, _)| at.key("id").refuse(format!("named environments reserve `{OUTBOX_RELAY}` for PostgreSQL message delivery")));
    check_workloads(root, &environment.containers, &environment.daemons)
        .chain(reserved)
        .chain(unreceived)
        .chain(apps)
        .chain(listed(&root.key("apps"), environment.apps.iter().flatten()))
        .chain(scraped("service", |scrape| scrape.service.to_string()))
        .chain(scraped("endpoint", |scrape| scrape.endpoint.to_string()))
        .chain(listed(&root.key("retireMachines"), environment.retire_machines.iter().map(|retired| &retired.machine)))
        .chain(retirements)
        .chain(machines)
        .chain(unlocated)
        .chain(environment.zone.as_ref().and_then(|zone| zone.check(&root.key("zone"))))
        .chain(check_jumps(environment))
        .chain(check_assets(environment))
        .chain(network::check(root, environment, &document.apps))
        .chain(hosting::check(root, environment, &document.apps, declared))
        .chain(listed(&root.key("overrides"), environment.overrides.iter().map(|row| &row.app)))
        .chain(root.rows("overrides", &environment.overrides).flat_map(|(at, row)| check_override(environment, declared, &at, row)))
        .chain(check_shared_origins(environment, declared, root))
        .chain(hosting::check_services(root, &environment.hosted, &environment.self_hosted))
        .chain(route::check(root, environment, declared))
        .collect()
}

fn check_shared_origins(environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>, root: &Site) -> Vec<Refusal> {
    let stated = root.rows("overrides", &environment.overrides).flat_map(|(at, row)| {
        let app = environment.app(declared, &row.app).ok().flatten();
        row.resources.iter().filter_map(move |(key, origin)| Some((app?.address(key)?, [(origin, at.keys(&["resources", key.as_ref()]))])))
    });
    let divided = grouped::<_, _, Vec<_>>(stated).into_iter().filter(|(_, rows)| !rows.iter().map(|(origin, _)| origin).all_equal());
    divided.flat_map(|(address, rows)| repeated(rows.into_iter().map(|(_, at)| ((), at)), |()| format!("`{address}` is one object, and another override names a different one"))).collect()
}

fn check_override(environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>, at: &Site, Override { app, settings, resources }: &Override) -> Vec<Refusal> {
    let found = match environment.app(declared, app) {
        Ok(Some(found)) => found,
        Ok(None) => return Vec::new(),
        Err(reason) => return vec![at.key("app").refuse(reason)],
    };
    let settings = settings.iter().filter_map(|(key, value)| {
        let reason = match found.settings.get(key) {
            Some(Setting::Plain(default)) if discriminant(default) == discriminant(value) => found.unreadable(value)?.to_owned(),
            Some(Setting::Plain(_)) => format!("`{key}` holds another type of value in `{app}`, whose generated reader expects that type"),
            Some(Setting::Secret {}) => format!("`{key}` is a secret, never written in code"),
            None => format!("`{app}` has no setting `{key}`"),
        };
        Some(at.key("settings").key(key).refuse(reason))
    });
    let resources = resources.iter().filter_map(|(key, origin)| {
        let reason = match (found.resources.get(key), origin) {
            (Some(Request::Postgres(_)), Origin::Existing(_)) => {
                let publishing = found.resources.keys().find(|&held| matches!(found.publishing_database(held), Ok(Some(database)) if database == key))?;
                format!("`{publishing}` keeps its messages in tables of `{key}`, and `existing` never changes a database. `adopt` takes it over")
            }
            (Some(Request::Postgres(_) | Request::Bucket(_)), Origin::Existing(_) | Origin::Adopt(_)) => return None,
            (Some(Request::Postgres(_) | Request::Bucket(_)), Origin::Create) => format!("state the native ID of `{key}` as `existing` or `adopt`"),
            (Some(_), _) => format!("`{key}` is neither a database nor a bucket"),
            (None, _) => format!("`{app}` requests no `{key}`"),
        };
        Some(at.key("resources").key(key).refuse(reason))
    });
    settings.chain(resources).collect()
}

pub(crate) fn check_workloads(root: &Site, containers: &[Container], daemons: &[Daemon]) -> impl Iterator<Item = Refusal> {
    let after = grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| (&daemon.id, &daemon.after)));
    let looped = cycles(after.iter().flat_map(|(&daemon, ids)| ids.iter().map(move |&id| (daemon, id))));
    let supervised = root.rows("daemons", daemons).flat_map(move |(at, Daemon { id, binary, command, after: before, .. })| {
        let renamed = match (binary, command.program.bare()) {
            (Binary::File(_), None) => Some(format!("`{id}` uploads a binary. Use its filename as the command or omit `binary` to run an installed program")),
            (Binary::File(file), Some(program)) if Path::new(file).file_name().is_none_or(|name| name != program) =>
                Some(format!("`{id}` runs `{program}`, where `binary` uploads a file of another name")),
            (_, _) => None,
        };
        let absent = before.iter().filter(|&former| !after.contains_key(former)).map(|former| format!("`{id}` starts after `{former}`, which is not declared beside it"));
        let ordered = absent.chain(looped.contains(id).then(|| format!("`{id}` starts after itself"))).map(|reason| at.key("after").refuse(reason));
        ordered.chain(renamed.map(|reason| at.key("command").index(0).refuse(reason))).collect_vec()
    });
    root.rows("containers", containers).flat_map(|(at, container)| container.check(&at)).chain(supervised)
}
