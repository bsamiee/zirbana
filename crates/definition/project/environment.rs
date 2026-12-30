use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana_rollouts::autoscaling;
use zirbana_rollouts::rollout::{Bake, Limits, Strategy};

use crate::app::{App, process::Process};
use crate::backups::Backups;
use crate::builds::Builds;
use crate::cluster::Cluster;
use crate::container::Container;
use crate::daemon::Daemon;
use crate::errors::{InvalidValue, Refusal, Site, grouped};
use crate::filesystem::{self, SharedFilesystem};
use crate::grant::Grant;
use crate::hosting::{HostedService, Instance, Place, Replicas, SelfHostedService, Workload};
use crate::machine::assets::{Asset, Disk, DiskSnapshot, Image, ReservedAddress};
use crate::machine::upkeep::{AutomaticRecovery, Maintenance, Recovery};
use crate::machine::{Machine, MachinePool, MachineReference, Reach, Retirement};
use crate::monitoring::{Indicator, Monitoring, Objective};
use crate::names::{Hostname, Name};
use crate::network::{Mesh, Subnet, Vpc};
use crate::overrides::Override;
use crate::provider::{DnsZone, ProviderName, google};
use crate::quantities::Duration;
use crate::reference::{Address, Declaration, Id, Kind, Origin, ProcessReference, Segment, declared};
use crate::registry::ImageRepository;
use crate::route::{Acme, Addressed, Challenge, Edge, Ingress, Issuance, Route, Target, Unprovable, Visibility};
use crate::schema::{builder, record};
use crate::secrets::Sources;
use crate::telemetry::{Alert, AlertReceiver, Collection, Scrape, Telemetry};
use crate::values::SettingValue;
use crate::volume::Volume;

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
    pub preview_routes: BTreeMap<Hostname, Hostname> = BTreeMap::new(),
    #[schemars(description = "Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.")]
    pub postgres: BTreeMap<String, SettingValue> = BTreeMap::new(),
    #[schemars(description = "Default DNS zone for routes that omit their own zone. The only process that listens in this environment answers at the zone itself until a route names it.")]
    pub zone: Option<DnsZone> = None,
    #[schemars(description = "Label added to route subdomains so environments can share a DNS zone.")]
    pub label: Option<Name> = None,
    #[schemars(description = "Machines available to this environment. Each machine belongs to one environment.")]
    pub machines: Vec<Machine> = Vec::new(),
    #[schemars(description = "Machines that the engine orders while the others lack room, and retires once the work fits without them.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub machine_pools: Vec<MachinePool> = Vec::new(),
    #[schemars(description = "Kubernetes clusters available to processes of this environment.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clusters: Vec<Cluster> = Vec::new(),
    #[schemars(description = "Recurring window for security and Docker updates and the reboots they require.")]
    pub maintenance: Option<Maintenance> = None,
    #[schemars(description = "What controllers do when a machine is lost. State `manual` to leave each act to a person.")]
    pub recovery: Recovery = Recovery::Automatic(AutomaticRecovery { .. }),
    #[schemars(description = "SSH source CIDRs for host and provider firewalls. A network with its own operators uses those instead.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub operators: Vec<ipnet::IpNet> = Vec::new(),
    #[schemars(description = "Disks owned independently of any machine.")]
    pub disks: Vec<Disk> = Vec::new(),
    #[schemars(description = "Filesystems that several machines of this environment mount over NFS.")]
    pub shared_filesystems: Vec<SharedFilesystem> = Vec::new(),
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
    #[schemars(description = "Encrypted network that the machines of this environment join. Defaults to the backend's `mesh`.")]
    pub mesh: Option<Mesh> = None,
    #[schemars(description = "Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.")]
    pub hosted: Vec<HostedService> = Vec::new(),
    #[schemars(description = "Secret source overrides for this environment, inheriting other scopes from the backend.")]
    pub secrets: Sources = Sources { .. },
    #[schemars(description = "Overrides for default self-hosted service implementations.")]
    pub self_hosted: Vec<SelfHostedService> = Vec::new(),
    #[schemars(description = "Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.")]
    pub registry: Option<ImageRepository> = None,
    #[schemars(description = "Builders and shared steps of this environment. What it leaves out comes from the backend's `builds`.")]
    pub builds: Builds = Builds { .. },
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
    #[schemars(description = "Entrances that receive the requests for all routes in this environment.")]
    pub ingress: Option<Ingress> = None,
    #[schemars(description = "Override the telemetry collector for this environment.")]
    pub telemetry: Option<Telemetry> = None,
    #[schemars(description = "Collect metrics, container output and service journals on each machine continuously. Alerts, objectives over requests, limits of a rollout and ranges of copies by use \
        collect them by themselves.")]
    pub collection: Option<Collection> = None,
    #[schemars(description = "Prometheus endpoints to scrape while observing the environment.")]
    pub prometheus: Vec<Scrape> = Vec::new(),
    #[schemars(description = "Limits on stored metrics, which `telemetry alert` judges.")]
    pub alerts: Vec<Alert> = Vec::new(),
    #[schemars(description = "Destinations for environment alerts, routed by severity. The last declaration of a receiver name takes effect.")]
    pub receivers: Vec<AlertReceiver> = Vec::new(),
    #[schemars(description = "Shares of probes or requests that have to be answered well, and their burn rate rules.")]
    pub objectives: Vec<Objective> = Vec::new(),
    #[schemars(description = "Placement, lifetime, and default rules of unattended monitoring.")]
    pub monitoring: Option<Monitoring> = None,
    #[schemars(description = "Settings of one app that differ here, and the objects its requests are bound to.")]
    pub overrides: Vec<Override> = Vec::new(),
    #[schemars(description = "Objects that environments of other backends can use.")]
    pub grants: Vec<Grant> = Vec::new(),
    #[schemars(description = "Containers deployed in this environment.")]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs to run under the host service manager.")]
    pub daemons: Vec<Daemon> = Vec::new(),
}

