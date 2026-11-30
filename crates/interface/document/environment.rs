use core::iter;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::Itertools as _;
use nonempty_collections::{NEBTreeSet, NEVec};
use petgraph::algo::tarjan_scc;
use petgraph::graph::{DiGraph, NodeIndex};
use schemars::transform::Transform as _;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::{self, MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{self, Error as _, IntoDeserializer as _, MapAccess, SeqAccess, Unexpected};
use serde::{Deserialize, Deserializer};
use serde_with::{DeserializeAs as _, MapPreventDuplicates, SetPreventDuplicates, serde_as};

use crate::decode::{duplicates, unhonored};
use crate::tagged::ExternallyTagged;
use crate::{
    App, Binary, Bucket, By, Capacity, Category, Container, Daemon, Document, Domain, Duration, Field, Form, Host, HttpPath, Id, Key, Kind, Lifetime, MemberOverride, Name, Named, Owner, Part,
    Process, ProcessReference, Program, ROOT_KEY, Refusal, Request, Restart, Role, Row, Rule, Secret, Served, Setting, Subject, Tagged, Text, Thing, UserName, VariableName, Zone, ZoneId, grouped,
    literal, machine_key, repeated, serves, shared,
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "How an environment places what runs on its machines.")]
#[serde(rename_all = "lowercase")]
pub enum Scheduling {
    #[schemars(description = "Docker Engine on each machine, the engine placing each thing on one machine with no scheduler.")]
    #[default]
    Machine,
    #[schemars(description = "One K3s cluster over the machines, whose scheduler places, restarts, and replaces what no row constrains.")]
    Cluster,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "How a stateful instance moves to another machine or form, from the closed set a writer states one from.")]
#[serde(rename_all = "lowercase")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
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

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "An environment of the backend, holding what its writer stated, each field left out at its own default or at the one the \
    resolver derives.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "environment", module: "zirbana", positional: vec!["id"] })]
pub struct Environment {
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
    #[schemars(description = "Docker Engine on each machine, or one K3s cluster across them: `'machine'` unless stated.")]
    #[serde(default)]
    pub scheduling: Scheduling = Scheduling::Machine,
    #[schemars(description = "Form of each category, and of each slot of the backend, where it differs here from the backend's `forms`.")]
    #[serde(default)]
    pub forms: Vec<Form> = Vec::new(),
    #[schemars(description = "Member serving each category in place of the catalog's default.")]
    #[serde(default)]
    pub members: Vec<MemberOverride> = Vec::new(),
    #[schemars(description = "Bucket every stateful part of this environment backs up into, where the plan warns of none.")]
    pub backup: Option<Bucket> = None,
    #[schemars(description = "Instances that need their own values, each replacing the instance its member derives here.")]
    #[serde(default)]
    pub instances: Vec<Instance> = Vec::new(),
    #[schemars(description = "Apps of the backend that run here, at least one: every app unless stated.")]
    #[schemars(with = "Option<Vec<Id<{ Kind::App }>>>", length(min = 1))]
    pub apps: Option<NEVec<Id<{ Kind::App }>>> = None,
    #[schemars(description = "Where a process, a container, a daemon, or an instance runs, and how many copies, beside the placement the engine \
        derives and records.")]
    #[serde(default)]
    pub place: Vec<Place> = Vec::new(),
    #[schemars(description = "Host names and paths that reach a process, a container, or the directory, beside the routes the resolver derives.")]
    #[serde(default)]
    pub routes: Vec<Route> = Vec::new(),
    #[schemars(description = "Values of an app's plain settings here, one row per app.")]
    #[serde(default)]
    pub settings: Vec<Set> = Vec::new(),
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

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(description = "Whole hours in UTC, on each of its weekdays, inside which a step that pauses an instance's writes runs.")]
#[schemars(deny_unknown_fields)]
pub struct Window {
    #[schemars(description = "Weekdays it opens on, at least one.")]
    #[schemars(with = "BTreeSet<Weekday>", length(min = 1))]
    pub weekdays: NEBTreeSet<Weekday>,
    #[schemars(description = "Whole UTC hour it opens at, from 0 to 23.")]
    #[schemars(range(max = 23))]
    pub start: u8,
    #[schemars(description = "Whole UTC hour it closes at, excluded, from 0 to 23 and other than `start`, below `start` where it closes past \
        midnight.")]
    #[schemars(range(max = 23))]
    pub end: u8,
}

