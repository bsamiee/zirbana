use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use schemars::JsonSchema;
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::{MapPreventDuplicates, SetPreventDuplicates, serde_as};
use strum::VariantArray;

use crate::app::process::{Process, Restart};
use crate::app::{App, Setting};
use crate::container::{Container, Lifetime};
use crate::daemon::{Binary, Daemon, OUTBOX_RELAY};
use crate::decoding::Text;
use crate::errors::{InvalidValue, Refusal, Site, Subject, grouped, listed, repeated};
use crate::hosting::{HostedService, Instance, Place, SelfHostedService};
use crate::machine::{Capacity, Docker, Machine, Retirement, check_jumps};
use crate::names::{Domain, Key, Name};
use crate::network::{Subnet, Vpc};
use crate::project::{Document, cycles};
use crate::provider::{DnsZone, ExistingBucket};
use crate::quantities::Duration;
use crate::reference::{Id, Kind, ProcessReference};
use crate::route::{Address, Ingress, Route, Target, Visibility};
use crate::schema::Annotation;
use crate::{hosting, literal, network, route};

// --- [VALUES] --------------------------------------------------------------------------

const WINDOW: &str = "a window: at least one weekday from `mon` to `sun`, and whole UTC hours `start` and `end` from 0 to 23 that differ, `end` excluded";

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Deployment environment with its own machines, services, application settings, and routes.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "environment", module: "zirbana", positional: vec!["id"] })]
pub struct Environment {
    #[schemars(description = "Startup settings for self-hosted PostgreSQL servers in this environment. Idle transactions time out after one minute by default.")]
    #[serde(default)]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    pub postgres: BTreeMap<String, crate::resource::postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Environment name. The serialized ID starts with `environment:`. `local` is reserved for development.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::Environment }>,
    #[schemars(description = "Default DNS zone for routes that omit their own zone.")]
    pub zone: Option<DnsZone> = None,
    #[schemars(description = "Label added to route subdomains so environments can share a DNS zone.")]
    pub label: Option<Name> = None,
    #[schemars(description = "Machines available to this environment. Each machine belongs to one environment.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub machines: Vec<Machine> = Vec::new(),
    #[schemars(description = "Disks, snapshots, addresses, and images owned independently of any machine.")]
    #[serde(default, rename = "machineAssets")]
    pub machine_assets: crate::machine::Assets = crate::machine::Assets(Vec::new()),
    #[schemars(description = "Recorded machines to retire explicitly. Removing a machine from `machines` leaves it in place.")]
    #[serde(default, rename = "retireMachines")]
    pub retire_machines: Vec<Retirement> = Vec::new(),
    #[schemars(description = "Private address spaces, subnet membership and static routes. Each network has its own routing table.")]
    #[serde(default)]
    pub networks: Vec<Vpc> = Vec::new(),
    #[schemars(description = "Scheduling mode. The current engine supports `machine`, which runs workloads on Docker Engine.")]
    #[serde(default)]
    pub scheduling: Scheduling = Scheduling::Machine,
    #[schemars(description = "Hosted service overrides by resource category. Categories omitted here inherit the backend defaults.")]
    #[serde(default)]
    pub hosted: Vec<HostedService> = Vec::new(),
    #[schemars(description = "Secrets configuration name. Defaults to the environment name.")]
    #[serde(rename = "secretConfig")]
    pub secret_config: Option<Name> = None,
    #[schemars(description = "Overrides for default self-hosted service implementations.")]
    #[serde(default)]
    #[serde(rename = "selfHosted")]
    pub self_hosted: Vec<SelfHostedService> = Vec::new(),
    #[schemars(description = "Existing bucket for database recovery copies. Required when `backupPolicy` is set.")]
    pub backup: Option<ExistingBucket> = None,
    #[schemars(description = "Scheduled backup frequency and retained copies.")]
    #[serde(rename = "backupPolicy")]
    pub backup_policy: Option<BackupPolicy> = None,
    #[schemars(description = "Named service instances that can serve requests from more than one app.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Nonempty list of apps to run in this environment. Omit to run every app in the backend.")]
    #[schemars(with = "Option<Vec<Id<{ Kind::App }>>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<crate::decoding::Distinct>")]
    pub apps: Option<NEVec<Id<{ Kind::App }>>> = None,
    #[schemars(description = "Explicit workload and service placement rules. Omit a rule to let the engine choose placement.")]
    #[serde(default)]
    pub place: Vec<Place> = Vec::new(),
    #[schemars(description = "Explicit hostname and path mappings for app processes, containers, and identity endpoints.")]
    #[serde(default)]
    pub routes: Vec<Route> = Vec::new(),
    #[schemars(description = "Stable entry point for routes in this environment.")]
    pub ingress: Option<Ingress> = None,
    #[schemars(description = "Override the telemetry collector for this environment.")]
    pub telemetry: Option<crate::telemetry::Telemetry> = None,
    #[schemars(description = "Prometheus endpoints to scrape while observing the environment.")]
    #[serde(default)]
    pub prometheus: Vec<crate::telemetry::Scrape> = Vec::new(),
    #[schemars(description = "Plain setting overrides, grouped by app. Secret settings come from the secret store.")]
    #[serde(default)]
    pub settings: Vec<Override> = Vec::new(),
    #[schemars(description = "Containers deployed in this environment.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs to run under the host service manager.")]
    #[serde(default)]
    #[schemars(transform = Annotation::Declarations)]
    pub daemons: Vec<Daemon> = Vec::new(),
    #[schemars(description = "UTC maintenance window for operations that pause writes.")]
    pub window: Option<Window> = None,
}

