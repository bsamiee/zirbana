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

use crate::app::process::{Process, Restart};
use crate::app::{App, Setting};
use crate::container::{Container, Lifetime};
use crate::daemon::{Binary, Daemon};
use crate::decoding::Text;
use crate::errors::{By, Field, Refusal, Row, Rule, Subject, grouped, repeated};
use crate::machine::{Capacity, Docker, Machine, Retirement, check_jumps};
use crate::names::{Domain, Key, Name};
use crate::network::{Subnet, Vpc};
use crate::project::{Document, Index, Lookup, cycles, duplicates};
use crate::provider::{DnsZone, ExistingBucket};
use crate::quantities::Duration;
use crate::reference::{Id, Kind, Owner, ProcessReference};
use crate::route::{Address, Ingress, Route, Target};
use crate::schema::Annotation;
use crate::service::self_hosted::SelfHosted;
use crate::service::{Form, Instance, Place};
use crate::{literal, network, route, service};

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
    #[schemars(description = "Form of each category, and of each slot of the backend, where it differs here from the backend's `forms`.")]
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

    pub(crate) fn app<'document>(&self, declared: &Index<'document, Id<{ Kind::App }>, App>, subject: &Subject, app: &Id<{ Kind::App }>) -> Result<Option<&'document App>, Refusal> {
        let unresolved = |scope: Subject| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(app), within: Box::new(scope) };
        match declared.get(app) {
            Lookup::Missing => Err(unresolved(Subject::Backend)),
            Lookup::Ambiguous => Ok(None),
            Lookup::Found(found) if self.runs(app) => Ok(Some(found)),
            Lookup::Found(_) => Err(unresolved(Subject::from(&self.id))),
        }
    }

    pub(crate) fn process<'document>(
        &self,
        declared: &Index<'document, Id<{ Kind::App }>, App>,
        subject: Subject,
        reference: &ProcessReference,
    ) -> Result<Option<(&'document App, &'document Process)>, Refusal> {
        let unresolved = |app: &App, at| Refusal::Unresolved { subject: at, names: Subject::Process(reference.clone()), within: Box::new(Subject::from(&app.id)) };
        self.app(declared, &subject, &reference.app)?.map(|app| app.process(&reference.process).map(|process| (app, process)).ok_or_else(|| unresolved(app, subject))).transpose()
    }

    pub fn route_address(&self, route: &Route) -> Result<Option<Address>, Refusal> {
        route
            .zone
            .as_ref()
            .or(self.zone.as_ref())
            .map(|zone| {
                let derived = |text: String| {
                    Domain::try_new(text.as_str())
                        .map_err(|_| Refusal::unhonored(route.subject(zone.id(), route.subdomain.as_ref()), Field::Subdomain, By::RouteDomain(text), &Subject::from(&self.id)))
                };
                let subdomain = match (&self.label, &route.subdomain, matches!(route.target, Target::Identity)) {
                    (None, Some(subdomain), _) => Some(subdomain.clone()),
                    (None, None, true) => Some(literal!(Domain, "auth")),
                    (None, None, false) => None,
                    (Some(label), Some(subdomain), _) => Some(derived(format!("{label}-{subdomain}"))?),
                    (Some(label), None, true) => Some(derived(format!("auth-{label}"))?),
                    (Some(label), None, false) => Some(derived(label.to_string())?),
                };
                let fqdn = match &subdomain {
                    Some(subdomain) => derived(format!("{subdomain}.{}", zone.id().domain))?,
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
    pub fn new(weekdays: NEBTreeSet<Weekday>, start: u8, end: u8) -> Result<Self, Refusal> {
        (start != end && start < 24 && end < 24).then_some(Self { weekdays, start, end }).ok_or_else(|| Refusal::Value { rule: Rule::Window, found: format!("{start} to {end}") })
    }

    #[must_use]
    pub const fn weekdays(&self) -> &NEBTreeSet<Weekday> { &self.weekdays }

    #[must_use]
    pub const fn start(&self) -> u8 { self.start }

    #[must_use]
    pub const fn end(&self) -> u8 { self.end }

    #[must_use]
    pub fn is_open(&self, at: jiff::Timestamp) -> bool {
        use jiff::civil::Weekday::{Friday, Monday, Saturday, Sunday, Thursday, Tuesday, Wednesday};
        let at = jiff::tz::Offset::UTC.to_datetime(at);
        let hour = at.hour().cast_unsigned();
        let weekday = match (self.start < self.end, hour) {
            (true, hour) if (self.start..self.end).contains(&hour) => Some(at.weekday()),
            (false, hour) if hour >= self.start => Some(at.weekday()),
            (false, hour) if hour < self.end => Some(at.weekday().previous()),
            _ => None,
        };
        weekday.is_some_and(|day| {
            self.weekdays.contains(&match day {
                Monday => Weekday::Mon,
                Tuesday => Weekday::Tue,
                Wednesday => Weekday::Wed,
                Thursday => Weekday::Thu,
                Friday => Weekday::Fri,
                Saturday => Weekday::Sat,
                Sunday => Weekday::Sun,
            })
        })
    }
}

impl<'de> Deserialize<'de> for Window {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let Hours { weekdays, start, end } = Hours::deserialize(deserializer)?;
        let weekdays = NEBTreeSet::try_from_set(weekdays).ok_or_else(|| D::Error::custom(Refusal::Value { rule: Rule::Window, found: "[]".to_owned() }))?;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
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

pub(crate) fn check<'document>(document: &'document Document, declared: &'document Index<'document, Id<{ Kind::App }>, App>) -> impl Iterator<Item = Refusal> {
    let Document { apps, environments, .. } = document;
    let (names, refused): (Vec<_>, Vec<_>) = environments
        .iter()
        .map(|environment| {
            let within = Subject::from(&environment.id);
            let route::Findings { names, refusals: route_faults, overlapping } = route::check(environment, declared);
            let service::Findings { serving, placing, repeated: repeated_services } = service::check(environment, apps, declared);
            let listed = environment.apps.iter().flatten().collect::<BTreeSet<_>>().into_iter().filter_map(|app| environment.app(declared, &within, app).err());
            let scrapes = duplicates(environment.prometheus.iter().map(|scrape| Subject::Scrape(scrape.service.clone())), within.clone())
                .chain(duplicates(environment.prometheus.iter().map(|scrape| Subject::ScrapeEndpoint(scrape.endpoint.to_string())), within.clone()));
            let machines = environment.machines.iter().map(|machine| &machine.id).collect::<BTreeSet<_>>();
            let ingress = environment.ingress.as_ref().filter(|ingress| !machines.contains(&ingress.machine)).map(|ingress| Refusal::Unresolved {
                subject: within.clone(),
                names: Subject::from(&ingress.machine),
                within: Box::new(within.clone()),
            });
            let retiring = environment.retire_machines.iter();
            let retirements = duplicates(retiring.clone().map(|retired| &retired.machine), within.clone()).chain(retiring.filter_map(|retired| {
                let by = match (machines.contains(&retired.machine), &retired.capacity) {
                    (true, _) => By::Retired,
                    (false, Capacity::Ssh(_)) => By::Provider,
                    (false, _) => return None,
                };
                Some(Refusal::unhonored(Subject::from(&retired.machine), Field::RetireMachine, by, &within))
            }));
            let repeated_settings = duplicates(environment.settings.iter().map(|row| Subject::from(Row::Override { app: row.app.clone() })), within.clone());
            let refusals = check_workloads(&within, &environment.containers, &environment.daemons)
                .chain(listed)
                .chain(scrapes)
                .chain(environment.machines.iter().flat_map(|machine| machine.check(environment)))
                .chain(check_jumps(environment))
                .chain(retirements)
                .chain(ingress)
                .chain(network::check(environment))
                .chain(serving)
                .chain(placing)
                .chain(check_settings(environment, declared))
                .chain(route_faults)
                .chain(repeated_services)
                .chain(repeated_settings)
                .chain(overlapping)
                .collect::<Vec<_>>();
            (names, refusals)
        })
        .unzip();
    let records = repeated(names.into_iter().flatten()).into_iter().map(|((visibility, host), by)| Refusal::Duplicate { subject: Subject::RouteHost { host, visibility }, by });
    let stated = duplicates(environments.iter().map(|environment| &environment.id), Subject::Backend);
    let machines = duplicates(environments.iter().flat_map(|environment| environment.machines.iter().map(|machine| &machine.id)), Subject::Backend);
    stated.chain(machines).chain(records).chain(refused.into_iter().flatten())
}

fn check_settings<'document>(environment: &'document Environment, declared: &'document Index<'document, Id<{ Kind::App }>, App>) -> impl Iterator<Item = Refusal> {
    let within = Subject::from(&environment.id);
    let settings = environment.settings.iter().filter_map(move |Override { app, values }| {
        let subject = Subject::from(Row::Override { app: app.clone() });
        environment.app(declared, &subject, app).map(|stated| stated.map(|stated| values.keys().map(move |key| (app, subject.clone(), key, stated.settings.get(key))))).transpose()
    });
    settings.flatten_ok().filter_map(move |entry| match entry {
        Err(refusal) => Some(refusal),
        Ok((_, _, _, Some(Setting::Plain(_)))) => None,
        Ok((_, subject, key, Some(Setting::Secret))) => Some(Refusal::unhonored(subject, Field::Value(key.clone()), By::Secret, &within)),
        Ok((app, subject, key, None)) => Some(Refusal::Unresolved { subject, names: Subject::Owner(Owner::App { app: app.clone(), key: key.clone() }), within: Box::new(Subject::from(app)) }),
    })
}

pub(crate) fn check_workloads<'environment>(within: &'environment Subject, containers: &'environment [Container], daemons: &'environment [Daemon]) -> impl Iterator<Item = Refusal> {
    let repeats = iter::chain(duplicates(containers.iter().map(|container| &container.id), within.clone()), duplicates(daemons.iter().map(|daemon| &daemon.id), within.clone()));
    let restarting = containers.iter().filter(|container| container.lifetime == Lifetime::Ephemeral && container.keep.restart.is_some_and(|restart| restart != Restart::Never));
    let restarts = restarting.map(|container| Refusal::unhonored(Subject::from(&container.id), Field::Restart, By::Ephemeral, within));
    let renamed = daemons.iter().filter_map(|daemon| match (&daemon.binary, daemon.command.program.bare()) {
        (Binary::File(file), Some(program)) if Path::new(file).file_name().is_none_or(|name| name != program) =>
            Some(Refusal::unhonored(Subject::from(&daemon.id), Field::Program(program.to_owned()), By::Upload, within)),
        (_, _) => None,
    });
    let after = grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| (&daemon.id, &daemon.after)));
    let undeclared = after.iter().flat_map(|(&daemon, ids)| {
        ids.iter().filter(|&id| !after.contains_key(id)).map(move |&id| Refusal::Unresolved { subject: Subject::from(daemon), names: Subject::from(id), within: Box::new(within.clone()) })
    });
    let edges = after.iter().flat_map(|(&daemon, ids)| ids.iter().map(move |&id| (daemon.name(), id.name())));
    let looped = cycles(edges);
    let ordering =
        undeclared.chain(after.keys().filter(|daemon| looped.contains(daemon.name())).map(|&daemon| Refusal::Cycle { daemon: daemon.clone(), within: Box::new(within.clone()) })).collect::<Vec<_>>();
    repeats.chain(ordering).chain(restarts).chain(renamed)
}
