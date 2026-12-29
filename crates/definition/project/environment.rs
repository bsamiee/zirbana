use core::{iter, mem::discriminant, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;

use crate::app::App;
use crate::container::Container;
use crate::daemon::{BACKUP, BACKUP_PRUNE, COLLECTOR, Daemon, LIVENESS, MONITOR, OUTBOX_RELAY, WORKLOADS};
use crate::errors::{Refusal, Site, Subject, grouped, listed, repeated};
use crate::hosting::{HostedService, Instance, Place, SelfHostedService, Workload};
use crate::machine::assets::{self, Asset, Disk, DiskSnapshot, Image, ReservedAddress};
use crate::machine::upkeep::Maintenance;
use crate::machine::{Machine, Reach, Retirement, check_jumps};
use crate::monitoring::{Monitoring, Objective};
use crate::names::{Domain, Key, Name, VariableName};
use crate::network::{Subnet, Vpc};
use crate::project::{Declaration, DeclarationIndex, Document, cycles};
use crate::provider::{DnsZone, ProviderName, Store, google};
use crate::quantities::{Duration, Interval};
use crate::reference::{Address, Adoption, Id, Kind, Origin, ProcessReference, Segment};
use crate::resource::Request;
use crate::resource::postgres::{self, check_settings};
use crate::resource::queue::Role;
use crate::route::{Addressed, Edge, Ingress, Route};
use crate::schema::{builder, record};
use crate::secrets::Sources;
use crate::telemetry::{Alert, AlertReceiver, Collection, Scrape, Telemetry};
use crate::values::{ProgramValue, SettingValue};
use crate::volume::{self, Volume};
use crate::{app::process::Process, app::source::ImageRepository};
use crate::{hosting, network, route};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Deployment environment with its own machines, services, application settings, and routes.", transform = builder(&["id"]))]
pub struct Environment {
    pub id: Id<{ Kind::Environment }>,
    #[serde(skip)]
    #[schemars(skip)]
    pub preview: bool = false,
    #[serde(skip)]
    #[schemars(skip)]
    pub preview_routes: BTreeMap<Domain, Domain> = BTreeMap::new(),
    #[schemars(description = "Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.")]
    pub postgres: BTreeMap<String, SettingValue> = BTreeMap::new(),
    #[schemars(description = "Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it.")]
    pub zone: Option<DnsZone> = None,
    #[schemars(description = "Label added to route subdomains so environments can share a DNS zone.")]
    pub label: Option<Name> = None,
    #[schemars(description = "Machines available to this environment. Each machine belongs to one environment.")]
    pub machines: Vec<Machine> = Vec::new(),
    #[schemars(description = "Recurring window for security and Docker updates and the reboots they require.")]
    pub maintenance: Option<Maintenance> = None,
    #[schemars(description = "SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub operators: Vec<ipnet::IpNet> = Vec::new(),
    #[schemars(description = "Disks owned independently of any machine.")]
    pub disks: Vec<Disk> = Vec::new(),
    #[schemars(description = "Named storage mounted by processes, containers and service instances.")]
    pub volumes: Vec<Volume> = Vec::new(),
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
    #[schemars(description = "Secret source overrides for this environment, inheriting other scopes from the backend.")]
    pub secrets: Sources = Sources { .. },
    #[schemars(description = "Overrides for default self-hosted service implementations.")]
    pub self_hosted: Vec<SelfHostedService> = Vec::new(),
    #[schemars(description = "Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.")]
    pub registry: Option<ImageRepository> = None,
    #[schemars(description = "Destination and schedule of recovery copies of databases, key-value stores, buckets, and volumes.")]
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
    #[schemars(description = "Collect metrics, container output and service journals on each machine continuously.")]
    pub collection: Option<Collection> = None,
    #[schemars(description = "Prometheus endpoints to scrape while observing the environment.")]
    pub prometheus: Vec<Scrape> = Vec::new(),
    #[schemars(description = "Limits on stored metrics, which `telemetry alert` judges.")]
    pub alerts: Vec<Alert> = Vec::new(),
    #[schemars(description = "Destinations for environment alerts, routed by severity. The last declaration of a receiver name takes effect.")]
    pub receivers: Vec<AlertReceiver> = Vec::new(),
    #[schemars(description = "Availability objectives and their burn rate rules.")]
    pub objectives: Vec<Objective> = Vec::new(),
    #[schemars(description = "Placement, lifetime, and default rules of unattended monitoring.")]
    pub monitoring: Option<Monitoring> = None,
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
    pub fn alert_receivers(&self) -> impl Iterator<Item = &AlertReceiver> { self.receivers.iter().rev().unique_by(|receiver| &receiver.name) }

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
        let subnets = root.rows("networks", &self.networks).flat_map(|(at, network)| {
            at.rows("subnets", &network.subnets).flat_map(move |(at, subnet)| {
                let address = Address::from(&network.id).child(Segment::Subnet(subnet.cidr));
                let nat = subnet.nat.as_ref().map(|nat| Declaration::new(address.child(Segment::Gateway), at.key("nat")).managed(&nat.origin, &nat.options));
                iter::chain([Declaration::new(address, at).managed(&subnet.origin, &subnet.options)], nat)
            })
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
            let (origin, options) = zone.managed().unzip();
            Declaration { address: Address::from(zone.id()), at: at.key(zone.tag()), options, origin: origin.unwrap_or(&Origin::Create) }
        });
        declared!(self, root, machines, disks, volumes, snapshots, addresses, images, networks, instances, containers, daemons).chain(subnets).chain(routes).chain(zones).collect()
    }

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

    #[must_use]
    pub fn operator_ranges<'environment>(&'environment self, network: Option<&'environment Vpc>) -> &'environment [ipnet::IpNet] {
        network.map(|network| network.operators.as_slice()).filter(|ranges| !ranges.is_empty()).unwrap_or(&self.operators)
    }

    fn guarded<'environment>(&'environment self, network: &'environment Vpc) -> impl Iterator<Item = &'environment Machine> {
        self.members(network).filter(|machine| machine.capacity.security_groups().is_empty())
    }

    pub fn ingress_ports(&self, network: &Vpc, ingress: Option<&Ingress>) -> impl Iterator<Item = u16> + Clone + use<> {
        let entered = ingress.filter(|gateway| self.guarded(network).any(|machine| machine.id == gateway.machine));
        entered.map(Ingress::ports).into_iter().flatten()
    }

    pub fn reserved_ports<'route>(&self, routes: impl IntoIterator<Item = &'route Addressed>) -> impl Iterator<Item = ((Id<{ Kind::Machine }>, NonZero<u16>), Site)> {
        let entrance = Site::from(&self.id).key("ingress");
        let entered = self.public_ingress(routes).into_iter().flat_map(|ingress| ingress.ports().filter_map(NonZero::new).map(move |port| (ingress.machine.clone(), port)));
        let logins = self.machines.iter().filter_map(|machine| {
            let at = Site::from(&machine.id);
            let (login, source) = match machine.reach() {
                Reach::Direct(_, login) => (login, at.keys(&["capacity", "ssh", "port"])),
                Reach::Created(login) | Reach::Found(login) => (login, at.keys(&["connection", "port"])),
                Reach::Priced => return None,
            };
            Some(((machine.id.clone(), login.port), source))
        });
        entered.map(move |claim| (claim, entrance.clone())).chain(logins)
    }

    pub fn public_ssh<'environment>(&'environment self, network: &'environment Vpc) -> impl Iterator<Item = (&'environment Machine, NonZero<u16>)> {
        self.guarded(network).filter_map(|machine| Some((machine, machine.server().filter(|login| login.private != Some(true))?.port)))
    }
}