impl Environment {
    pub fn alert_receivers(&self) -> impl Iterator<Item = &AlertReceiver> { self.receivers.iter().rev().unique_by(|receiver| &receiver.name) }

    #[must_use]
    pub fn is_observed(&self) -> bool {
        let is_scaled = |rule: &Place| matches!(&rule.replicas, Replicas::Autoscale(policy) if policy.targets().into_iter().any(|target| !matches!(target, autoscaling::Target::QueueAge(_))));
        let is_limited = |stated: &Override| {
            let limits = stated.rollout.as_ref().and_then(|strategy| strategy.bake.as_ref()).map(Bake::limits);
            limits.is_some_and(|Limits { errors, latency, restarts, .. }| errors.is_some() || latency.is_some() || restarts.is_some())
        };
        let is_counted = |objective: &Objective| matches!(objective.of, Indicator::Requests { .. });
        let is_declared = self.collection.is_some() || self.monitoring.is_some() || !self.alerts.is_empty() || !self.receivers.is_empty();
        is_declared || self.place.iter().any(is_scaled) || self.overrides.iter().any(is_limited) || self.objectives.iter().any(is_counted)
    }

    #[must_use]
    pub(crate) fn with_pool_members(self) -> Self {
        let members = self.machine_pools.iter().flat_map(MachinePool::members).collect_vec();
        let networks = self.networks.into_iter().map(|network| {
            let subnets = network.subnets.into_iter().map(|subnet| {
                let is_joining = |member: &Machine| matches!(subnet.machines.iter().filter(|reference| reference.includes(member)).collect_vec().as_slice(), [MachineReference::Pool(_)]);
                let joined = members.iter().filter(|member| is_joining(member)).map(|member| MachineReference::from(member.id.clone())).collect_vec();
                Subnet { machines: subnet.machines.into_iter().chain(joined).collect(), ..subnet }
            });
            Vpc { subnets: subnets.collect(), ..network }
        });
        let networks = networks.collect();
        let machines = self.machines.into_iter().filter(Machine::is_permanent).chain(members).collect();
        Self { machines, networks, ..self }
    }

