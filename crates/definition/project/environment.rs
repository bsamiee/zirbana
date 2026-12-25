use core::iter;
use core::mem::discriminant;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;

use crate::app::process::Process;
use crate::app::source::ImageRepository;
use crate::app::{App, Setting};
use crate::container::Container;
use crate::daemon::{BACKUP, Daemon, OUTBOX_RELAY};
use crate::errors::{Refusal, Site, grouped, listed, repeated};
use crate::hosting::{HostedService, Instance, Place, SelfHostedService, Workload};
use crate::machine::assets::{self, Asset, Disk, DiskSnapshot, Image, ReservedAddress};
use crate::machine::{Machine, Reach, Retirement, check_jumps};
use crate::names::{Key, Name};
use crate::network::{Subnet, Vpc};
use crate::project::{Declaration, Document, cycles, index};
use crate::provider::{DnsZone, ProviderName, Store, google};
use crate::quantities::{Duration, Interval};
use crate::reference::{Adoption, Address, Id, Kind, Origin, ProcessReference, Segment};
use crate::resource::queue::Role;
use crate::resource::{Request, postgres};
use crate::route::{Addressed, Edge, Ingress, Route};
use crate::schema::{builder, record};
use crate::telemetry::{Alert, Scrape, Telemetry};
use crate::{hosting, network, route};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Deployment environment with its own machines, services, application settings, and routes.", transform = builder(&["id"]))]
pub struct Environment {
    pub id: Id<{ Kind::Environment }>,
    #[schemars(description = "Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.")]
    pub postgres: BTreeMap<String, postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it.")]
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
    #[schemars(description = "BigQuery table that receives the Cloud Billing export of each Google Cloud project, by project ID. `cost` reads the charges of the project there.")]
    pub billing_exports: BTreeMap<ProviderName, google::BillingExport> = BTreeMap::new(),
    #[schemars(description = "Private address spaces, subnet membership and static routes. Each network has its own routing table.")]
    pub networks: Vec<Vpc> = Vec::new(),
    #[schemars(description = "Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.")]
    pub hosted: Vec<HostedService> = Vec::new(),
    #[schemars(description = "Secrets configuration name. Defaults to the environment name.")]
    pub secret_config: Option<Name> = None,
    #[schemars(description = "Overrides for default self-hosted service implementations.")]
    pub self_hosted: Vec<SelfHostedService> = Vec::new(),
    #[schemars(description = "Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.")]
    pub registry: Option<ImageRepository> = None,
    #[schemars(description = "Destination and schedule of recovery copies of databases and key-value stores.")]
    pub backup: Option<Backups> = None,
    #[schemars(description = "Named service instances that can serve requests from more than one app.")]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons.")]
    pub apps: Option<Vec<Id<{ Kind::App }>>> = None,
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
    #[schemars(description = "Limits on stored metrics, which `telemetry alert` judges.")]
    pub alerts: Vec<Alert> = Vec::new(),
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

pub(crate) use declared;

impl Environment {
    pub(crate) fn asset_sites(&self) -> impl Iterator<Item = (Site, Asset<'_>)> {
        let root = Site::from(&self.id);
        let disks = root.rows("disks", self.disks.iter().map(Asset::Disk));
        let snapshots = root.rows("snapshots", self.snapshots.iter().map(Asset::Snapshot));
        let addresses = root.rows("addresses", self.addresses.iter().map(Asset::Address));
        disks.chain(snapshots).chain(addresses).chain(root.rows("images", self.images.iter().map(Asset::Image)))
    }

    pub fn assets(&self) -> impl Iterator<Item = Asset<'_>> { self.asset_sites().map(|(_, asset)| asset) }

    pub fn zones(&self) -> impl Iterator<Item = (Site, &DnsZone)> {
        let root = Site::from(&self.id);
        let own = self.zone.as_ref().map(|zone| (root.key("zone"), zone));
        iter::chain(own, root.rows("routes", &self.routes).filter_map(|(at, route)| Some((at.key("zone"), route.zone.as_ref()?))))
    }