#[derive(Debug)]
pub(crate) struct Scope<'document> {
    document: &'document Document,
    pub(crate) environment: &'document Environment,
    pub(crate) site: Site,
    pub(crate) running: Vec<&'document App>,
    pub(crate) routes: Vec<(Site, Addressed)>,
    pub(crate) unaddressed: Vec<Refusal>,
    apps: &'document DeclarationIndex<'document, Id<{ Kind::App }>, App>,
    machines: DeclarationIndex<'document, Id<{ Kind::Machine }>, Machine>,
    declared: BTreeSet<&'document Address>,
}

impl<'document> Scope<'document> {
    pub(crate) fn new(
        document: &'document Document,
        environment: &'document Environment,
        apps: &'document DeclarationIndex<'document, Id<{ Kind::App }>, App>,
        declarations: &'document [Declaration<'document>],
    ) -> Self {
        let (routes, unaddressed) = environment.addressed_routes(&document.apps);
        Self {
            document,
            environment,
            site: Site::from(&environment.id),
            running: document.apps.iter().filter(|app| environment.runs(&app.id)).collect(),
            routes,
            unaddressed,
            apps,
            machines: DeclarationIndex::new(&environment.machines, |machine| &machine.id),
            declared: declarations.iter().map(|declaration| &declaration.address).collect(),
        }
    }

    pub(crate) fn absent(&self, id: impl Into<Address>) -> Option<String> {
        let address = id.into();
        (!self.declared.contains(&address)).then(|| format!("`{}` holds no `{address}`", self.environment.id))
    }

    pub(crate) fn machine(&self, id: &Id<{ Kind::Machine }>) -> Option<&'document Machine> { self.machines.find(id).ok().flatten() }

    pub(crate) fn app(&self, app: &Id<{ Kind::App }>) -> Result<Option<&'document App>, String> {
        let found = self.apps.find(app)?;
        self.environment.runs(app).then_some(found).ok_or_else(|| format!("`{app}` does not run in `{}`", self.environment.id))
    }

    pub(crate) fn process(&self, reference: &ProcessReference) -> Result<Option<&'document Process>, String> { self.app(&reference.app)?.map(|app| app.declared(&reference.process)).transpose() }
}

