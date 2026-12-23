use core::iter;
use core::num::NonZero;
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
use crate::daemon::{Binary, Daemon};
use crate::decoding::Text;
use crate::errors::{InvalidValue, Refusal, Site, Subject, grouped, listed, repeated};
use crate::machine::{Capacity, Docker, Machine, Retirement, check_jumps};
use crate::names::{Domain, Key, Name};
use crate::network::{Subnet, Vpc};
use crate::project::{Document, cycles};
use crate::provider::{DnsZone, ExistingBucket};
use crate::quantities::Duration;
use crate::reference::{Id, Kind, ProcessReference};
use crate::route::{Address, Ingress, Route, Target};
use crate::schema::Annotation;
use crate::service::{Form, Instance, Place, SelfHosted};
use crate::{literal, network, route, service};

// --- [VALUES] --------------------------------------------------------------------------

const WINDOW: &str = "a window: at least one weekday from `mon` to `sun`, and whole UTC hours `start` and `end` from 0 to 23 that differ, `end` excluded";

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "An environment of the backend, holding what its writer stated, each field left out at its own default or at the one the \
    resolver derives.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "environment", module: "zirbana", positional: vec!["id"] })]
pub struct Environment {
    #[schemars(description = "Server-start settings for PostgreSQL instances on machines in this environment, `idle_in_transaction_session_timeout` one minute \
        unless stated.")]
    #[serde(default)]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    pub postgres: BTreeMap<String, crate::resource::postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Identity of this environment: `environment:` and the name its writer chose, which is never `local`.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::Environment }>,
    #[schemars(description = "Zone its routes, its directory, and its mail answer under, where a route names no zone of its own.")]
    pub zone: Option<DnsZone> = None,
    #[schemars(description = "Name prefixing each of its names, so it shares a zone and a list of routes with another environment.")]
    pub label: Option<Name> = None,
    #[schemars(description = "Machines this environment places things on, each stated whole here and in no other environment.")]
    #[serde(default)]
    pub machines: Vec<Machine> = Vec::new(),
    #[schemars(description = "Disks, snapshots, addresses, and images owned independently of any machine.")]
    #[serde(default, rename = "machineAssets")]
    pub machine_assets: crate::machine::Assets = crate::machine::Assets(Vec::new()),
    #[schemars(description = "Recorded machines to retire. Omitting a machine from the deployment never retires it.")]
    #[serde(default, rename = "retireMachines")]
    pub retire_machines: Vec<Retirement> = Vec::new(),
    #[schemars(description = "Private address spaces, subnet membership and static routes. Each network has its own routing table.")]
    #[serde(default)]
    pub networks: Vec<Vpc> = Vec::new(),
    #[schemars(description = "Docker Engine on each machine, or one K3s cluster across them: `'machine'` unless stated.")]
    #[serde(default)]
    pub scheduling: Scheduling = Scheduling::Machine,
    #[schemars(description = "Form of each category where it differs here from the backend's `forms`.")]
    #[serde(default)]
    pub forms: Vec<Form> = Vec::new(),
    #[schemars(description = "Name of the selected secrets configuration. When omitted the environment's own name is used.")]
    #[serde(rename = "secretConfig")]
    pub secret_config: Option<Name> = None,
    #[schemars(description = "Member serving each category in place of the catalog's default.")]
    #[serde(default)]
    pub members: Vec<SelfHosted> = Vec::new(),
    #[schemars(description = "Bucket every stateful part of this environment backs up into, where the plan warns of none.")]
    pub backup: Option<ExistingBucket> = None,
    #[schemars(description = "Scheduled backup frequency and retained copies.")]
    #[serde(rename = "backupPolicy")]
    pub backup_policy: Option<BackupPolicy> = None,
    #[schemars(description = "Instances that need their own values, each replacing the instance its member derives here.")]
    #[serde(default)]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Apps of the backend that run here, at least one: every app unless stated.")]
    #[schemars(with = "Option<Vec<Id<{ Kind::App }>>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<crate::decoding::Distinct>")]
    pub apps: Option<NEVec<Id<{ Kind::App }>>> = None,
    #[schemars(description = "Where a process, a container, a daemon, or an instance runs, and how many copies, beside the placement the engine \
        derives and records.")]
    #[serde(default)]
    pub place: Vec<Place> = Vec::new(),
    #[schemars(description = "Host names and paths that reach a process, a container, or the directory, beside the routes the resolver derives.")]
    #[serde(default)]
    pub routes: Vec<Route> = Vec::new(),
    #[schemars(description = "Stable entry point for routes in this environment.")]
    pub ingress: Option<Ingress> = None,
    #[schemars(description = "Override the telemetry collector for this environment.")]
    pub telemetry: Option<crate::telemetry::Telemetry> = None,
    #[schemars(description = "Prometheus endpoints to scrape while observing the environment.")]
    #[serde(default)]
    pub prometheus: Vec<crate::telemetry::Scrape> = Vec::new(),
    #[schemars(description = "Values of an app's plain settings here, one row per app.")]
    #[serde(default)]
    pub settings: Vec<Override> = Vec::new(),
    #[schemars(description = "Containers of this environment.")]
    #[serde(default)]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs a host's supervisor runs here.")]
    #[serde(default)]
    pub daemons: Vec<Daemon> = Vec::new(),
    #[schemars(description = "Hours in UTC when a step that pauses an instance's writes runs: the daily hour its instances took fewest writes, \
        recorded and printed by every plan, unless stated.")]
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
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "How an environment places what runs on its machines.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Scheduling {
    #[schemars(description = "Docker Engine on each machine, the engine placing each thing on one machine with no scheduler.")]
    #[default]
    Machine,
    #[schemars(description = "One K3s cluster over the machines, whose scheduler places, restarts, and replaces what no row constrains.")]
    Cluster,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Values of one app's plain settings in an environment.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "override", module: "zirbana", positional: vec!["app", "values"] })]
pub struct Override {
    #[schemars(description = "The app whose settings it overrides.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Text of each plain setting it overrides, by the setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, Text>")]
    pub values: BTreeMap<Key, String>,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "What runs on this computer, the one implied machine of the environment every backend has.")]