    pub(crate) fn declarations(&self) -> Vec<Declaration<'_>> {
        let root = Site::from(&self.id);
        let subnets = root.rows("networks", &self.networks).flat_map(|(at, network)| at.rows("subnets", &network.subnets).map(move |(at, subnet)| (&network.id, at, subnet)));
        let subnets = subnets.flat_map(|(network, at, subnet)| {
            let address = Address::from(network).child(Segment::Subnet(subnet.cidr));
            let nat = subnet.nat.as_ref().map(|nat| Declaration::new(address.child(Segment::Gateway), at.key("nat")).managed(&nat.origin, &nat.options));
            iter::chain([Declaration::new(address, at).managed(&subnet.origin, &subnet.options)], nat)
        });
        let addressed = root.rows("routes", &self.routes).filter_map(|(at, route)| Some((at, route, self.route_address(route).ok().flatten()?)));
        let routes = addressed.flat_map(|(at, route, host)| {
            let edge = route.edge.as_ref().map(|Edge::Tunnel(tunnel)| {
                let at = at.keys(&["edge", "cloudflare.tunnel"]);
                Declaration::new(Address::from(host.zone.id()).child(Segment::Tunnel), at).managed(&tunnel.origin, &tunnel.options)
            });
            iter::chain([Declaration::new(Segment::Route(host.fqdn).into(), at).managed(&Origin::Create, &route.options)], edge)
        });
        let zones = self.zones().map(|(at, zone)| {
            let declaration = Declaration::new(Address::from(zone.id()), at.key(zone.tag()));
            match zone.managed() {
                Some((origin, options)) => declaration.managed(origin, options),
                None => declaration,
            }
        });
        declared!(self, root, machines, disks, snapshots, addresses, images, networks, instances, containers, daemons).chain(subnets).chain(routes).chain(zones).collect()
    }

    #[must_use]
    pub fn secret_configuration(&self) -> &Name { self.secret_config.as_ref().unwrap_or_else(|| self.id.name()) }

    #[must_use]
    pub fn runs(&self, app: &Id<{ Kind::App }>) -> bool { self.apps.as_ref().is_none_or(|runs| runs.contains(app)) }

    #[must_use]
    pub fn sized(&self, reference: &ProcessReference, process: &Process) -> Process {
        let workload = Workload::from(reference);
        match self.place.iter().find(|row| row.workload == workload) {
            Some(Place { memory, cpus, gpus, .. }) => Process { memory: memory.or(process.memory), cpus: cpus.or(process.cpus), gpus: gpus.or(process.gpus), ..process.clone() },
            None => process.clone(),
        }
    }

    pub fn subnets_for<'environment>(&'environment self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'environment Vpc, &'environment Subnet)> {
        self.networks.iter().flat_map(move |network| network.subnets.iter().filter(move |subnet| subnet.machines.contains(machine)).map(move |subnet| (network, subnet)))
    }

    pub fn members<'environment>(&'environment self, network: &'environment Vpc) -> impl Iterator<Item = &'environment Machine> {
        self.machines.iter().filter(move |machine| network.contains(&machine.id))
    }

    pub fn ingress_ports(&self, network: &Vpc, ingress: Option<&Ingress>) -> impl Iterator<Item = u16> + Clone + use<> {
        let is_reached = |gateway: &&Ingress| self.members(network).any(|machine| machine.id == gateway.machine && machine.capacity.security_groups().is_empty());
        ingress.filter(is_reached).map(Ingress::ports).into_iter().flatten()
    }

    pub fn reserved_ports<'route>(&self, routes: impl IntoIterator<Item = &'route Addressed>) -> impl Iterator<Item = ((Id<{ Kind::Machine }>, NonZero<u16>), Site)> {
        let entrance = Site::from(&self.id).key("ingress");
        let entered = self.public_ingress(routes).into_iter().flat_map(|ingress| ingress.ports().filter_map(NonZero::new).map(move |port| (ingress.machine.clone(), port)));
        let logins = self.machines.iter().filter_map(|machine| match machine.reach() {
            Reach::Created(login) | Reach::Found(login) => Some(((machine.id.clone(), login.port), Site::from(&machine.id).keys(&["connection", "port"]))),
            Reach::Direct(..) | Reach::Priced => None,
        });
        entered.map(move |claim| (claim, entrance.clone())).chain(logins)
    }

    pub fn public_ssh<'environment>(&'environment self, network: &'environment Vpc) -> impl Iterator<Item = (&'environment Machine, NonZero<u16>)> {
        self.members(network).filter(|machine| machine.capacity.security_groups().is_empty()).filter_map(|machine| match machine.reach() {
            Reach::Created(login) | Reach::Found(login) if login.private != Some(true) => Some((machine, login.port)),
            Reach::Direct(..) | Reach::Created(_) | Reach::Found(_) | Reach::Priced => None,
        })
    }
}

