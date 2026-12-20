use core::iter;
use core::net::IpAddr;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use email_address::{EmailAddress, Options};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use schemars::transform::Transform;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::{self, MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{Error, IntoDeserializer, MapAccess, SeqAccess, Unexpected};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::{DeserializeAs, MapPreventDuplicates, SetPreventDuplicates, serde_as};
use strum::VariantArray;

use crate::application::{App, ROOT_KEY, Setting, machine_key};
use crate::catalog::MemberOverride;
use crate::category::{Category, Part, Served};
use crate::contract::Role;
use crate::definition::{Document, Lookup, Occurrences, cycles, duplicates, unhonored};
use crate::dns::Zone;
use crate::error::{By, Field, Refusal, Row, Rule, Subject, grouped, repeated};
use crate::identity::{Id, Kind, Owner, ProcessReference, Thing, ZoneId};
use crate::literal;
use crate::local::{Binary, Container, Daemon};
use crate::machine::{Capacity, Machine, Retirement};
use crate::measure::Duration;
use crate::names::{Domain, Key, Name, VariableName};
use crate::network::Endpoint;
use crate::network::vpc::VirtualNetwork;
use crate::process::{HttpPath, Lifetime, Restart, optional_route_path};
use crate::provider::Form;
use crate::secret::Secret;
use crate::service::{Named, Request, shared};
use crate::storage::{BackupPolicy, Bucket};
use crate::wire::{ExternallyTagged, Tagged, Text};

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "How a stateful instance moves to another machine or form, from the closed set a writer states one from.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Move {
    #[schemars(description = "A physical standby of the source, promoted.")]
    Physical,
    #[schemars(description = "Logical replication from the source.")]
    Logical,
    #[schemars(description = "A copy of the source taken while its writes are fenced.")]
    Copy,
    #[schemars(description = "The target vendor's import, which carries what its vendor carries and states each kind of record it loses.")]
    Import,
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

// --- [MODELS] --------------------------------------------------------------------------

// --- [ENVIRONMENT]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "An environment of the backend, holding what its writer stated, each field left out at its own default or at the one the \
    resolver derives.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "environment", module: "zirbana", positional: vec!["id"] })]
pub struct Environment {
    #[schemars(description = "Server-start settings for PostgreSQL instances on machines in this environment.")]
    #[serde(default)]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    pub postgres: BTreeMap<String, crate::catalog::postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Identity of this environment: `environment:` and the name its writer chose, which is never `local`.")]
    #[schemars(transform = Role::Identity)]
    pub id: Id<{ Kind::Environment }>,
    #[schemars(description = "Zone its routes, its directory, and its mail answer under, where a route names no zone of its own.")]
    pub zone: Option<Zone> = None,
    #[schemars(description = "Name prefixing each of its names, so it shares a zone and a list of routes with another environment.")]
    pub label: Option<Name> = None,
    #[schemars(description = "Machines this environment places things on, each stated whole here and in no other environment.")]
    #[serde(default)]
    pub machines: Vec<Machine> = Vec::new(),
    #[schemars(description = "Disks, snapshots, addresses, and images owned independently of any machine.")]
    #[serde(default, rename = "machineAssets")]
    pub machine_assets: crate::machine::assets::Inventory = crate::machine::assets::Inventory(Vec::new()),
    #[schemars(description = "Recorded machines to retire. Omitting a machine from the deployment never retires it.")]
    #[serde(default, rename = "retireMachines")]
    pub retire_machines: Vec<Retirement> = Vec::new(),
    #[schemars(description = "Private address spaces, subnet membership and static routes. Each network has its own routing table.")]
    #[serde(default)]
    pub networks: Vec<VirtualNetwork> = Vec::new(),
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
    pub members: Vec<MemberOverride> = Vec::new(),
    #[schemars(description = "Bucket every stateful part of this environment backs up into, where the plan warns of none.")]
    pub backup: Option<Bucket> = None,
    #[schemars(description = "Scheduled backup frequency and retained copies.")]
    #[serde(rename = "backupPolicy")]
    pub backup_policy: Option<BackupPolicy> = None,
    #[schemars(description = "Instances that need their own values, each replacing the instance its member derives here.")]
    #[serde(default)]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Apps of the backend that run here, at least one: every app unless stated.")]
    #[schemars(with = "Option<Vec<Id<{ Kind::App }>>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<crate::wire::Distinct>")]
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