impl Environment {
    #[must_use]
    pub const fn new(id: Id<{ Kind::Environment }>) -> Self { Self { id, .. } }

    #[must_use]
    pub fn secret_configuration(&self) -> &Name { self.secret_config.as_ref().unwrap_or_else(|| self.id.name()) }

    pub fn subnets_for<'environment>(&'environment self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'environment Vpc, &'environment Subnet)> {
        self.networks.iter().flat_map(move |network| network.subnets.iter().filter(move |subnet| subnet.machines.contains(machine)).map(move |subnet| (network, subnet)))
    }

    pub fn public_ssh_ports<'environment>(&'environment self, network: &'environment Vpc) -> impl Iterator<Item = NonZero<u16>> + 'environment { self.public_ssh(network).map(|(_, _, port)| port) }

    pub(crate) fn public_ssh<'environment>(&'environment self, network: &'environment Vpc) -> impl Iterator<Item = (usize, &'environment Machine, NonZero<u16>)> {
        self.machines.iter().enumerate().filter(|(_, machine)| network.contains(&machine.id)).filter_map(|(index, machine)| {
            let connection = machine.server_connection()?;
            (!connection.private).then_some((index, machine, connection.port))
        })
    }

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

    pub fn route_address(&self, route: &Route) -> Result<Option<Address>, InvalidValue> {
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
                Ok(Address { zone: zone.id().clone(), subdomain, fqdn })
            })
            .transpose()
    }

    #[must_use]
    pub fn addressed_routes(&self, apps: &[App]) -> (Vec<(Site, AddressedRoute)>, Vec<Refusal>) {
        let list = Site::from(&self.id).key("routes");
        let stated = self.routes.iter().enumerate().map(|(index, route)| (list.index(index), route.clone()));
        let derived = apps.iter().filter(|app| self.runs(&app.id)).filter_map(|app| {
            let (process, _) = app.processes().filter(|(_, process)| app.serving_port(process).is_some()).exactly_one().ok()?;
            let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
            Some((Site::from(Subject::Process(reference.clone())), Route { target: Target::Process(reference), .. }))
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
    pub address: Address,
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
#[schemars(description = "Overrides for one app's plain settings in an environment.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "override", module: "zirbana", positional: vec!["app", "values"] })]
pub struct Override {
    #[schemars(description = "App receiving the overrides.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Replacement values keyed by the app's declared setting names.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, Text>")]
    pub values: BTreeMap<Key, String>,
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
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    pub postgres: BTreeMap<String, crate::resource::postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Containers to run on the development computer.")]
    #[schemars(transform = Annotation::Declarations)]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs to run under the development computer's service manager.")]
    #[schemars(transform = Annotation::Declarations)]
    pub daemons: Vec<Daemon> = Vec::new(),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(description = "Weekly UTC maintenance window for operations that pause writes.")]
#[schemars(deny_unknown_fields)]
pub struct Window {
    #[schemars(description = "Weekdays on which the window starts. Specify at least one.")]
    #[schemars(with = "BTreeSet<Weekday>", length(min = 1))]
    weekdays: NEBTreeSet<Weekday>,
    #[schemars(description = "Inclusive start hour in UTC, from 0 through 23.")]
    #[schemars(range(max = 23))]
    start: u8,
    #[schemars(description = "Exclusive end hour in UTC, from 0 through 23. An earlier end crosses midnight. Start and end must differ.")]
    #[schemars(range(max = 23))]
    end: u8,
}

impl Window {
    pub fn new(weekdays: NEBTreeSet<Weekday>, start: u8, end: u8) -> Result<Self, InvalidValue> {
        (start != end && start < 24 && end < 24).then_some(Self { weekdays, start, end }).ok_or_else(|| InvalidValue::new(WINDOW, format!("{start} to {end}")))
    }

    #[must_use]
    pub const fn weekdays(&self) -> &NEBTreeSet<Weekday> { &self.weekdays }

    #[must_use]
    pub const fn start(&self) -> u8 { self.start }

    #[must_use]
    pub const fn end(&self) -> u8 { self.end }

    #[must_use]
    pub fn is_open(&self, at: jiff::Timestamp) -> bool {
        let at = jiff::tz::Offset::UTC.to_datetime(at);
        let hour = at.hour().cast_unsigned();
        let weekday = match (self.start < self.end, hour) {
            (true, hour) if (self.start..self.end).contains(&hour) => Some(at.weekday()),
            (false, hour) if hour >= self.start => Some(at.weekday()),
            (false, hour) if hour < self.end => Some(at.weekday().previous()),
            _ => None,
        };
        weekday.and_then(|day| Weekday::VARIANTS.get(usize::from(day.to_monday_zero_offset().unsigned_abs()))).is_some_and(|day| self.weekdays.contains(day))
    }
}

impl<'de> Deserialize<'de> for Window {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let Hours { weekdays, start, end } = Hours::deserialize(deserializer)?;
        let weekdays = NEBTreeSet::try_from_set(weekdays).ok_or_else(|| D::Error::custom(InvalidValue::new(WINDOW, "[]")))?;
        Self::new(weekdays, start, end).map_err(D::Error::custom)
    }
}

#[serde_as]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hours {
    #[serde_as(deserialize_as = "SetPreventDuplicates<_>")]
    weekdays: BTreeSet<Weekday>,
    start: u8,
    end: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, VariantArray)]