    pub(crate) fn machine_sites(&self) -> impl Iterator<Item = (Site, &Machine)> + Clone {
        let root = Site::from(&self.id);
        let pools = root.rows("machinePools", &self.machine_pools).map(|(at, pool)| (&pool.id, at)).collect::<BTreeMap<_, _>>();
        root.rows("machines", &self.machines).map(move |(at, machine)| (machine.pool.as_ref().and_then(|pool| pools.get(pool)).cloned().unwrap_or(at), machine))
    }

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
        let routed = root.rows("routes", &self.routes).filter_map(|(at, route)| Some((at.key("zone"), route.zone.as_ref()?)));
        iter::chain(own, routed).chain(self.challenge_zone().map(|zone| (root.keys(&["ingress", "certificates", "challenge"]), zone)))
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
        let routes = root.rows("routes", &self.routes).flat_map(|(at, route)| {
            let tunnel = route.edge.as_ref().zip(self.route_zone(route)).map(|(Edge::Tunnel(tunnel), zone)| {
                let at = at.keys(&["edge", "cloudflare.tunnel"]);
                Declaration::new(Address::from(zone.id()).child(Segment::Tunnel), at).managed(&tunnel.origin, &tunnel.options)
            });
            let hostname = self.hostname(route).ok().flatten();
            iter::chain(hostname.map(|hostname| Declaration::new(Segment::Route(hostname).into(), at).managed(&Origin::Create, &route.options)), tunnel)
        });
        let zones = self.zones().map(|(at, zone)| {
            let (origin, options) = zone.managed().unzip();
            Declaration { address: Address::from(zone.id()), at: at.key(zone.tag()), options, origin: origin.unwrap_or(&Origin::Create) }
        });
        let clusters = root.rows("clusters", &self.clusters).map(|(at, cluster)| Declaration::new(Address::from(&cluster.id), at).managed(&Origin::Create, &cluster.options));
        let machines = self.machine_sites().map(|(at, machine)| Declaration::new(Address::from(&machine.id), at).managed(&machine.origin, &machine.options));
        let pools = root.rows("machinePools", &self.machine_pools).map(|(at, pool)| Declaration::new(Address::from(&pool.id), at).managed(&Origin::Create, &pool.options));
        let filesystems = root.rows("sharedFilesystems", &self.shared_filesystems);
        let filesystems = filesystems.map(|(at, filesystem)| Declaration::new(Address::from(&filesystem.id), at).managed(filesystem.origin(), &filesystem.options));
        let volumes = root.rows("volumes", &self.volumes).map(|(at, volume)| Declaration::new(Address::from(&volume.id), at).managed(&Origin::Create, &volume.options));
        declared!(self, root, disks, snapshots, addresses, images, networks, instances, containers, daemons)
            .chain(filesystems)
            .chain(volumes)
            .chain(machines)
            .chain(pools)
            .chain(clusters)
            .chain(subnets)
            .chain(routes)
            .chain(zones)
            .collect()
    }

    // --- [APPS]

    #[must_use]
    pub fn runs(&self, app: &Id<{ Kind::App }>) -> bool { self.apps.as_ref().is_none_or(|runs| runs.contains(app)) }

    #[must_use]
    pub fn rollout(&self, app: &Id<{ Kind::App }>) -> Option<&Strategy<Duration>> { self.overrides.iter().find(|row| row.app == *app)?.rollout.as_ref() }

    #[must_use]
    pub fn sized(&self, reference: &ProcessReference, process: &Process) -> Process {
        match self.rule(&Workload::from(reference)) {
            Some(Place { memory, cpus, gpus, .. }) => Process { memory: memory.or(process.memory), cpus: cpus.or(process.cpus), gpus: gpus.or(process.gpus), ..process.clone() },
            None => process.clone(),
        }
    }

    pub(crate) fn rules(&self, workload: &Workload) -> impl Iterator<Item = &Place> {
        let app = workload.declared().and_then(|address| ProcessReference::try_from(address).ok()).map(|process| Workload::from(&process.app));
        iter::chain([workload.clone()], app).filter_map(|workload| self.place.iter().find(|rule| rule.workload == workload))
    }

    #[must_use]
    pub fn rule(&self, workload: &Workload) -> Option<&Place> { self.rules(workload).next() }

    // --- [STORAGE]

    #[must_use]
    pub fn disk(&self, id: &Id<{ Kind::Disk }>) -> Option<&Disk> { self.disks.iter().find(|disk| disk.id == *id) }

    #[must_use]
    pub fn shared_filesystem(&self, id: &Id<{ Kind::SharedFilesystem }>) -> Option<&SharedFilesystem> { self.shared_filesystems.iter().find(|filesystem| filesystem.id == *id) }

    #[must_use]
    pub fn filesystem_server(&self, id: &Id<{ Kind::SharedFilesystem }>) -> Option<filesystem::Server<'_>> {
        Some(match &self.shared_filesystem(id)?.source {
            filesystem::Source::Nfs { disk } => filesystem::Server::Machine(&self.disk(disk)?.on),
            filesystem::Source::NfsExport { location } => filesystem::Server::External(location),
            filesystem::Source::AwsEfs(filesystem) => filesystem::Server::Supplier(filesystem.scope()),
            filesystem::Source::AzureFiles(share) => filesystem::Server::Supplier(share.scope()),
            filesystem::Source::GoogleFilestore(instance) => filesystem::Server::Supplier(instance.scope()),
        })
    }

    // --- [MACHINES]

    pub fn hosts(&self) -> impl Iterator<Item = &Machine> + Clone { self.machines.iter().filter(|machine| machine.reach() != Reach::Priced) }

    // --- [NETWORKS]

    pub fn subnets_for<'environment>(&'environment self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'environment Vpc, &'environment Subnet)> {
        self.networks.iter().flat_map(move |network| network.subnets.iter().filter(move |subnet| subnet.contains(machine)).map(move |subnet| (network, subnet)))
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
        let entered = ingress.filter(|ingress| self.guarded(network).any(|machine| ingress.machines().contains(&machine.id)));
        entered.map(Ingress::ports).into_iter().flatten()
    }

    pub fn reserved_ports<'route>(&self, routes: impl IntoIterator<Item = &'route Addressed>) -> impl Iterator<Item = ((Id<{ Kind::Machine }>, NonZero<u16>), Site)> {
        let entrance = Site::from(&self.id).key("ingress");
        let entered = self.public_ingress(routes).into_iter().flat_map(|ingress| ingress.machines().cloned().cartesian_product(ingress.ports().filter_map(NonZero::new)));
        let logins = self.machines.iter().filter_map(|machine| {
            let at = Site::from(machine.declaration());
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

    // --- [ROUTES]

    #[must_use]
    pub fn route_zone<'zone>(&'zone self, route: &'zone Route) -> Option<&'zone DnsZone> { route.zone.as_ref().or(self.zone.as_ref()) }

    pub fn hostname(&self, route: &Route) -> Result<Option<Hostname>, InvalidValue> {
        let Some(zone) = self.route_zone(route) else { return Ok(None) };
        let implied = match route.target {
            Target::Identity => "auth",
            Target::Declared(_) => "",
        };
        let subdomain = route.subdomain.as_ref().map_or(implied, AsRef::as_ref);
        let (wildcard, name) = subdomain.strip_prefix('*').map_or(("", subdomain), |name| ("*", name.trim_start_matches('.')));
        let labelled = iter::chain(self.label.as_ref().map(AsRef::<str>::as_ref), [name]).filter(|part| !part.is_empty()).join("-");
        [wildcard, &labelled, zone.id().domain().as_ref()].into_iter().filter(|part| !part.is_empty()).join(".").parse().map(Some)
    }

    #[must_use]
    pub fn addressed_routes(&self, apps: &[App]) -> (Vec<(Site, Addressed)>, Vec<Refusal>) {
        let root = Site::from(&self.id);
        let addressed = |at: Site, field: Site, route: Route| {
            let zone = self.route_zone(&route)?.clone();
            let hostname = self.hostname(&route).transpose()?;
            Some(hostname.map(|hostname| (at, Addressed { hostname, zone, route })).map_err(|invalid| field.refuse(invalid.to_string())))
        };
        let stated = root.rows("routes", &self.routes).filter_map(|(at, route)| addressed(at.clone(), at.key("subdomain"), route.clone())).collect_vec();
        let is_free = |hostname: &Hostname| stated.iter().flatten().all(|(_, routed)| routed.hostname != *hostname);
        let implied = self.implied_route(apps).and_then(|route| addressed(root.key("zone"), root.key("label"), route));
        let implied = implied.filter(|implied| implied.as_ref().map_or(true, |(_, routed)| is_free(&routed.hostname)));
        iter::chain(stated, implied).partition_result()
    }

    fn implied_route(&self, apps: &[App]) -> Option<Route> {
        self.zone.as_ref()?;
        let only = apps.iter().filter(|app| self.runs(&app.id)).flat_map(App::listening).unique().exactly_one().ok()?;
        let target = Target::Declared(only);
        self.routes.iter().all(|route| route.target != target).then_some(Route { target, .. })
    }

    #[must_use]
    pub fn served_zones<'definition>(&'definition self, routes: impl IntoIterator<Item = &'definition Addressed>) -> BTreeSet<&'definition DnsZone> {
        let answering = grouped::<_, _, BTreeSet<_>>(routes.into_iter().map(|routed| (routed.zone.id(), [routed.is_published()])));
        self.zones().map(|(_, zone)| zone).filter(|zone| answering.get(zone.id()).is_none_or(|published| published.contains(&true))).collect()
    }

    pub fn public_ingress<'route>(&self, routes: impl IntoIterator<Item = &'route Addressed>) -> Option<&Ingress> {
        self.ingress.as_ref().filter(|_| routes.into_iter().any(|routed| routed.route.is_direct()))
    }

    // --- [CERTIFICATES]

    #[must_use]
    pub fn certificates<'definition>(&'definition self, routes: impl IntoIterator<Item = &'definition Addressed>) -> BTreeMap<&'definition Hostname, Result<Issuance<'definition>, Unprovable>> {
        let public_first = routes.into_iter().sorted_by_key(|routed| routed.claim());
        public_first.filter_map(|routed| Some((&routed.hostname, self.issuance(routed)?))).unique_by(|&(hostname, _)| hostname).collect()
    }

    fn issuance<'definition>(&'definition self, Addressed { hostname, zone, route }: &'definition Addressed) -> Option<Result<Issuance<'definition>, Unprovable>> {
        let Ingress { entrances, certificates, .. } = self.ingress.as_ref().filter(|ingress| !ingress.is_clustered())?;
        let Route { target: Target::Declared(_), edge: None, visibility, .. } = route else { return None };
        let own = Some(zone).filter(|zone| zone.managed().is_some());
        let over_http = |account| match (entrances.len().get(), hostname.wildcard_domain()) {
            (1, None) => Ok(Issuance::Http(account)),
            (1, Some(_)) => Err(Unprovable::Wildcard),
            _ => Err(Unprovable::Entrances),
        };
        let over_dns = |account| {
            let delegated = self.challenge_zone().or(self.zone.as_ref()).filter(|zone| zone.managed().is_some());
            own.or(delegated).map(|zone| Issuance::Dns(account, zone)).ok_or(Unprovable::Zone)
        };
        let is_beside_wildcard = own.is_some() && self.routes.iter().any(|route| route.is_direct() && route.is_wildcard());
        Some(match (visibility, certificates) {
            (Visibility::Public, None) => return None,
            (Visibility::Public, Some(account @ Acme { challenge: None, .. })) if !is_beside_wildcard => over_http(account).or_else(|_| over_dns(account)),
            (Visibility::Public, Some(account @ Acme { challenge: Some(Challenge::Http), .. })) => over_http(account),
            (Visibility::Public, Some(account @ Acme { challenge: None | Some(Challenge::Dns | Challenge::Zone(_)), .. })) => over_dns(account),
            (Visibility::Private, None | Some(Acme { challenge: Some(Challenge::Http), .. })) => Ok(Issuance::Private),
            (Visibility::Private, Some(account)) => Ok(own.map_or(Issuance::Private, |zone| Issuance::Dns(account, zone))),
        })
    }

    pub(crate) fn challenge_zone(&self) -> Option<&DnsZone> { self.ingress.as_ref()?.certificates.as_ref()?.challenge.as_ref()?.try_as_zone_ref() }
}