#[serde(default, deny_unknown_fields)]
pub struct Local {
    #[schemars(description = "Service engines to use on this computer in place of catalog defaults.")]
    pub members: Vec<SelfHosted> = Vec::new(),
    #[schemars(description = "Docker of this computer: the size of the Linux guest of a Mac, and when Docker starts.")]
    pub docker: Docker = Docker { .. },
    #[schemars(description = "Server-start settings for PostgreSQL instances on this computer, `idle_in_transaction_session_timeout` one minute \
        unless stated.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    pub postgres: BTreeMap<String, crate::resource::postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Containers this computer runs.")]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs the supervisor of this computer runs directly.")]
    pub daemons: Vec<Daemon> = Vec::new(),
}

// --- [SCHEDULES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(description = "Whole hours in UTC, on each of its weekdays, inside which a step that pauses an instance's writes runs.")]
#[schemars(deny_unknown_fields)]
pub struct Window {
    #[schemars(description = "Weekdays it opens on, at least one.")]
    #[schemars(with = "BTreeSet<Weekday>", length(min = 1))]
    weekdays: NEBTreeSet<Weekday>,
    #[schemars(description = "Whole UTC hour it opens at, from 0 to 23.")]
    #[schemars(range(max = 23))]
    start: u8,
    #[schemars(description = "Whole UTC hour it closes at, excluded, from 0 to 23 and other than `start`, below `start` where it closes past \
        midnight.")]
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

pub(crate) fn check(document: &Document, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let environments = &document.environments;
    let root = Site::from(Subject::Backend).key("environments");
    let machines = environments.iter().flat_map(|environment| {
        let list = Site::from(&environment.id).key("machines");
        environment.machines.iter().enumerate().map(move |(index, machine)| (&machine.id, list.index(index)))
    });
    let hosts = environments.iter().flat_map(route::hosts);
    let hosts = repeated(hosts, |(_, host)| format!("`{host}` answers in more than one environment"));
    listed(&root, environments.iter().map(|environment| &environment.id))
        .into_iter()
        .chain(repeated(machines, |machine| format!("`{machine}` is stated more than once")))
        .chain(hosts)
        .chain(environments.iter().flat_map(|environment| check_environment(document, environment, declared)))
        .collect()
}

fn check_environment(document: &Document, environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let root = Site::from(&environment.id);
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
        let declaration = environment.machines.iter().find(|machine| machine.id == retired.machine);
        match (declaration, &retired.capacity) {
            (Some(machine), _) => Some(Refusal { related: Box::new([Site::from(&machine.id)]), ..at.key("machine").refuse("a machine to retire is still declared") }),
            (None, Capacity::Ssh(_)) => Some(at.key("capacity").refuse("a machine reached over SSH alone has no provider to retire it")),
            (None, _) => None,
        }
    });
    let overrides = root.key("settings");
    check_workloads(&root, &environment.containers, &environment.daemons)
        .into_iter()
        .chain(apps)
        .chain(backup)
        .chain(endpoints("service", |scrape| scrape.service.to_string()))
        .chain(endpoints("endpoint", |scrape| scrape.endpoint.to_string()))
        .chain(ingress)
        .chain(directory)
        .chain(listed(&retiring, environment.retire_machines.iter().map(|retired| &retired.machine)))
        .chain(retirements)
        .chain(environment.machines.iter().filter_map(|machine| machine.check(environment)))
        .chain(check_jumps(environment))
        .chain(environment.machine_assets.check(environment))
        .chain(network::check(environment))
        .chain(service::check(environment, &document.apps, declared))
        .chain(listed(&overrides, environment.settings.iter().map(|row| &row.app)))
        .chain(environment.settings.iter().enumerate().flat_map(|(index, row)| check_override(environment, declared, &overrides.index(index), row)))
        .chain(route::check(environment, declared))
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
            Some(Setting::Secret) => format!("`{key}` is a secret, never written in code"),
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