#[schemars(description = "A day of the week, by its first three letters.")]
#[serde(rename_all = "lowercase")]
pub enum Weekday {
    #[schemars(description = "Monday.")]
    Mon,
    #[schemars(description = "Tuesday.")]
    Tue,
    #[schemars(description = "Wednesday.")]
    Wed,
    #[schemars(description = "Thursday.")]
    Thu,
    #[schemars(description = "Friday.")]
    Fri,
    #[schemars(description = "Saturday.")]
    Sat,
    #[schemars(description = "Sunday.")]
    Sun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "An explicit schedule and retention policy for database recovery copies in the selected bucket.")]
pub struct BackupPolicy {
    #[schemars(description = "Time between scheduled backup attempts for one database.")]
    pub every: Duration,
    #[schemars(description = "Number of completed recovery copies kept for each database.")]
    pub keep: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn declarations(environments: &[Environment]) -> impl Iterator<Item = (Site, &Environment)> + Clone {
    let list = Site::from(Subject::Backend).key("environments");
    environments.iter().enumerate().map(move |(index, environment)| (list.index(index).declaration(&environment.id), environment))
}

pub(crate) fn check(document: &Document, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let environments = declarations(&document.environments);
    let machines = environments.clone().flat_map(|(root, environment)| {
        let list = root.key("machines");
        environment.machines.iter().enumerate().map(move |(index, machine)| (&machine.id, list.index(index)))
    });
    let hosts = environments.clone().flat_map(|(root, environment)| route::hosts(&root, environment));
    let hosts = repeated(hosts, |(_, host)| format!("`{host}` answers in more than one environment"));
    listed(&Site::from(Subject::Backend).key("environments"), document.environments.iter().map(|environment| &environment.id))
        .into_iter()
        .chain(repeated(machines, |machine| format!("`{machine}` is stated more than once")))
        .chain(hosts)
        .chain(environments.flat_map(|(root, environment)| check_environment(document, environment, declared, &root)))
        .collect()
}

fn check_environment(document: &Document, environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>, root: &Site) -> Vec<Refusal> {
    let has_machine = |id: &Id<{ Kind::Machine }>| environment.machines.iter().any(|machine| machine.id == *id);
    let apps = environment.apps.iter().flatten().enumerate().filter_map(|(index, app)| environment.app(declared, app).err().map(|reason| root.key("apps").index(index).refuse(reason)));
    let backup = (environment.backup_policy.is_some() && environment.backup.is_none()).then(|| root.key("backupPolicy").refuse("scheduled backups need a `backup` bucket"));
    let prometheus = root.key("prometheus");
    let endpoints = |field: &'static str, read: fn(&crate::telemetry::Scrape) -> String| {
        let rows = environment.prometheus.iter().enumerate().map(|(index, scrape)| (read(scrape), prometheus.index(index).key(field)));
        repeated(rows, |value| format!("`{value}` is stated more than once"))
    };
    let ingress = environment
        .ingress
        .as_ref()
        .filter(|ingress| !has_machine(&ingress.machine))
        .map(|ingress| root.keys(&["ingress", "machine"]).refuse(format!("`{}` holds no `{}`", environment.id, ingress.machine)));
    let directories = environment.ingress.iter().filter_map(|stated| stated.certificates.as_ref()?.directory.as_ref());
    let directory = directories
        .filter(|directory| directory.as_ref().scheme() != "https")
        .map(|directory| root.keys(&["ingress", "certificates", "directory"]).refuse(format!("`{directory}` answers over `http`, where ACME takes `https` alone")));
    let retiring = root.key("retireMachines");
    let retirements = environment.retire_machines.iter().enumerate().filter_map(|(index, retired)| {
        let at = retiring.index(index);
        let declaration = environment.machines.iter().enumerate().find(|(_, machine)| machine.id == retired.machine);
        match (declaration, &retired.capacity) {
            (Some((position, machine)), _) =>
                Some(Refusal { related: Box::new([root.key("machines").index(position).declaration(&machine.id)]), ..at.key("machine").refuse("a machine to retire is still declared") }),
            (None, Capacity::Ssh(_)) => Some(at.key("capacity").refuse("a machine reached over SSH alone has no provider to retire it")),
            (None, _) => None,
        }
    });
    let overrides = root.key("settings");
    let machines = root.key("machines");
    let machine_faults = environment.machines.iter().enumerate().flat_map(|(index, machine)| machine.check(&machines.index(index).declaration(&machine.id), environment));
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
        .chain(backup)
        .chain(endpoints("service", |scrape| scrape.service.to_string()))
        .chain(endpoints("endpoint", |scrape| scrape.endpoint.to_string()))
        .chain(ingress)
        .chain(directory)
        .chain(listed(&retiring, environment.retire_machines.iter().map(|retired| &retired.machine)))
        .chain(retirements)
        .chain(machine_faults)
        .chain(check_jumps(&machines, environment))
        .chain(environment.machine_assets.check(root, environment))
        .chain(network::check(root, environment, &document.apps))
        .chain(hosting::check(root, environment, &document.apps, declared))
        .chain(listed(&overrides, environment.settings.iter().map(|row| &row.app)))
        .chain(environment.settings.iter().enumerate().flat_map(|(index, row)| check_override(environment, declared, &overrides.index(index), row)))
        .chain(route::check(root, environment, declared))
        .collect()
}

fn check_override(environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>, at: &Site, Override { app, values }: &Override) -> Vec<Refusal> {
    let found = match environment.app(declared, app) {
        Ok(found) => found,
        Err(reason) => return vec![at.key("app").refuse(reason)],
    };
    let refused = found.into_iter().flat_map(|stated| values.keys().map(move |key| (stated, key))).filter_map(|(stated, key)| {
        let reason = match stated.settings.get(key) {
            Some(Setting::Plain(_)) => return None,
            Some(Setting::Secret {}) => format!("`{key}` is a secret, never written in code"),
            None => format!("`{app}` has no setting `{key}`"),
        };
        Some(at.key("values").key(key).refuse(reason))
    });
    refused.collect()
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
    let repeats = iter::chain(listed(&held, containers.iter().map(|container| &container.id)), listed(&supervised, daemons.iter().map(|daemon| &daemon.id)));
    repeats.chain(ordered).chain(restarts).chain(renamed).collect()
}