impl<'de> Deserialize<'de> for Window {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let Hours { weekdays, start, end } = Hours::deserialize(deserializer)?;
        match (NEBTreeSet::try_from_set(weekdays), start != end && start < 24 && end < 24) {
            (Some(weekdays), true) => Ok(Self { weekdays, start, end }),
            (Some(_), false) => Err(D::Error::custom(Refusal::Value { rule: Rule::Window, found: format!("{start} to {end}") })),
            (None, _) => Err(D::Error::custom(Refusal::Value { rule: Rule::Window, found: "[]".to_owned() })),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A machine of an environment, and what it runs on.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "machine", module: "zirbana", positional: vec!["id", "capacity"] })]
pub struct Machine {
    #[schemars(description = "Identity of this machine: `machine:` and the name its writer chose.")]
    #[schemars(transform = Role::Identity)]
    pub id: Id<{ Kind::Machine }>,
    #[schemars(description = "What it runs on: a server a vendor rents, or a machine a project owns.")]
    pub capacity: Capacity,
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A machine a project owns, reached over SSH by a user who holds passwordless sudo there, its key held in the secret store \
    by machine name.")]
#[serde(deny_unknown_fields)]
pub struct Ssh {
    #[schemars(description = "Its IP address or host name.")]
    pub host: Host,
    #[schemars(description = "User it is reached as: `root` unless stated.")]
    #[serde(default)]
    pub user: UserName,
}

// --- [INSTANCES]

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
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
    pub serves: Option<NEVec<Serve>> = None,
    #[schemars(description = "Method of the move a change of its machine or form takes, in place of the method the plan derives.")]
    pub r#move: Option<Move> = None,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, JsonSchema)]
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
    where E: de::Error {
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

// --- [PLACEMENT]

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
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

#[derive(Debug, PartialEq, Eq)]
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
    where E: de::Error {
        match (word.parse(), Form::deserialize(word.into_deserializer())) {
            (Ok(machine), _) => Ok(Self::Machines(NEVec::new(machine))),
            (
                Err(
                    Refusal::Value { rule: _, found: _ }
                    | Refusal::Duplicate { subject: _, by: _ }
                    | Refusal::Unresolved { subject: _, names: _, within: _ }
                    | Refusal::Unhonored { subject: _, field: _, by: _, within: _ }
                    | Refusal::Cycle { daemon: _, within: _ },
                ),
                Ok(form),
            ) => Ok(Self::Form(form)),
            (Err(refused), Err(value::Error { .. })) => Err(E::custom::<Refusal>(refused)),
        }
    }

    fn entries<A>(_: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Err(A::Error::invalid_type(Unexpected::Map, &Self::EXPECTED))
    }

    fn items<A>(seq: A) -> Result<Self, A::Error>
    where A: SeqAccess<'de> {
        NEVec::deserialize(SeqAccessDeserializer::new(seq)).map(Self::Machines)
    }
}

// --- [ROUTES]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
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
    pub path: Option<HttpPath> = None,
    #[schemars(description = "How long the reverse proxy waits for an answer: its member's own unless stated.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Zone it answers under, where it is another than its environment's.")]
    pub zone: Option<Zone> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Process(ProcessReference),
    Container(Id<{ Kind::Container }>),
    Identity,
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
    where E: de::Error {
        match (Part::deserialize(word.into_deserializer()), word.parse()) {
            (Ok(Part::Identity), _) => Ok(Self::Identity),
            (Ok(Part::Postgres | Part::Bucket | Part::Cache | Part::Kv | Part::Stream), _) => Err(E::invalid_value(Unexpected::Str(word), &Self::EXPECTED)),
            (Err(value::Error { .. }), Ok(container)) => Ok(Self::Container(container)),
            (Err(value::Error { .. }), Err(refused)) => Err(E::custom::<Refusal>(refused)),
        }
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        ProcessReference::deserialize(MapAccessDeserializer::new(map)).map(Self::Process)
    }
}