#[derive(Debug)]
pub(crate) struct Scope<'document> {
    pub(crate) environment: &'document Environment,
    pub(crate) site: Site,
    pub(crate) running: Vec<&'document App>,
    pub(crate) routes: Vec<(Site, Addressed)>,
    pub(crate) unaddressed: Vec<Refusal>,
    apps: &'document BTreeMap<&'document Id<{ Kind::App }>, Option<&'document App>>,
    machines: BTreeMap<&'document Id<{ Kind::Machine }>, Option<&'document Machine>>,
    declared: BTreeSet<&'document Address>,
}

impl<'document> Scope<'document> {
    pub(crate) fn new(
        document: &'document Document,
        environment: &'document Environment,
        apps: &'document BTreeMap<&'document Id<{ Kind::App }>, Option<&'document App>>,
        declarations: &'document [Declaration<'document>],
    ) -> Self {
        let (routes, unaddressed) = environment.addressed_routes(&document.apps);
        Self {
            environment,
            site: Site::from(&environment.id),
            running: document.apps.iter().filter(|app| environment.runs(&app.id)).collect(),
            routes,
            unaddressed,
            apps,
            machines: index(environment.machines.iter().map(|machine| (&machine.id, machine))),
            declared: declarations.iter().map(|declaration| &declaration.address).collect(),
        }
    }

    pub(crate) fn absent(&self, id: impl Into<Address>) -> Option<String> {
        let address = id.into();
        (!self.declared.contains(&address)).then(|| format!("`{}` holds no `{address}`", self.environment.id))
    }

    pub(crate) fn machine(&self, id: &Id<{ Kind::Machine }>) -> Option<&'document Machine> { self.machines.get(id).copied().flatten() }

    pub(crate) fn app(&self, app: &Id<{ Kind::App }>) -> Result<Option<&'document App>, String> {
        match self.apps.get(app) {
            None => Err(format!("`{app}` is not declared")),
            Some(_) if !self.environment.runs(app) => Err(format!("`{app}` does not run in `{}`", self.environment.id)),
            Some(found) => Ok(*found),
        }
    }

    pub(crate) fn process(&self, reference: &ProcessReference) -> Result<Option<(&'document App, &'document Process)>, String> {
        let missing = || format!("`{}` has no process `{}`", reference.app, reference.process);
        self.app(&reference.app)?.map(|app| app.process(&reference.process).map(|process| (app, process)).ok_or_else(missing)).transpose()
    }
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

#[record]
#[schemars(description = "Bucket and schedule for recovery copies of databases and key-value stores.", transform = builder(&["store"]))]
pub struct Backups {
    #[schemars(description = "Existing bucket, separate from the backend's state.")]
    pub store: Store,
    #[schemars(description = "Copies to take while the engine keeps running. Omit to take copies on request.")]
    pub schedule: Option<BackupSchedule> = None,
}

#[record(Copy)]
#[schemars(description = "An explicit schedule and retention policy for recovery copies in the selected bucket.")]
pub struct BackupSchedule {
    #[schemars(description = "Time between scheduled backup attempts for one database or key-value store.")]
    pub every: Interval,
    #[schemars(description = "Longest time one run may take before it is ended, so that it holds no later one back. Defaults to `every`, which it cannot exceed.")]
    pub within: Option<Duration> = None,
    #[schemars(description = "Time to keep each copy the schedule made, such as `30d`. The newest one stays, and copies made on request stay until you remove them.")]
    pub keep: Duration,
}