    pub fn subnets_for<'environment>(&'environment self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (&'environment VirtualNetwork, &'environment crate::network::Subnet)> {
        self.networks.iter().flat_map(move |network| network.subnets.iter().filter(move |subnet| subnet.machines.contains(machine)).map(move |subnet| (network, subnet)))
    }

    pub fn route_address(&self, route: &Route) -> Result<Option<RouteAddress>, Refusal> {
        route
            .zone
            .as_ref()
            .or(self.zone.as_ref())
            .map(|zone| {
                let derived = |text: String| {
                    Domain::try_new(text.as_str()).map_err(|_| {
                        unhonored(
                            Row::Route { zone: zone.id().clone(), subdomain: route.subdomain.clone(), path: route.path.clone().filter(|path| path.as_ref() != "/") }.into(),
                            Field::Subdomain,
                            By::RouteDomain(text),
                            &Subject::from(&self.id),
                        )
                    })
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
                Ok(RouteAddress { zone: zone.id().clone(), subdomain, fqdn })
            })
            .transpose()
    }
}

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

// --- [INSTANCES]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "An instance a writer names, for a part that needs its own values.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "instance", module: "zirbana", positional: vec!["part", "id"] })]
pub struct Instance {
    #[schemars(description = "Part it runs, by the word of its request's builder.")]
    #[schemars(transform = Role::Uncalled(&Request::schema_name()))]
    pub part: Part,
    #[schemars(description = "Identity of this instance: `instance:` and the name its writer chose, its part no part of it.")]
    #[schemars(transform = Role::Identity)]
    pub id: Id<{ Kind::Instance }>,
    #[schemars(description = "Major version it holds or raises, the one place a writer names a version, which a hosted form serves where its \
        vendor serves it.")]
    pub major: Option<NonZero<u16>> = None,
    #[schemars(description = "Apps and named queues whose shares sit on it, taken from the first instance of its member: every app unless stated.")]
    #[schemars(with = "Option<Vec<Serve>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<crate::wire::Distinct>")]
    pub serves: Option<NEVec<Serve>> = None,
    #[schemars(description = "Method of the move a change of its machine or form takes, in place of the method the plan derives.")]
    pub r#move: Option<Move> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, JsonSchema)]
#[schemars(description = "What an instance serves: an app by its identity, or a named queue as `needs` prints it.\n\nIts schema sits inline in \
    `serves`, so that a builder takes an app where its identity is printed.")]
#[schemars(inline)]
pub enum Serve {
    #[schemars(description = "A queue the backend owns, as `needs` prints it.")]
    #[schemars(untagged)]
    Queue(#[schemars(with = "Named")] Name),
    #[schemars(description = "An app, by its identity.")]
    #[schemars(untagged)]
    App(Id<{ Kind::App }>),
}

impl<'de> Tagged<'de> for Serve {
    const EXPECTED: &'static str = "an app's identity, or one key `queue` holding a named queue";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        Id::deserialize(word.into_deserializer()).map(Self::App)
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Named::entries(map).map(|Named { name, retention: _ }| Self::Queue(name))
    }
}

impl<'de> Deserialize<'de> for Serve {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        ExternallyTagged::<Self>::deserialize_as(deserializer)
    }
}

impl Serialize for Serve {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::App(app) => app.serialize(serializer),
            Self::Queue(name) => Named::new(name.clone()).serialize(serializer),
        }
    }
}