// --- [SETTINGS]

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "Values of one app's plain settings in an environment.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "set", module: "zirbana", positional: vec!["app", "values"] })]
pub struct Set {
    #[schemars(description = "The app whose settings it sets.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Text of each plain setting it sets, by the setting's key.")]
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

pub fn answered(environment: &Environment, route: &Route) -> Result<Option<(ZoneId, Option<Domain>)>, Refusal> {
    let Some(Zone::Cloudflare(zone)) = route.zone.as_ref().or(environment.zone.as_ref()) else { return Ok(None) };
    let subdomain = match (&environment.label, &route.subdomain, &route.target) {
        (None, Some(subdomain), Target::Process(_) | Target::Container(_) | Target::Identity) => Some(subdomain.clone()),
        (None, None, Target::Identity) => Some(literal!(Domain, "auth")),
        (None, None, Target::Process(_) | Target::Container(_)) => None,
        (Some(label), Some(subdomain), Target::Process(_) | Target::Container(_) | Target::Identity) => Some(Domain::try_new(format!("{label}-{subdomain}"))?),
        (Some(label), None, Target::Identity) => Some(Domain::try_new(format!("auth-{label}"))?),
        (Some(label), None, Target::Process(_) | Target::Container(_)) => Some(Domain::try_new(label.as_ref())?),
    };
    Ok(Some((zone.id.clone(), subdomain)))
}

pub(crate) fn kept<'environment>(within: &'environment Subject, containers: &'environment [Container], daemons: &'environment [Daemon]) -> impl Iterator<Item = Refusal> {
    let repeats = iter::chain(duplicates(containers.iter().map(|container| &container.id), within.clone()), duplicates(daemons.iter().map(|daemon| &daemon.id), within.clone()));
    let restarting = containers.iter().filter(|container| container.lifetime == Lifetime::Ephemeral && container.keep.restart.is_some_and(|restart| restart != Restart::Never));
    let restarts = restarting.map(|container| unhonored(Subject::from(&container.id), Field::Restart, By::Ephemeral, within));
    let renamed = daemons.iter().filter_map(|daemon| match (&daemon.binary, &daemon.command.program) {
        (Binary::File(file), Program::Bare(program)) if Path::new(file).file_name().is_none_or(|name| name != &**program) =>
            Some(unhonored(Subject::from(&daemon.id), Field::Program(program.to_string()), By::Upload, within)),
        (Binary::File(_) | Binary::Present, Program::Bare(_) | Program::Absolute(_)) => None,
    });
    let after = grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| (&daemon.id, &daemon.after)));
    let undeclared = after.iter().flat_map(|(daemon, ids)| {
        ids.iter().filter(|id| !after.contains_key(*id)).map(|id| Refusal::Unresolved { subject: Subject::from(*daemon), names: Subject::from(*id), within: Box::new(within.clone()) })
    });
    let ids = after.keys().copied().collect::<Vec<_>>();
    let positions = ids.iter().enumerate().map(|(at, id)| (*id, at)).collect::<BTreeMap<_, _>>();
    let edges = after.values().enumerate().flat_map(|(from, next)| next.iter().filter_map(|id| positions.get(id)).map(move |to| (from, *to)));
    let graph = DiGraph::<(), (), usize>::from_edges(edges);
    let looped = tarjan_scc(&graph).into_iter().filter(|part| part.len() > 1 || part.iter().any(|node| graph.contains_edge(*node, *node)));
    let looped = looped.flatten().map(NodeIndex::index).collect::<BTreeSet<_>>();
    let cycles = looped.into_iter().filter_map(|at| ids.get(at)).map(|daemon| Refusal::Cycle { daemon: (*daemon).clone(), within: Box::new(within.clone()) });
    let ordering = undeclared.chain(cycles).collect::<Vec<_>>();
    repeats.chain(ordering).chain(restarts).chain(renamed)
}