#[record]
#[schemars(description = "Values of one app that differ in an environment.", transform = builder(&["app"]))]
pub struct Override {
    #[schemars(description = "App receiving the overrides.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Replacement values keyed by the app's plain setting names.")]
    pub settings: BTreeMap<Key, SettingValue> = BTreeMap::new(),
    #[schemars(description = "Databases and buckets made elsewhere on the server that serves the app, by the app's resource key. \
        `existing` gives the app a login and changes nothing else. `adopt` takes over the object and the login with its name.")]
    pub resources: BTreeMap<Key, Origin> = BTreeMap::new(),
}

#[record]
#[schemars(description = "Store and policy for recovery copies of durable data.", transform = builder(&["store"]))]
pub struct Backups {
    #[schemars(description = "Existing bucket, separate from the backend's state.")]
    pub store: Store,
    #[schemars(description = "Copies to take while the engine keeps running. Omit to take copies on request.")]
    pub schedule: Option<BackupSchedule> = None,
    #[schemars(description = "Duration of the object lock placed on every completed archive, starting at upload.")]
    pub lock: Option<Duration> = None,
    #[schemars(description = "Distinct credential used to remove expired archives and unfinished uploads.")]
    pub deletion: Option<ArchiveDeletion> = None,
}

#[record]
pub struct ArchiveDeletion {
    #[schemars(description = "Credential variable prefix for deletion. The writer uses a different credential.")]
    pub credential: VariableName,
    #[schemars(description = "Machine that runs retention. It must not write archives. Omit to run retention through the operator.")]
    pub on: Option<Id<{ Kind::Machine }>> = None,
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

pub(crate) fn check(scopes: &[Scope<'_>]) -> impl Iterator<Item = Refusal> {
    let within = scopes.iter().flat_map(|scope| {
        let Scope { environment, site, unaddressed, .. } = scope;
        let zones = divided(environment.zones().map(|(at, zone)| (zone.id(), zone, at)), |zone| format!("`{zone}` is one zone, and `{}` states it differently elsewhere", environment.id));
        check_apps(scope)
            .into_iter()
            .chain(check_overrides(scope))
            .chain(check_workloads(site, &environment.containers, &environment.daemons))
            .chain(check_machines(scope))
            .chain(check_retirements(scope))
            .chain(assets::check(scope))
            .chain(volume::environment(scope))
            .chain(network::check(scope))
            .chain(hosting::check(scope))
            .chain(hosting::check_hosted(site, &environment.hosted))
            .chain(listed(&site.key("selfHosted"), &environment.self_hosted))
            .chain(check_settings(site.key("postgres"), &environment.postgres))
            .chain(zones)
            .chain(unaddressed.iter().cloned())
            .chain(route::check(scope))
            .chain(check_telemetry(scope))
            .chain(check_backups(scope))
    });
    iter::chain(route::hosts(scopes), within)
}

// --- [APPS]

fn received<'app>(apps: impl IntoIterator<Item = &'app App>) -> BTreeSet<Address> {
    apps.into_iter().flat_map(App::queues).filter(|&(_, role, _)| role == Role::Receiver).map(|(.., queue)| queue).collect()
}

fn check_apps(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { document, environment, site, running, .. } = scope;
    let stated = environment.apps.iter().flatten();
    let unknown = site.rows("apps", stated.clone()).filter_map(|(at, app)| Some(at.refuse(scope.app(app).err()?)));
    let missing = &received(&document.apps) - &received(running.iter().copied());
    let queues = running.iter().flat_map(|app| app.queues().map(move |(key, _, queue)| (app.request_site(key), queue)));
    let unreceived = queues.filter(|(_, queue)| missing.contains(queue));
    let unreceived = unreceived.map(|(at, queue)| at.refuse(format!("`{}` runs no app that receives `{queue}`. Add the receiver to its `apps`", environment.id)));
    unknown.chain(listed(&site.key("apps"), stated)).chain(unreceived).collect()
}

fn check_overrides(scope: &Scope<'_>) -> Vec<Refusal> {
    let stated = &scope.environment.overrides;
    let rows = scope.site.rows("overrides", stated).map(|(at, row)| (at, row, scope.app(&row.app))).collect_vec();
    let refused = rows.iter().flat_map(|(at, row, found)| match found {
        Ok(found) => found.map_or_default(|app| check_override(at, row, app)),
        Err(reason) => vec![at.key("app").refuse(reason.clone())],
    });
    let taken = rows.iter().filter_map(|(at, row, found)| Some((at, row, found.as_ref().ok()?.as_ref()?)));
    let taken = taken.flat_map(|(at, row, app)| row.resources.iter().filter_map(move |(key, origin)| Some((app.address(key)?, origin, at.keys(&["resources", key.as_ref()])))));
    let divided = divided(taken, |address| format!("`{address}` is one object, and another override names a different one"));
    refused.chain(listed(&scope.site.key("overrides"), stated.iter().map(|row| &row.app))).chain(divided).collect()
}

fn check_override(at: &Site, Override { app, settings, resources }: &Override, found: &App) -> Vec<Refusal> {
    let settings = settings.iter().filter_map(|(key, value)| {
        let reason = match found.settings.get(key).map(|setting| setting.plain(false)) {
            Some(Some(default)) if discriminant(default) == discriminant(value) => found.unreadable(value)?.to_owned(),
            Some(Some(default)) => format!("`{app}` states `{key}` as {}, and its generated reader expects that type of value", <&str>::from(default)),
            Some(None) => format!("`{key}` is a secret, whose value the secret store holds"),
            None => format!("`{app}` has no setting `{key}`"),
        };
        Some(at.keys(&["settings", key.as_ref()]).refuse(reason))
    });
    let resources = resources.iter().flat_map(|(key, origin)| {
        let named = at.keys(&["resources", key.as_ref()]);
        let refuse = |reason: String| vec![named.clone().refuse(reason)];
        match (found.resources.get(key), origin) {
            (None, _) => refuse(format!("`{app}` requests no `{key}`")),
            (Some(Request::Postgres(held)), Origin::Existing(_)) => {
                let publishing = found.resources.keys().find(|&sent| found.publishing_database(sent) == Some(key));
                let publishing = publishing.map(|sent| format!("`{sent}` keeps its messages in tables of `{key}`, and `existing` never changes a database. `adopt` takes it over"));
                let unread = format!("{} reads `{key}` as `existing`, which never changes a database. Remove this field, or state `adopt` to manage the database", at.subject);
                let unread = |is_stated: bool| is_stated.then(|| unread.clone());
                let ignored = found.request_site(key).key("postgres").faults([
                    (&["structure"], unread(held.structure.is_some())),
                    (&["extensions"], unread(!held.extensions.is_empty())),
                    (&["settings"], unread(!held.settings.is_empty())),
                    (&["limits", "tempFilePercent"], unread(held.limits.temp_file_percent.is_some())),
                ]);
                publishing.map_or_default(refuse).into_iter().chain(ignored.map(|refusal| refusal.beside(named.clone()))).collect()
            }
            (Some(Request::Postgres(_)), Origin::Adopt(Adoption { id: login, .. })) if postgres::reserves_login(login) =>
                refuse(format!("PostgreSQL reserves the login `{login}`, which `adopt` takes over with the database. `existing` gives the app a login of its own")),
            (Some(Request::Postgres(_) | Request::Bucket(_)), Origin::Adopt(Adoption { mark: Some(_), .. })) =>
                refuse(format!("`{key}` is stored on a server and carries no mark. State its name alone")),
            (Some(Request::Postgres(_) | Request::Bucket(_)), Origin::Create) => refuse(format!("state the native ID of `{key}` as `existing` or `adopt`")),
            (Some(Request::Postgres(_) | Request::Bucket(_)), Origin::Existing(_) | Origin::Adopt(_)) => Vec::new(),
            (Some(_), _) => refuse(format!("`{key}` is neither a database nor a bucket")),
        }
    });
    settings.chain(resources).collect()
}

// --- [WORKLOADS]

pub(crate) fn check_workloads(root: &Site, containers: &[Container], daemons: &[Daemon]) -> impl Iterator<Item = Refusal> {
    let targets = daemons.iter().map(|daemon| (&daemon.id, (daemon.scope_at(root), daemon.schedule.is_some()))).collect::<BTreeMap<_, _>>();
    let looped = cycles(daemons.iter().flat_map(|daemon| daemon.after.iter().map(move |former| (&daemon.id, former))));
    let daemons = root.rows("daemons", daemons).flat_map(move |(at, daemon)| {
        let (id, scope) = (&daemon.id, daemon.scope_at(&at));
        let unordered = daemon.after.iter().filter_map(|former| match targets.get(former) {
            None => Some(format!("`{id}` starts after `{former}`, which is not declared beside it")),
            Some((_, true)) => Some(format!("`{id}` starts after `{former}`, which runs to completion on a schedule")),
            Some(&(other, false)) => (other != scope)
                .then(|| format!("`{id}` runs in the `{scope}` scope and `{former}` in the `{other}` scope, whose service managers do not wait for each other. State one `scope` for both")),
        });
        let circular = looped.contains_key(id).then(|| format!("`{id}` starts after itself, through what `after` lists"));
        let ordered = unordered.chain(circular).map(|reason| at.key("after").refuse(reason));
        let reserved = match id.name().as_ref() {
            BACKUP => Some("archive durable data"),
            BACKUP_PRUNE => Some("expire archives"),
            COLLECTOR => Some("collect observations"),
            LIVENESS => Some("restart unresponsive routed containers"),
            MONITOR => Some("evaluate and deliver alerts"),
            OUTBOX_RELAY => Some("deliver PostgreSQL messages"),
            WORKLOADS => Some("run scheduled and on-demand commands"),
            _ => None,
        };
        let reserved = reserved.filter(|_| root.subject != Subject::Local || id.name().as_ref() == WORKLOADS);
        let reserved = reserved.map(|purpose| at.key("id").refuse(format!("the engine installs a `{id}` of its own to {purpose}. Choose another name")));
        ordered.chain(daemon.check(&at)).chain(reserved).chain(check_selectors(&at, &daemon.env)).collect_vec()
    });
    root.rows("containers", containers).flat_map(|(at, container)| container.check(&at).chain(check_selectors(&at, &container.env))).chain(daemons)
}

fn check_selectors(at: &Site, env: &BTreeMap<impl AsRef<str>, ProgramValue>) -> Vec<Refusal> {
    let missing = |part: &ProgramValue| match part {
        ProgramValue::ConnectionField { app, .. } | ProgramValue::AppSetting { app, .. } => app.is_none().then_some("name the app that supplies this value with `app`"),
        ProgramValue::NamedSecret { .. } | ProgramValue::PublicUrl { .. } | ProgramValue::MachineAddress { .. } | ProgramValue::Text(_) | ProgramValue::Join { .. } => None,
    };
    env.iter().flat_map(|(name, value)| value.located(move || at.keys(&["env", name.as_ref()]), missing)).map(|(site, reason)| site.refuse(reason)).collect()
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
        None => Some(at.key("machine").refuse(format!("`{machine}` is still declared. Remove it from `machines` to retire it")).beside(Site::from(machine))),
        Some(_) => retirement.check(&at),
    });
    refused.chain(listed(&site.key("retireMachines"), environment.retire_machines.iter().map(|retirement| &retirement.machine))).collect()
}