impl BackupSchedule {
    #[must_use]
    pub fn limit(&self) -> Duration { self.within.unwrap_or(self.every.into()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(scopes: &[Scope<'_>], apps: &[App]) -> Vec<Refusal> {
    let receivers = &received(apps);
    let within = scopes.iter().flat_map(|scope| {
        let Environment { containers, daemons, hosted, self_hosted, .. } = scope.environment;
        check_apps(scope, receivers)
            .into_iter()
            .chain(check_overrides(scope))
            .chain(check_workloads(&scope.site, containers, daemons))
            .chain(check_reserved(scope))
            .chain(check_machines(scope))
            .chain(check_retirements(scope))
            .chain(assets::check(scope))
            .chain(network::check(scope))
            .chain(hosting::check(scope))
            .chain(hosting::check_hosted(&scope.site, hosted))
            .chain(listed(&scope.site.key("selfHosted"), self_hosted))
            .chain(check_zones(scope))
            .chain(scope.unaddressed.iter().cloned())
            .chain(route::check(scope))
            .chain(check_scrapes(scope))
            .chain(check_alerts(scope))
            .chain(check_backups(scope))
    });
    iter::chain(route::hosts(scopes), within).collect()
}

// --- [APPS]

fn received<'app>(apps: impl IntoIterator<Item = &'app App>) -> BTreeSet<Address> {
    apps.into_iter().flat_map(App::queues).filter(|&(_, role, _)| role == Role::Receiver).map(|(.., queue)| queue).collect()
}

fn check_apps(scope: &Scope<'_>, receivers: &BTreeSet<Address>) -> Vec<Refusal> {
    let Scope { environment, site, running, .. } = scope;
    let stated = environment.apps.iter().flatten();
    let unknown = site.rows("apps", stated.clone()).filter_map(|(at, app)| Some(at.refuse(scope.app(app).err()?)));
    let missing = &(receivers - &received(running.iter().copied()));
    let queues = running.iter().flat_map(|app| app.queues().filter(move |(.., queue)| missing.contains(queue)).map(move |(key, _, queue)| (app.request_site(key), queue)));
    let unreceived = queues.map(|(at, queue)| at.refuse(format!("`{}` runs no app that receives `{queue}`. Add the receiver to its `apps`", environment.id)));
    unknown.chain(listed(&site.key("apps"), stated)).chain(unreceived).collect()
}

fn check_overrides(scope: &Scope<'_>) -> Vec<Refusal> {
    let stated = &scope.environment.overrides;
    let found = scope.site.rows("overrides", stated).filter_map(|(at, row)| {
        let app = scope.app(&row.app).map_err(|reason| at.key("app").refuse(reason));
        app.map(|app| Some((at, row, app?))).transpose()
    });
    let (rows, unknown): (Vec<_>, Vec<_>) = found.partition_result();
    let origins = rows.iter().flat_map(|(at, row, app)| row.resources.iter().filter_map(move |(key, origin)| Some((app.address(key)?, origin, at.keys(&["resources", key.as_ref()])))));
    let divided = divided(origins, |address| format!("`{address}` is one object, and another override names a different one"));
    let refused = rows.iter().flat_map(|(at, row, app)| check_override(at, row, app));
    unknown.into_iter().chain(listed(&scope.site.key("overrides"), stated.iter().map(|row| &row.app))).chain(divided).chain(refused).collect()
}

fn check_override(at: &Site, Override { app, settings, resources }: &Override, found: &App) -> Vec<Refusal> {
    let settings = settings.iter().filter_map(|(key, value)| {
        let reason = match found.settings.get(key) {
            Some(Setting::Plain(default)) if discriminant(default) == discriminant(value) => found.unreadable(value)?.to_owned(),
            Some(Setting::Plain(default)) => format!("`{app}` states `{key}` as {}, and its generated reader expects that type of value", <&str>::from(default)),
            Some(Setting::Secret {}) => format!("`{key}` is a secret, whose value the secret store holds"),
            None => format!("`{app}` has no setting `{key}`"),
        };
        Some(at.keys(&["settings", key.as_ref()]).refuse(reason))
    });
    let misstated = |(key, origin): (&Key, &Origin)| {
        let reason = match (found.resources.get(key), origin) {
            (Some(Request::Postgres(_)), Origin::Existing(_)) => {
                let publishing = found.resources.keys().find(|&held| found.publishing_database(held) == Some(key))?;
                format!("`{publishing}` keeps its messages in tables of `{key}`, and `existing` never changes a database. `adopt` takes it over")
            }
            (Some(Request::Postgres(_)), Origin::Adopt(Adoption { id: login, .. })) if postgres::reserves_login(login) =>
                format!("PostgreSQL reserves the login `{login}`, which `adopt` takes over with the database. `existing` gives the app a login of its own"),
            (Some(Request::Postgres(_) | Request::Bucket(_)), origin) if origin.mark().is_some() => format!("`{key}` is stored on a server and carries no mark. State its name alone"),
            (Some(Request::Postgres(_) | Request::Bucket(_)), Origin::Existing(_) | Origin::Adopt(_)) => return None,
            (Some(Request::Postgres(_) | Request::Bucket(_)), Origin::Create) => format!("state the native ID of `{key}` as `existing` or `adopt`"),
            (Some(_), _) => format!("`{key}` is neither a database nor a bucket"),
            (None, _) => format!("`{app}` requests no `{key}`"),
        };
        Some(at.keys(&["resources", key.as_ref()]).refuse(reason))
    };
    let ignored = resources.iter().filter_map(|(key, origin)| match (found.resources.get(key)?, origin) {
        (request @ Request::Postgres(held), Origin::Existing(_)) => {
            let request = found.request_site(key).key(<&str>::from(request));
            let stated = [
                held.structure.is_some().then(|| request.key("structure")),
                (!held.extensions.is_empty()).then(|| request.key("extensions")),
                (!held.settings.is_empty()).then(|| request.key("settings")),
                held.limits.temp_file_percent.map(|_| request.keys(&["limits", "tempFilePercent"])),
            ];
            let reason = format!("{} reads `{key}` as `existing`, which never changes a database. Remove this field, or state `adopt` to manage the database", at.subject);
            let named = at.keys(&["resources", key.as_ref()]);
            Some(stated.into_iter().flatten().map(move |field| Refusal { related: Box::new([named.clone()]), ..field.refuse(reason.clone()) }))
        }
        _ => None,
    });
    settings.chain(resources.iter().filter_map(misstated)).chain(ignored.flatten()).collect()
}

// --- [WORKLOADS]

pub(crate) fn check_workloads(root: &Site, containers: &[Container], daemons: &[Daemon]) -> impl Iterator<Item = Refusal> {
    let scopes = daemons.iter().map(|daemon| (&daemon.id, daemon.scope_at(root))).collect::<BTreeMap<_, _>>();
    let looped = cycles(daemons.iter().flat_map(|daemon| daemon.after.iter().map(move |former| (&daemon.id, former))));
    let daemons = root.rows("daemons", daemons).flat_map(move |(at, daemon)| {
        let (id, scope) = (&daemon.id, daemon.scope_at(&at));
        let unordered = daemon.after.iter().filter_map(|former| match scopes.get(former) {
            None => Some(format!("`{id}` starts after `{former}`, which is not declared beside it")),
            Some(&other) => (other != scope)
                .then(|| format!("`{id}` runs in the `{scope}` scope and `{former}` in the `{other}` scope, whose service managers do not wait for each other. State one `scope` for both")),
        });
        let circular = looped.contains(id).then(|| format!("`{id}` starts after itself, through what `after` lists"));
        let ordered = unordered.chain(circular).map(|reason| at.key("after").refuse(reason));
        ordered.chain(daemon.check(&at)).collect_vec()
    });
    root.rows("containers", containers).filter_map(|(at, container)| container.check(&at)).chain(daemons)
}

fn check_reserved(Scope { environment, site, .. }: &Scope<'_>) -> impl Iterator<Item = Refusal> {
    site.rows("daemons", &environment.daemons).filter_map(|(at, daemon)| {
        let purpose = match daemon.id.name().as_ref() {
            BACKUP => Some("archive databases on a schedule"),
            OUTBOX_RELAY => Some("deliver PostgreSQL messages"),
            _ => None,
        }?;
        Some(at.key("id").refuse(format!("the engine installs a `{}` of its own to {purpose}. Choose another name", daemon.id)))
    })
}

// --- [MACHINES]

fn check_machines(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, routes, .. } = scope;
    let machines = site.rows("machines", &environment.machines).flat_map(|(at, machine)| machine.check(&at, scope));
    let reserved = environment.reserved_ports(routes.iter().map(|(_, route)| route)).collect::<BTreeSet<_>>();
    let shared = repeated(reserved, |(machine, port)| format!("public routes enter `{machine}` on TCP port {port}. Use another port for SSH"));
    let ingress = environment.ingress.as_ref().map(|ingress| (site.keys(&["ingress", "machine"]), &ingress.machine));
    let unlocated = ingress.into_iter().filter_map(|(at, machine)| Some(at.refuse(scope.absent(machine)?)));
    machines.chain(check_jumps(scope)).chain(unlocated).chain(shared).collect()
}

fn check_retirements(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, .. } = scope;
    let refused = site.rows("retireMachines", &environment.retire_machines).filter_map(|(at, retirement @ Retirement { machine, .. })| match scope.absent(machine) {
        None => {
            let reason = format!("`{machine}` is still declared. Remove it from `machines` to retire it");
            Some(Refusal { related: Box::new([Site::from(machine)]), ..at.key("machine").refuse(reason) })
        }
        Some(_) => retirement.check(&at),
    });
    refused.chain(listed(&site.key("retireMachines"), environment.retire_machines.iter().map(|retirement| &retirement.machine))).collect()
}

// --- [ADDRESSES]

fn check_zones(Scope { environment, .. }: &Scope<'_>) -> Vec<Refusal> {
    divided(environment.zones().map(|(at, zone)| (zone.id(), zone, at)), |zone| format!("`{zone}` is one zone, and `{}` states it differently elsewhere", environment.id))
}

fn check_backups(Scope { environment, site, .. }: &Scope<'_>) -> Option<Refusal> {
    let schedule @ BackupSchedule { every, .. } = environment.backup.as_ref()?.schedule?;
    let is_overlong = schedule.limit() > every.into();
    is_overlong.then(|| site.keys(&["backup", "schedule", "within"]).refuse(format!("is longer than the {every} between two runs")))
}

fn check_scrapes(Scope { environment, site, .. }: &Scope<'_>) -> Vec<Refusal> {
    let scrapes = site.rows("prometheus", &environment.prometheus);
    let endpoints = repeated(scrapes.clone().map(|(at, scrape)| (&scrape.endpoint, at.key("endpoint"))), |endpoint| format!("another entry already reads `{endpoint}`"));
    let services = repeated(scrapes.map(|(at, scrape)| (&scrape.service, at.key("service"))), |service| format!("another endpoint already reports as `{service}`"));
    iter::chain(endpoints, services).collect()
}

fn check_alerts(Scope { environment, site, .. }: &Scope<'_>) -> Vec<Refusal> {
    let names = site.rows("alerts", &environment.alerts).filter_map(|(at, alert)| Some((alert.rule.as_ref().split_once('=')?.0, at.key("rule"))));
    repeated(names, |name| format!("another rule is already named `{name}`"))
}

pub(crate) fn divided<K: Ord + Clone, V: PartialEq>(stated: impl IntoIterator<Item = (K, V, Site)>, reason: impl Fn(&K) -> String) -> Vec<Refusal> {
    let objects = grouped::<_, _, Vec<_>>(stated.into_iter().map(|(object, value, at)| (object, [(value, at)])));
    let differing = objects.into_iter().filter(|(_, rows)| !rows.iter().map(|(value, _)| value).all_equal());
    repeated(differing.flat_map(|(object, rows)| rows.into_iter().map(move |(_, at)| (object.clone(), at))), reason)
}