pub(crate) fn broken(document: &Document) -> impl Iterator<Item = Refusal> {
    let Document { schema: _, backend: _, network: _, forms: _, local: _, apps, environments, timeout: _ } = document;
    let declared = apps.iter().map(|app| (&app.id, app)).collect::<BTreeMap<_, _>>();
    let requested = apps.iter().flat_map(|app| app.needs.values()).filter_map(shared).collect::<BTreeSet<_>>();
    let root = HttpPath::from_static("/");
    let (names, refused): (Vec<_>, Vec<_>) = environments
        .iter()
        .map(|environment| {
            let within = Subject::from(&environment.id);
            let (addressed, routed) = routes(environment, &declared, &root);
            let rows = duplicates(environment.instances.iter().map(|instance| &instance.id), within.clone())
                .chain(duplicates(environment.place.iter().map(|row| Subject::from(Row::Place { thing: row.thing.clone() })), within.clone()))
                .chain(duplicates(environment.settings.iter().map(|row| Subject::from(Row::Set { app: row.app.clone() })), within.clone()))
                .chain(duplicates(addressed.iter().map(|held| address(held, &root)), within.clone()));
            let names = addressed.iter().map(|(_, zone, subdomain)| ((zone.clone(), subdomain.clone()), within.clone())).collect::<Vec<_>>();
            let declaring = kept(&within, &environment.containers, &environment.daemons).chain(listed(environment, &declared));
            let placed = serving(environment, &declared, &requested).chain(placing(environment, &declared)).chain(set(environment, &declared));
            let refusals = declaring.chain(placed).chain(routed).chain(rows).collect::<Vec<_>>();
            (names, refusals)
        })
        .unzip();
    let records = repeated(names.into_iter().flatten()).into_iter().map(|((zone, subdomain), by)| Refusal::Duplicate { subject: Subject::from(Row::Route { zone, subdomain, path: None }), by });
    let stated = duplicates(environments.iter().map(|environment| &environment.id), Subject::Backend);
    let machines = duplicates(environments.iter().flat_map(|environment| environment.machines.iter().map(|machine| &machine.id)), Subject::Backend);
    let owned = environments.iter().flat_map(|environment| &environment.machines).filter(|machine| matches!(machine.capacity, Capacity::Ssh(_)));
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

fn found<'document>(declared: &BTreeMap<&Id<{ Kind::App }>, &'document App>, environment: &Environment, subject: &Subject, app: &Id<{ Kind::App }>) -> Result<&'document App, Refusal> {
    let unresolved = |scope: Subject| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(app), within: Box::new(scope) };
    let of = declared.get(app).copied().ok_or_else(|| unresolved(Subject::Backend))?;
    environment.apps.as_ref().is_none_or(|runs| runs.contains(app)).then_some(of).ok_or_else(|| unresolved(Subject::from(&environment.id)))
}

fn process_of<'document>(declared: &BTreeMap<&Id<{ Kind::App }>, &'document App>, environment: &Environment, subject: Subject, reference: &ProcessReference) -> Result<&'document Process, Refusal> {
    let app = found(declared, environment, &subject, &reference.app)?;
    app.processes.get(&reference.process).ok_or_else(|| Refusal::Unresolved { subject, names: Subject::Process(reference.clone()), within: Box::new(Subject::from(&app.id)) })
}

fn listed<'document>(environment: &'document Environment, declared: &BTreeMap<&Id<{ Kind::App }>, &'document App>) -> impl Iterator<Item = Refusal> {
    let within = Subject::from(&environment.id);
    let stated = environment.apps.iter().flatten().collect::<BTreeSet<_>>();
    stated.into_iter().filter_map(move |app| found(declared, environment, &within, app).err())
}

fn serving<'document>(environment: &'document Environment, declared: &BTreeMap<&Id<{ Kind::App }>, &'document App>, requested: &BTreeSet<&Name>) -> impl Iterator<Item = Refusal> {
    environment.instances.iter().flat_map(move |instance| {
        let subject = Subject::from(&instance.id);
        instance.serves.iter().flatten().collect::<BTreeSet<_>>().into_iter().filter_map(move |serve| match serve {
            Serve::App(app) => found(declared, environment, &subject, app).err(),
            Serve::Queue(name) =>
                (!requested.contains(name)).then(|| Refusal::Unresolved { subject: subject.clone(), names: Subject::Owner(Owner::Backend { name: name.clone() }), within: Box::new(Subject::Backend) }),
        })
    })
}

fn placing<'document>(environment: &'document Environment, declared: &BTreeMap<&Id<{ Kind::App }>, &'document App>) -> impl Iterator<Item = Refusal> {
    let containers = environment.containers.iter().map(|container| &container.id).collect::<BTreeSet<_>>();
    let daemons = environment.daemons.iter().map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
    let instances = environment.instances.iter().map(|instance| (&instance.id, instance.part)).collect::<BTreeMap<_, _>>();
    let machines = environment.machines.iter().map(|machine| &machine.id).collect::<BTreeSet<_>>();
    environment.place.iter().flat_map(move |Place { thing, on, replicas: _ }| {
        let row = Subject::from(Row::Place { thing: thing.clone() });
        let lacked = |names: Subject| Refusal::Unresolved { subject: row.clone(), names, within: Box::new(Subject::from(&environment.id)) };
        let (missing, of) = match thing {
            Thing::Process(reference) => (process_of(declared, environment, row.clone(), reference).err(), None),
            Thing::Container(id) => ((!containers.contains(id)).then(|| lacked(Subject::from(id))), None),
            Thing::Daemon(id) => ((!daemons.contains(id)).then(|| lacked(Subject::from(id))), None),
            Thing::Instance(id) => instances.get(id).map_or_else(|| (Some(lacked(Subject::from(id))), None), |part| (None, Some(Category::from(*part)))),
            Thing::Part(part) => (None, Some(Category::from(*part))),
        };
        let stated = match on {
            Some(On::Machines(stated)) => stated.iter().collect::<BTreeSet<_>>(),
            Some(On::Form(_)) | None => BTreeSet::new(),
        };
        let outside = stated.into_iter().filter(|machine| !machines.contains(*machine)).map(|machine| lacked(Subject::from(machine)));
        let unheld = match on {
            Some(On::Form(form)) if of.is_none_or(|served| serves(*form) != Served::Category(served)) => Some(*form),
            Some(On::Form(_) | On::Machines(_)) | None => None,
        };
        let unheld = unheld.map(|form| unhonored(row.clone(), Field::On, By::Form(form), &Subject::from(&environment.id)));
        iter::chain(missing, outside).chain(unheld).collect::<Vec<_>>()
    })
}