// --- [PLACEMENT]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Where a thing of an environment runs, and how many copies run.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "place", module: "zirbana", positional: vec!["thing"] })]
pub struct Place {
    #[schemars(description = "What it places: a process of an app, a container, a daemon, an instance, or a part's builder passed uncalled for its \
        derived instance.")]
    #[serde_as(deserialize_as = "ExternallyTagged<Thing>")]
    pub thing: Thing,
    #[schemars(description = "Where it runs, a hard constraint: a machine of its environment, a list of them, or a hosted form of the thing's \
        category, every machine of its environment unless stated.")]
    #[serde_as(deserialize_as = "Option<ExternallyTagged<On>>")]
    #[serde(default)]
    pub on: Option<On> = None,
    #[schemars(description = "How many copies run in all, a stateful instance's primary and its standbys: one on each machine `on` counts unless \
        stated.")]
    pub replicas: Option<NonZero<u16>> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum On {
    Machines(NEVec<Id<{ Kind::Machine }>>),
    Form(Form),
}

impl JsonSchema for On {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "On".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let (machine, form) = (generator.subschema_for::<Id<{ Kind::Machine }>>(), generator.subschema_for::<Form>());
        json_schema!({ "anyOf": [machine, { "type": "array", "items": machine, "minItems": 1 }, form] })
    }
}

impl<'de> Tagged<'de> for On {
    const EXPECTED: &'static str = "a machine's identity, a list of at least one, or a hosted form";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        match word.parse::<Id<{ Kind::Machine }>>() {
            Ok(machine) => Ok(Self::Machines(NEVec::new(machine))),
            Err(refused) => match Form::deserialize(word.into_deserializer()) {
                Ok(form) => Ok(Self::Form(form)),
                Err(value::Error { .. }) => Err(E::custom(refused)),
            },
        }
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Form::deserialize(MapAccessDeserializer::new(map)).map(Self::Form)
    }

    fn items<A>(seq: A) -> Result<Self, A::Error>
    where A: SeqAccess<'de> {
        crate::wire::Distinct::deserialize_as(SeqAccessDeserializer::new(seq)).map(Self::Machines)
    }
}

// --- [ROUTES]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A host name and path under its environment's zone, or a zone of its own, that reach a process, a container, or the \
    directory.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "route", module: "zirbana", positional: vec!["target"] })]
pub struct Route {
    #[schemars(description = "What it reaches, at that thing's `port`.")]
    #[serde_as(deserialize_as = "ExternallyTagged<Target>")]
    pub target: Target,
    #[schemars(description = "Labels under the zone it answers: the zone's apex unless stated, and the directory's `auth`.")]
    pub subdomain: Option<Domain> = None,
    #[schemars(description = "Path from `/` it answers under, every path below it included: `/` unless stated.")]
    #[schemars(with = "Option<String>")]
    #[serde(default, deserialize_with = "optional_route_path")]
    pub path: Option<HttpPath> = None,
    #[schemars(description = "How long the reverse proxy waits for an answer: its member's own unless stated.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Zone it answers under, where it is another than its environment's.")]
    pub zone: Option<Zone> = None,
    #[serde(default)]
    pub visibility: Visibility = Visibility::Public,
    pub edge: Option<crate::provider::cloudflare::Edge> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteAddress {
    pub zone: ZoneId,
    pub subdomain: Option<Domain>,
    pub fqdn: Domain,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, VariantArray, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Visibility {
    #[default]
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "ingress", module: "zirbana", positional: vec!["machine"] })]
pub struct Ingress {
    #[schemars(description = "The machine holding the stable route endpoint.")]
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Stable IPv4 and IPv6 addresses. An empty list asks for the machine's observed public addresses.")]
    #[serde(default)]
    pub addresses: Vec<IpAddr>,
    #[schemars(description = "Time to live for managed DNS records, in seconds.")]
    pub ttl: Option<NonZero<u32>>,
    pub certificates: Option<Acme>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "acme", module: "zirbana", positional: vec!["email"] })]
pub struct Acme {
    #[schemars(description = "Contact address for the ACME account.")]
    #[serde(deserialize_with = "contact_address", serialize_with = "serde_with::As::<serde_with::DisplayFromStr>::serialize")]
    #[schemars(with = "String")]
    pub email: EmailAddress,
    #[schemars(description = "The ACME directory URL. Omit it to use the ingress provider's default.")]
    pub directory: Option<Endpoint>,
}