// --- [OBSERVATION]

fn check_telemetry(scope: &Scope<'_>) -> impl Iterator<Item = Refusal> {
    let Scope { environment, site, .. } = scope;
    let scrapes = site.rows("prometheus", &environment.prometheus);
    let endpoints = repeated(scrapes.clone().map(|(at, scrape)| (&scrape.endpoint, at.key("endpoint"))), |endpoint| format!("another entry already reads `{endpoint}`"));
    let targets = repeated(scrapes.map(|(at, scrape)| (scrape.identity(), at.key("instance"))), |target| format!("another endpoint already reports as `{target}`"));
    let rules = site.rows("alerts", &environment.alerts).filter_map(|(at, alert)| Some((alert.rule.as_ref().split_once('=')?.0, at.key("rule"))));
    let objectives = site.rows("objectives", &environment.objectives);
    let names = repeated(objectives.clone().map(|(at, held)| (&held.name, at.key("name"))), |name| format!("another objective is already named `{name}`"));
    let monitor = environment.monitoring.as_ref();
    let rehearsals = monitor.and_then(|monitor| monitor.rehearsals.as_ref());
    let missing = rehearsals.filter(|_| environment.backup.is_none()).map(|_| site.keys(&["monitoring", "rehearsals"]).refuse("a restore rehearsal needs a backup store"));
    let assignments = [
        (site.keys(&["collection", "store", "on"]), environment.collection.as_ref().and_then(|held| held.store.as_ref()).map(|store| &store.on)),
        (site.keys(&["monitoring", "on"]), monitor.and_then(|held| held.on.as_ref())),
        (site.keys(&["monitoring", "probeFrom"]), monitor.and_then(|held| held.probe_from.as_ref())),
        (site.keys(&["monitoring", "rehearsals", "on"]), rehearsals.and_then(|held| held.on.as_ref())),
    ];
    let absent = assignments.into_iter().chain(objectives.map(|(at, held)| (at.key("on"), held.on.as_ref()))).filter_map(move |(at, machine)| {
        let machine = machine?;
        let unassigned = scope.machine(machine).is_some_and(|machine| machine.reach() == Reach::Priced);
        Some(at.refuse(scope.absent(machine).or_else(|| unassigned.then(|| format!("{machine} has a price but no deployment target")))?))
    });
    endpoints.into_iter().chain(targets).chain(repeated(rules, |name| format!("another rule is already named `{name}`"))).chain(names).chain(missing).chain(absent)
}

