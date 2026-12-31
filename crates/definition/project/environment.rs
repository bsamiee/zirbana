use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use strum::VariantArray;
use zirbana_rollouts::autoscaling;
use zirbana_rollouts::rollout::{Bake, Limits, Strategy};

use crate::app::process::Process;
use crate::backups::Backups;
use crate::builds::Builds;
use crate::cluster::Cluster;
use crate::container::Container;
use crate::daemon::Daemon;
use crate::declaration::{Declaration, Lookup};
use crate::errors::{InvalidValue, Site, grouped};
use crate::filesystem::{self, SharedFilesystem};
use crate::grant::Grant;
use crate::hosting::{HostedService, Instance, Place, Replicas, SelfHostedService, Workload};
use crate::machine::assets::{Asset, AssetSite, Disk, DiskSnapshot, Image, ReservedAddress};
use crate::machine::upkeep::{AutomaticRecovery, Maintenance, Recovery};
use crate::machine::{Machine, MachinePool, MachineReference, Reach, Retirement};
use crate::monitoring::{DefaultAlert, Indicator, Monitoring, Objective};
use crate::names::{Hostname, Name};
use crate::network::{Mesh, Subnet, Vpc};
use crate::overrides::Override;
use crate::provider::{DnsZone, ProviderName, ProviderScope, google};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, Origin, ProcessReference, Segment};
use crate::registry::ImageRepository;
use crate::route::{Acme, Addressed, Challenge, Edge, Ingress, Issuance, Route, Target, Unprovable, Visibility};
use crate::schema::{builder, record};
use crate::secrets::Sources;
use crate::telemetry::{Alert, AlertReceiver, Collection, Scrape, Telemetry};
use crate::values::SettingValue;
use crate::volume::{Access, Volume};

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
    pub self_hosted: BTreeSet<SelfHostedService> = BTreeSet::new(),
    #[schemars(description = "Repository that receives images built for this environment and the source of each. Defaults to the backend's `registry`.")]
    pub registry: Option<ImageRepository> = None,
    #[schemars(description = "Builders and shared steps of this environment. What it leaves out comes from the backend's `builds`.")]
    pub builds: Builds = Builds { .. },
    #[schemars(description = "Destination and schedule of recovery copies of databases, key-value stores, buckets, and volumes.")]
    pub backup: Option<Backups> = None,
    #[schemars(description = "Named service instances that can serve requests from more than one app.")]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Apps to run in this environment. Omit to run every app in the backend. An empty list runs none, beside the containers and daemons.")]
    pub apps: Option<BTreeSet<Id<{ Kind::App }>>> = None,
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

    pub fn default_alerts(&self) -> BTreeSet<DefaultAlert> {
        let is_disabled = |default: &DefaultAlert| self.monitoring.iter().any(|monitoring| monitoring.disabled.contains(default));
        let is_replaced = |default: &DefaultAlert| self.alerts.iter().any(|alert| alert.rule.name == default.to_string());
        DefaultAlert::VARIANTS.iter().copied().filter(|default| !is_disabled(default) && !is_replaced(default)).collect()
    }

    pub fn is_shared(&self, volume: &Id<{ Kind::Volume }>) -> bool { self.volumes.iter().any(|declared| declared.id == *volume && declared.access != Access::SingleMachine) }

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

    pub fn assets(&self) -> impl Iterator<Item = Asset<'_>> {
        let (disks, snapshots) = (self.disks.iter().map(Asset::Disk), self.snapshots.iter().map(Asset::Snapshot));
        disks.chain(snapshots).chain(self.addresses.iter().map(Asset::Address)).chain(self.images.iter().map(Asset::Image))
    }

    pub fn asset(&self, address: &Address) -> Option<Asset<'_>> { self.assets().find(|asset| asset.address() == *address) }

    pub fn asset_site<'environment>(&'environment self, asset: Asset<'environment>) -> Option<AssetSite<'environment>> {
        let holder = if asset.machine().is_some() { asset } else { self.asset(&asset.dependency()?)? };
        let machine = self.machines.find(holder.machine()?)?;
        let scope = machine.capacity.provider_scope()?;
        Some(AssetSite { holder, machine, scope: ProviderScope { credential: holder.references().credential.or(scope.credential), placement: holder.placement().or(scope.placement), ..scope } })
    }

    pub fn zones(&self) -> impl Iterator<Item = (Site, &DnsZone)> {
        let root = Site::from(&self.id);
        let own = self.zone.as_ref().map(|zone| (root.key("zone"), zone));
        let routed = root.rows("routes", &self.routes).filter_map(|(at, route)| Some((at.key("zone"), route.zone.as_ref()?)));
        iter::chain(own, routed).chain(self.challenge_zone().map(|zone| (root.keys(&["ingress", "certificates", "challenge"]), zone)))
    }

    pub(crate) fn parts(&self) -> impl Iterator<Item = Declaration<'_>> {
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
            let (declaration, (origin, options)) = (Declaration::new(Address::from(zone.id()), at.key(zone.tag())), zone.managed().unzip());
            Declaration { options: options.unwrap_or(declaration.options), origin: origin.unwrap_or(declaration.origin), ..declaration }
        });
        subnets.chain(routes).chain(zones)
    }

    // --- [APPS]

    pub fn runs(&self, app: &Id<{ Kind::App }>) -> bool { self.apps.as_ref().is_none_or(|runs| runs.contains(app)) }

    pub fn rollout(&self, app: &Id<{ Kind::App }>) -> Option<&Strategy<Duration>> { self.overrides.iter().find(|row| row.app == *app)?.rollout.as_ref() }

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

    pub fn rule(&self, workload: &Workload) -> Option<&Place> { self.rules(workload).next() }

    // --- [STORAGE]

    pub fn filesystem_server(&self, id: &Id<{ Kind::SharedFilesystem }>) -> Option<filesystem::Server<'_>> {
        let source = &self.shared_filesystems.find(id)?.source;
        Some(match source {
            filesystem::Source::Nfs { disk } => filesystem::Server::Machine(&self.disks.find(disk)?.on),
            filesystem::Source::NfsExport { location } => filesystem::Server::External(location),
            filesystem::Source::AwsEfs(_) | filesystem::Source::AzureFiles(_) | filesystem::Source::GoogleFilestore(_) => filesystem::Server::Supplier(source.provider_scope()?),
        })
    }

    // --- [MACHINES]

    pub fn hosts(&self) -> impl Iterator<Item = &Machine> + Clone { self.machines.iter().filter(|machine| machine.reach() != Reach::Priced) }

    pub fn pool_members<'environment>(&'environment self, pool: &Id<{ Kind::MachinePool }>) -> impl Iterator<Item = &'environment Machine> {
        self.machines.iter().filter(move |machine| machine.pool.as_ref() == Some(pool))
    }

    // --- [NETWORKS]

    pub fn subnets_for<'environment>(&'environment self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'environment Vpc, &'environment Subnet)> {
        self.networks.iter().flat_map(move |network| network.subnets.iter().filter(move |subnet| subnet.contains(machine)).map(move |subnet| (network, subnet)))
    }

    pub fn members<'environment>(&'environment self, network: &'environment Vpc) -> impl Iterator<Item = &'environment Machine> {
        self.machines.iter().filter(move |machine| network.contains(&machine.id))
    }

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

    pub fn served_zones<'definition>(&'definition self, routes: impl IntoIterator<Item = &'definition Addressed>) -> BTreeSet<&'definition DnsZone> {
        let answering = grouped::<_, _, BTreeSet<_>>(routes.into_iter().map(|routed| (routed.zone.id(), [routed.is_published()])));
        self.zones().map(|(_, zone)| zone).filter(|zone| answering.get(zone.id()).is_none_or(|published| published.contains(&true))).collect()
    }

    pub fn public_ingress<'route>(&self, routes: impl IntoIterator<Item = &'route Addressed>) -> Option<&Ingress> {
        self.ingress.as_ref().filter(|_| routes.into_iter().any(|routed| routed.route.is_direct()))
    }

    // --- [CERTIFICATES]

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