fn contact_address<'de, D: Deserializer<'de>>(deserializer: D) -> Result<EmailAddress, D::Error> {
    let found = String::deserialize(deserializer)?;
    EmailAddress::parse_with_options(&found, Options::default().without_display_text()).map_err(D::Error::custom)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Identity,
    #[serde(untagged)]
    Process(ProcessReference),
    #[serde(untagged)]
    Container(Id<{ Kind::Container }>),
}

impl JsonSchema for Target {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "Target".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let (process, container) = (generator.subschema_for::<ProcessReference>(), generator.subschema_for::<Id<{ Kind::Container }>>());
        let mut identity = json_schema!({ "type": "string", "const": "identity" });
        Role::Uncalled(&Request::schema_name()).transform(&mut identity);
        json_schema!({ "anyOf": [process, container, identity] })
    }
}

impl<'de> Tagged<'de> for Target {
    const EXPECTED: &'static str = "a process, one object of `app` and `process`, a container's identity, or `identity`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        match Part::deserialize(word.into_deserializer()) {
            Ok(Part::Identity) => Ok(Self::Identity),
            Ok(Part::Postgres | Part::Bucket | Part::Cache | Part::Kv | Part::Stream) => Err(E::invalid_value(Unexpected::Str(word), &Self::EXPECTED)),
            Err(value::Error { .. }) => word.parse().map(Self::Container).map_err(E::custom::<Refusal>),
        }
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        ProcessReference::deserialize(MapAccessDeserializer::new(map)).map(Self::Process)
    }
}

// --- [SETTINGS]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Values of one app's plain settings in an environment.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "override", module: "zirbana", positional: vec!["app", "values"] })]
pub struct Override {
    #[schemars(description = "The app whose settings it overrides.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Text of each plain setting it overrides, by the setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, Text>")]
    pub values: BTreeMap<Key, String>,
}