fn set<'document>(environment: &'document Environment, declared: &BTreeMap<&Id<{ Kind::App }>, &'document App>) -> impl Iterator<Item = Refusal> {
    environment.settings.iter().flat_map(move |Set { app, values }| {
        let subject = Subject::from(Row::Set { app: app.clone() });
        let (of, refused) = found(declared, environment, &subject, app).map_or_else(|unresolved| (None, Some(unresolved)), |declaring| (Some(declaring), None));
        let keyed = of.into_iter().flat_map(|declaring| values.keys().map(move |key| (key, declaring.settings.get(key))));
        let keys = keyed.filter_map(move |(key, setting)| match setting {
            None => Some(Refusal::Unresolved { subject: subject.clone(), names: Subject::Owner(Owner::App { app: app.clone(), key: key.clone() }), within: Box::new(Subject::from(app)) }),
            Some(Setting::Secret) => Some(unhonored(subject.clone(), Field::Value(key.clone()), By::Secret, &Subject::from(&environment.id))),
            Some(Setting::Plain(_)) => None,
        });
        iter::chain(refused, keys)
    })
}

fn routes<'document>(environment: &'document Environment, declared: &BTreeMap<&Id<{ Kind::App }>, &'document App>, root: &HttpPath) -> (Vec<(&'document Route, ZoneId, Option<Domain>)>, Vec<Refusal>) {
    let within = Subject::from(&environment.id);
    let containers = environment.containers.iter().map(|container| (&container.id, container.port)).collect::<BTreeMap<_, _>>();
    let (answering, misnamed): (Vec<_>, Vec<_>) = environment.routes.iter().map(|route| answered(environment, route).map(|name| (route, name))).partition_result();
    let zoneless = answering.iter().any(|(_, name)| name.is_none()).then(|| unhonored(within.clone(), Field::Routes, By::NoZone, &Subject::Backend));
    let addressed = answering.into_iter().filter_map(|(route, name)| name.map(|(zone, subdomain)| (route, zone, subdomain))).collect::<Vec<_>>();
    let unported = addressed.iter().filter_map(|routed| {
        let at = address(routed, root);
        let ported = match &routed.0.target {
            Target::Process(reference) => process_of(declared, environment, at.clone(), reference).map(|process| process.port.is_some()),
            Target::Container(id) => containers.get(id).map(Option::is_some).ok_or_else(|| Refusal::Unresolved { subject: at.clone(), names: Subject::from(id), within: Box::new(within.clone()) }),
            Target::Identity => Ok(true),
        };
        match ported {
            Ok(true) => None,
            Ok(false) => Some(unhonored(at, Field::Target, By::Port, &within)),
            Err(refused) => Some(refused),
        }
    });
    let directories = addressed.iter().filter(|(route, _, _)| matches!(route.target, Target::Identity)).map(|(_, zone, subdomain)| (zone, subdomain)).collect::<BTreeSet<_>>();
    let hosts = repeated(addressed.iter().map(|routed| ((&routed.1, &routed.2), address(routed, root))));
    let claimed = hosts.into_iter().filter(|(host, _)| directories.contains(host));
    let claimed = claimed.map(|((zone, subdomain), by)| Refusal::Duplicate { subject: Subject::from(Row::Route { zone: zone.clone(), subdomain: subdomain.clone(), path: None }), by });
    let refused = zoneless.into_iter().chain(misnamed).chain(unported).chain(claimed).collect();
    (addressed, refused)
}

fn address((route, zone, subdomain): &(&Route, ZoneId, Option<Domain>), root: &HttpPath) -> Subject {
    Subject::from(Row::Route { zone: zone.clone(), subdomain: subdomain.clone(), path: route.path.clone().filter(|path| path != root) })
}