// --- [BACKUPS]

fn check_backups(Scope { document, environment, site, .. }: &Scope<'_>) -> Vec<Refusal> {
    let refused = environment.backup.iter().flat_map(|Backups { store, schedule, lock, deletion }| {
        let at = site.key("backup");
        let unfit = matches!(store, Store::Postgres(_)).then(|| at.key("store").refuse("a PostgreSQL store holds state alone. Backups need object storage"));
        let shared = document.state.as_ref().filter(|state| state.shares_bucket(store));
        let shared = shared.map(|_| at.key("store").refuse("the backend keeps its state in this bucket. Backups need another").beside(Site::from(Subject::Backend).key("state")));
        let overlong = schedule.filter(|schedule| schedule.limit() > schedule.every.into());
        let overlong = overlong.map(|BackupSchedule { every, .. }| at.keys(&["schedule", "within"]).refuse(format!("is longer than the {every} between two runs")));
        let unsupported = lock.filter(|_| !matches!(store, Store::Aws(_) | Store::Backblaze(_) | Store::Compatible(_)));
        let unsupported = unsupported.map(|_| at.key("lock").refuse("the selected store does not support an object lock on an individual archive"));
        let repeated = deletion.as_ref().filter(|deletion| store.credential_scope() == Some(&deletion.credential));
        let repeated = repeated.map(|_| at.keys(&["deletion", "credential"]).refuse("must name a different credential from the archive writer"));
        let unknown = deletion
            .as_ref()
            .and_then(|deletion| deletion.on.as_ref())
            .filter(|machine| schedule.is_none() || !environment.machines.iter().any(|declared| declared.id == **machine))
            .map(|machine| at.keys(&["deletion", "on"]).refuse(format!("retention on {machine} needs a declared machine and a backup schedule")));
        [unfit, shared, overlong, unsupported, repeated, unknown].into_iter().flatten()
    });
    refused.collect()
}

// --- [SHARED_OBJECTS]

pub(crate) fn divided<K: Ord, V: PartialEq>(stated: impl IntoIterator<Item = (K, V, Site)>, reason: impl Fn(&K) -> String) -> Vec<Refusal> {
    let objects = grouped::<_, _, Vec<_>>(stated.into_iter().map(|(object, value, at)| (object, [(value, at)])));
    let differing = objects.into_iter().filter(|(_, rows)| !rows.iter().map(|(value, _)| value).all_equal());
    differing.filter_map(|(object, rows)| Refusal::among(rows.into_iter().map(|(_, at)| at), |_| reason(&object))).collect()
}