// --- [CODECS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hours {
    #[serde_as(deserialize_as = "SetPreventDuplicates<_>")]
    weekdays: BTreeSet<Weekday>,
    start: u8,
    end: u8,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn kept<'environment>(within: &'environment Subject, containers: &'environment [Container], daemons: &'environment [Daemon]) -> impl Iterator<Item = Refusal> {
    let repeats = iter::chain(duplicates(containers.iter().map(|container| &container.id), within.clone()), duplicates(daemons.iter().map(|daemon| &daemon.id), within.clone()));
    let restarting = containers.iter().filter(|container| container.lifetime == Lifetime::Ephemeral && container.keep.restart.is_some_and(|restart| restart != Restart::Never));
    let restarts = restarting.map(|container| unhonored(Subject::from(&container.id), Field::Restart, By::Ephemeral, within));
    let renamed = daemons.iter().filter_map(|daemon| match (&daemon.binary, daemon.command.program.bare()) {
        (Binary::File(file), Some(program)) if Path::new(file).file_name().is_none_or(|name| name != program) =>
            Some(unhonored(Subject::from(&daemon.id), Field::Program(program.to_owned()), By::Upload, within)),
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

pub(crate) fn broken<'document>(document: &'document Document, declared: &'document Occurrences<'document, Id<{ Kind::App }>, App>) -> impl Iterator<Item = Refusal> {
    let Document { apps, environments, .. } = document;
    let backend_queues = apps.iter().flat_map(queued).collect::<BTreeSet<_>>();
    let root = HttpPath::from_static("/");
    let address = |(route, address): &(&Route, RouteAddress)| {
        Subject::from(Row::Route { zone: address.zone.clone(), subdomain: address.subdomain.clone(), path: route.path.clone().filter(|path| *path != root) })
    };
    let process_of = |environment: &Environment, subject: Subject, reference: &ProcessReference| {
        let app = found(declared, environment, &subject, &reference.app)?;
        app.map(|app| {
            app.process(&reference.process).map(|process| (app, process)).ok_or_else(|| Refusal::Unresolved {
                subject,
                names: Subject::Process(reference.clone()),
                within: Box::new(Subject::from(&app.id)),
            })
        })
        .transpose()
    };
    let (names, refused): (Vec<_>, Vec<_>) = environments
        .iter()
        .map(|environment| {
            let within = Subject::from(&environment.id);
            let containers = Occurrences::new(environment.containers.iter().map(|container| (&container.id, container)));
            let (raw, misnamed): (Vec<_>, Vec<_>) = environment.routes.iter().partition_map(|route| match environment.route_address(route) {
                Ok(resolved) => itertools::Either::Left((route, resolved)),
                Err(refusal) => itertools::Either::Right((route, refusal)),
            });
            let (addressed, zoneless_routes): (Vec<_>, Vec<_>) = raw.into_iter().partition_map(|(route, name)| match name {
                Some(resolved) => itertools::Either::Left((route, resolved)),
                None => itertools::Either::Right(route),
            });
            let zoneless = (!zoneless_routes.is_empty()).then(|| unhonored(within.clone(), Field::Routes, By::NoZone, &Subject::Backend));
            let (misnamed_routes, misnamed): (Vec<_>, Vec<_>) = misnamed.into_iter().unzip();
            let zoned = addressed
                .iter()
                .map(|routed| (routed.0, address(routed)))
                .chain(misnamed_routes.into_iter().filter_map(|route| {
                    let zone = route.zone.as_ref().or(environment.zone.as_ref())?;
                    Some((route, Subject::from(Row::Route { zone: zone.id().clone(), subdomain: route.subdomain.clone(), path: route.path.clone().filter(|path| *path != root) })))
                }))
                .collect::<Vec<_>>();
            let edge = zoned.iter().filter_map(|(route, at)| {
                let zone = route.zone.as_ref().or(environment.zone.as_ref());
                (route.edge.is_some() && !(route.visibility == Visibility::Public && matches!(zone, Some(Zone::Cloudflare(_)))))
                    .then(|| unhonored(at.clone(), Field::Edge, By::TunnelAuthority, &within))
            });
            let target_port = |at: Subject, target: &Target| match target {
                Target::Process(reference) => process_of(environment, at, reference).map(|found| found.map(|(app, process)| app.serving_port(process).is_some())),
                Target::Container(id) => match containers.get(id) {
                    Lookup::Missing => Err(Refusal::Unresolved { subject: at, names: Subject::from(id), within: Box::new(within.clone()) }),
                    Lookup::Ambiguous => Ok(None),
                    Lookup::Found(container) => Ok(Some(container.port.is_some())),
                },
                Target::Identity => Ok(Some(true)),
            };
            let unported = zoned
                .iter()
                .filter_map(|(route, at)| match target_port(at.clone(), &route.target) {
                    Ok(Some(true) | None) => None,
                    Ok(Some(false)) => Some(unhonored(at.clone(), Field::Target, By::Port, &within)),
                    Err(refused) => Some(refused),
                })
                .chain(zoneless_routes.into_iter().filter_map(|route| target_port(within.clone(), &route.target).err()));
            let directories =
                addressed.iter().filter(|(route, _)| matches!(route.target, Target::Identity)).map(|(route, target)| ((route.visibility, &target.fqdn), target)).collect::<BTreeMap<_, _>>();
            let hosts = repeated(addressed.iter().map(|routed| ((routed.0.visibility, &routed.1.fqdn), address(routed))));
            let claimed = hosts.into_iter().filter_map(|(host, by)| {
                directories.get(&host).map(|target| {
                    let subject = Row::Route { zone: target.zone.clone(), subdomain: target.subdomain.clone(), path: None };
                    Refusal::Duplicate { subject: subject.into(), by }
                })
            });
            let paths = zoned.iter().filter(|(route, _)| route.path.as_ref().is_some_and(HttpPath::has_query)).map(|(_, at)| unhonored(at.clone(), Field::RoutePath, By::RouteQuery, &within));
            let route_faults = zoneless.into_iter().chain(misnamed).chain(edge).chain(unported).chain(claimed).chain(paths).collect::<Vec<_>>();
            let overlapping_routes =
                grouped::<_, _, Vec<_>>(addressed.iter().map(|routed| ((routed.0.visibility, &routed.1.fqdn, routed.0.path.as_ref().filter(|path| **path != root)), [address(routed)])))
                    .into_values()
                    .filter_map(|subjects| match subjects.as_slice() {
                        [subject, _, ..] => Some(Refusal::Duplicate { subject: subject.clone(), by: NEBTreeSet::new(within.clone()) }),
                        [] | [_] => None,
                    });
            let rows = duplicates(environment.instances.iter().map(|instance| &instance.id), within.clone())
                .chain(duplicates(environment.place.iter().map(|row| Subject::from(Row::Place { thing: row.thing.clone() })), within.clone()))
                .chain(duplicates(environment.settings.iter().map(|row| Subject::from(Row::Override { app: row.app.clone() })), within.clone()))
                .chain(overlapping_routes);
            let names = addressed.iter().map(|(route, resolved)| ((route.visibility, resolved.fqdn.clone()), within.clone())).collect::<Vec<_>>();
            let listed = environment.apps.iter().flatten().collect::<BTreeSet<_>>().into_iter().filter_map(|app| found(declared, environment, &within, app).err());
            let scrapes = duplicates(environment.prometheus.iter().map(|scrape| Subject::Scrape(scrape.service.clone())), within.clone())
                .chain(duplicates(environment.prometheus.iter().map(|scrape| Subject::ScrapeEndpoint(scrape.endpoint.to_string())), within.clone()));
            let declaring = kept(&within, &environment.containers, &environment.daemons).chain(listed).chain(scrapes);
            let env_queues = apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|runs| runs.contains(&app.id))).flat_map(queued).collect::<BTreeSet<_>>();
            let served = environment.instances.iter().flat_map(|instance| instance.serves.iter().flatten().collect::<BTreeSet<_>>().into_iter().map(move |serve| (instance, serve)));
            let serving = served.filter_map(|(instance, serve)| {
                let subject = Subject::from(&instance.id);
                match serve {
                    Serve::App(app) => found(declared, environment, &subject, app).err(),
                    Serve::Queue(name) => (!env_queues.contains(name)).then(|| {
                        let scope = if backend_queues.contains(name) { within.clone() } else { Subject::Backend };
                        Refusal::Unresolved { subject, names: Subject::Owner(Owner::Backend { name: name.clone() }), within: Box::new(scope) }
                    }),
                }
            });
            let daemons = environment.daemons.iter().map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
            let instances = Occurrences::new(environment.instances.iter().map(|instance| (&instance.id, instance)));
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
                Some(unhonored(Subject::from(&retired.machine), Field::RetireMachine, by, &within))
            }));
            let placing = environment.place.iter().flat_map(|Place { thing, on, replicas: _ }| {
                let row = Subject::from(Row::Place { thing: thing.clone() });
                let lacked = |absent: Subject| Refusal::Unresolved { subject: row.clone(), names: absent, within: Box::new(within.clone()) };
                let (missing, of) = match thing {
                    Thing::Process(reference) => (process_of(environment, row.clone(), reference).err(), None),
                    Thing::Container(id) if matches!(containers.get(id), Lookup::Missing) => (Some(lacked(Subject::from(id))), None),
                    Thing::Daemon(id) if !daemons.contains(id) => (Some(lacked(Subject::from(id))), None),
                    Thing::Container(_) | Thing::Daemon(_) => (None, None),
                    Thing::Instance(id) => match instances.get(id) {
                        Lookup::Missing => (Some(lacked(Subject::from(id))), None),
                        Lookup::Ambiguous => (None, None),
                        Lookup::Found(instance) => (None, Some(Category::from(instance.part))),
                    },
                    Thing::Part(part) => (None, Some(Category::from(*part))),
                };
                let stated = match on {
                    Some(On::Machines(stated)) => stated.iter().collect::<BTreeSet<_>>(),
                    Some(On::Form(_)) | None => BTreeSet::new(),
                };
                let outside = stated.into_iter().filter(|&machine| !machines.contains(machine)).map(|machine| lacked(Subject::from(machine)));
                let service = of.and_then(|category| crate::catalog::interface(category).instance).map(|(category, _)| Served::Category(category));
                let unheld = match (on, thing, service) {
                    (Some(On::Form(_)), Thing::Instance(_), None) => None,
                    (Some(On::Form(form)), _, placement) if placement != Some(form.serves()) => Some(form.clone()),
                    (Some(On::Form(_) | On::Machines(_)) | None, _, _) => None,
                };
                let unheld = unheld.map(|form| unhonored(row.clone(), Field::On, By::Form(Box::new(form)), &within));
                iter::chain(missing, outside).chain(unheld).collect::<Vec<_>>()
            });
            let settings = environment.settings.iter().filter_map(|Override { app, values }| {
                let subject = Subject::from(Row::Override { app: app.clone() });
                found(declared, environment, &subject, app).map(|stated| stated.map(|stated| values.keys().map(move |key| (app, subject.clone(), key, stated.settings.get(key))))).transpose()
            });
            let settings = settings.flatten_ok().filter_map(|entry| match entry {
                Err(refusal) => Some(refusal),
                Ok((_, _, _, Some(Setting::Plain(_)))) => None,
                Ok((_, subject, key, Some(Setting::Secret))) => Some(unhonored(subject, Field::Value(key.clone()), By::Secret, &within)),
                Ok((app, subject, key, None)) => Some(Refusal::Unresolved { subject, names: Subject::Owner(Owner::App { app: app.clone(), key: key.clone() }), within: Box::new(Subject::from(app)) }),
            });
            let placed = serving.chain(placing).chain(settings);
            let servers = environment.machines.iter().flat_map(|machine| machine.refusals(environment));
            let refusals = declaring.chain(servers).chain(retirements).chain(ingress).chain(crate::network::broken(environment)).chain(placed).chain(route_faults).chain(rows).collect::<Vec<_>>();
            (names, refusals)
        })
        .unzip();
    let records = repeated(names.into_iter().flatten()).into_iter().map(|((visibility, host), by)| Refusal::Duplicate { subject: Subject::RouteHost { host, visibility }, by });
    let stated = duplicates(environments.iter().map(|environment| &environment.id), Subject::Backend);
    let machines = duplicates(environments.iter().flat_map(|environment| environment.machines.iter().map(|machine| &machine.id)), Subject::Backend);
    let owned = environments.iter().flat_map(|environment| &environment.machines).filter(|machine| machine.uses_ssh());
    let keyed = owned.map(|machine| (machine_key(&machine.id), Subject::from(&machine.id)));
    let engine = iter::once((literal!(VariableName, ROOT_KEY), Subject::Backend)).chain(keyed).collect::<BTreeMap<_, _>>();
    let secrets = apps.iter().flat_map(|app| {
        let secret = app.settings.iter().filter(|(_, setting)| **setting == Setting::Secret);
        secret.map(|(key, _)| (VariableName::from(key), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })))
    });
    let held = engine.iter().map(|(name, holder)| (name.clone(), holder.clone())).chain(secrets.filter(|(name, _)| engine.contains_key(name)));
    let taken = repeated(held).into_iter().map(|(name, by)| Refusal::Duplicate { subject: Subject::Secret(Secret::Named(name)), by });
    stated.chain(machines).chain(records).chain(taken).chain(refused.into_iter().flatten())
}

fn queued(app: &App) -> impl Iterator<Item = &Name> { app.needs.values().filter(|request| request.queue_role().is_some()).filter_map(shared) }

fn found<'document>(declared: &Occurrences<'document, Id<{ Kind::App }>, App>, environment: &Environment, subject: &Subject, app: &Id<{ Kind::App }>) -> Result<Option<&'document App>, Refusal> {
    let unresolved = |scope: Subject| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(app), within: Box::new(scope) };
    match declared.get(app) {
        Lookup::Missing => Err(unresolved(Subject::Backend)),
        Lookup::Ambiguous => Ok(None),
        Lookup::Found(found) if environment.apps.as_ref().is_none_or(|runs| runs.contains(app)) => Ok(Some(found)),
        Lookup::Found(_) => Err(unresolved(Subject::from(&environment.id))),
    }
}
