use core::iter;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use itertools::Itertools as _;
use nonempty_collections::NEVec;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{self, Error as _, IntoDeserializer as _, MapAccess, SeqAccess, Unexpected};
use serde::{Deserialize, Deserializer};
use serde_with::{DeserializeAs as _, MapPreventDuplicates, serde_as};
use zirbana_types::{
    By, Category, Domain, Duration, ExternallyTagged, Field, Host, HttpPath, Id, Key, Kind, Lifetime, Name, Owner, Part, ProcessReference, Refusal, Restart, Row, Secret, Subject, Tagged, Text, Thing,
    Vendor, ZoneId, grouped, repeated,
};

use crate::{App, Binary, Bucket, Capacity, Container, Daemon, Document, Member, Named, Process, Program, ROOT_KEY, Setting, UserName, Zone, duplicates, machine_key, shared, variable};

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

// --- [MODELS] --------------------------------------------------------------------------

// --- [ENVIRONMENT]

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "An environment of the backend, holding what its writer stated, each field left out at its own default or at the one the \
    resolver derives.")]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "environment", "module": "zirbana", "positional": ["id"] } }))]
pub struct Environment {
    #[schemars(description = "Identity of this environment: `environment:` and the name its writer chose, which is never `local`.")]
    #[schemars(extend("x-zirbana" = "identity"))]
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
    pub forms: Vec<Vendor> = Vec::new(),
    #[schemars(description = "Member serving each category in place of the catalog's default.")]
    #[serde(default)]
    pub members: Vec<Member> = Vec::new(),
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
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A machine of an environment, and what it runs on.")]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "machine", "module": "zirbana", "positional": ["id", "capacity"] } }))]
pub struct Machine {
    #[schemars(description = "Identity of this machine: `machine:` and the name its writer chose.")]
    #[schemars(extend("x-zirbana" = "identity"))]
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
    pub user: Option<UserName> = None,
}

// --- [INSTANCES]

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "An instance a writer names, for a part that needs its own values.")]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "instance", "module": "zirbana", "positional": ["part", "id"] } }))]
pub struct Instance {
    #[schemars(description = "Part it runs, by the word of its request's builder.")]
    #[schemars(extend("x-zirbana" = { "uncalled": "Request" }))]
    pub part: Part,
    #[schemars(description = "Identity of this instance: `instance:` and the name its writer chose, its part no part of it.")]
    #[schemars(extend("x-zirbana" = "identity"))]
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
#[schemars(extend("x-zirbana" = { "builder": { "name": "place", "module": "zirbana", "positional": ["thing"] } }))]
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
    Form(Vendor),
}

impl JsonSchema for On {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "On".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let (machine, form) = (generator.subschema_for::<Id<{ Kind::Machine }>>(), generator.subschema_for::<Vendor>());
        json_schema!({ "anyOf": [machine, { "type": "array", "items": machine, "minItems": 1 }, form] })
    }
}

impl<'de> Tagged<'de> for On {
    const EXPECTED: &'static str = "a machine's identity, a list of at least one, or a hosted form";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        match word.split_once(':') {
            Some(_) => Id::deserialize(word.into_deserializer()).map(|machine| Self::Machines(NEVec::new(machine))),
            None => Vendor::deserialize(word.into_deserializer()).map(Self::Form),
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
#[schemars(extend("x-zirbana" = { "builder": { "name": "route", "module": "zirbana", "positional": ["target"] } }))]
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
        json_schema!({ "anyOf": [process, container, { "type": "string", "const": "identity", "x-zirbana": { "uncalled": "Request" } }] })
    }
}

impl<'de> Tagged<'de> for Target {
    const EXPECTED: &'static str = "a process, one object of `app` and `process`, a container's identity, or `identity`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        match word {
            "identity" => Ok(Self::Identity),
            _ => Id::deserialize(word.into_deserializer()).map(Self::Container),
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
#[schemars(extend("x-zirbana" = { "builder": { "name": "set", "module": "zirbana", "positional": ["app", "values"] } }))]
pub struct Set {
    #[schemars(description = "The app whose settings it sets.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Text of each plain setting it sets, by the setting's key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, Text>")]
    #[schemars(with = "BTreeMap<String, String>")]
    pub values: BTreeMap<Key, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn answered(environment: &Environment, route: &Route) -> Result<Option<(ZoneId, Option<Domain>)>, Refusal> {
    let Some(Zone::Cloudflare(zone)) = route.zone.as_ref().or(environment.zone.as_ref()) else { return Ok(None) };
    let subdomain = match (&environment.label, &route.subdomain, &route.target) {
        (None, Some(subdomain), Target::Process(_) | Target::Container(_) | Target::Identity) => Some(subdomain.clone()),
        (None, None, Target::Identity) => Some(Domain::try_new("auth")?),
        (None, None, Target::Process(_) | Target::Container(_)) => None,
        (Some(label), Some(subdomain), Target::Process(_) | Target::Container(_) | Target::Identity) => Some(Domain::try_new(format!("{label}-{subdomain}"))?),
        (Some(label), None, Target::Identity) => Some(Domain::try_new(format!("auth-{label}"))?),
        (Some(label), None, Target::Process(_) | Target::Container(_)) => Some(Domain::try_new(label.as_ref())?),
    };
    Ok(Some((zone.id.clone(), subdomain)))
}

pub(crate) fn kept<'environment>(within: &Subject, containers: &'environment [Container], daemons: &'environment [Daemon]) -> impl Iterator<Item = Refusal> + use<'environment> {
    let repeats = iter::chain(duplicates(containers.iter().map(|container| &container.id), within.clone()), duplicates(daemons.iter().map(|daemon| &daemon.id), within.clone()));
    let restarting = containers.iter().filter(|container| container.lifetime == Lifetime::Ephemeral && container.keep.restart.is_some_and(|restart| restart != Restart::Never));
    let restarts = restarting.map(|container| Refusal::Unhonored { subject: Subject::from(&container.id), field: Field::Restart, by: By::Ephemeral });
    let renamed = daemons.iter().filter_map(|daemon| match (&daemon.binary, &daemon.command.program) {
        (Binary::File(file), Program::Bare(program)) if Path::new(file).file_name().is_none_or(|name| name != program.as_str()) =>
            Some(Refusal::Unhonored { subject: Subject::from(&daemon.id), field: Field::Program(program.clone()), by: By::Upload }),
        (Binary::File(_) | Binary::Present, Program::Bare(_) | Program::Absolute(_)) => None,
    });
    let after = grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| (&daemon.id, &daemon.after)));
    let reached = |daemon| {
        iter::successors(after.get(daemon).cloned(), |reached: &BTreeSet<_>| {
            let next = reached | &reached.iter().filter_map(|id| after.get(id)).flatten().copied().collect::<BTreeSet<_>>();
            (next.len() > reached.len()).then_some(next)
        })
        .last()
    };
    let undeclared = after.iter().flat_map(|(daemon, ids)| {
        ids.iter().filter(|id| !after.contains_key(*id)).map(|id| Refusal::Unresolved { subject: Subject::from(*daemon), names: Subject::from(*id), within: Box::new(within.clone()) })
    });
    let cycles = after.keys().filter(|daemon| reached(**daemon).is_some_and(|reached| reached.contains(**daemon))).map(|daemon| Refusal::Cycle { daemon: (*daemon).clone() });
    let ordering = undeclared.chain(cycles).collect::<Vec<_>>();
    repeats.chain(ordering).chain(restarts).chain(renamed)
}

pub(crate) fn broken(document: &Document) -> impl Iterator<Item = Refusal> {
    let Document { schema: _, backend: _, network: _, forms: _, local: _, apps, environments } = document;
    let declared = &apps.iter().map(|app| (&app.id, app)).collect::<BTreeMap<_, _>>();
    let requested = &apps.iter().flat_map(|app| app.needs.values()).filter_map(shared).collect::<BTreeSet<_>>();
    #[expect(clippy::expect_used, reason = "`/` opens with `/` and holds no whitespace or control character, all `HttpPath` refuses")]
    let root = HttpPath::try_new("/").expect("a path");
    let each = |environment: &Environment| {
        let within = Subject::from(&environment.id);
        let lacked = |subject: Subject, names: Subject| Refusal::Unresolved { subject, names, within: Box::new(within.clone()) };
        let found = |subject: &Subject, app: &Id<{ Kind::App }>| -> Result<&App, Refusal> {
            let unresolved = |scope: Subject| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(app), within: Box::new(scope) };
            let of = declared.get(app).copied().ok_or_else(|| unresolved(Subject::Backend))?;
            environment.apps.as_ref().is_none_or(|runs| runs.contains(app)).then_some(of).ok_or_else(|| unresolved(within.clone()))
        };
        let process_of = |subject: Subject, reference: &ProcessReference| -> Result<&Process, Refusal> {
            let app = found(&subject, &reference.app)?;
            app.processes.get(&reference.process).ok_or_else(|| Refusal::Unresolved { subject, names: Subject::Process(reference.clone()), within: Box::new(Subject::from(&app.id)) })
        };
        let containers = environment.containers.iter().map(|container| (&container.id, container.port)).collect::<BTreeMap<_, _>>();
        let daemons = environment.daemons.iter().map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
        let instances = environment.instances.iter().map(|instance| (&instance.id, instance.part)).collect::<BTreeMap<_, _>>();
        let machines = environment.machines.iter().map(|machine| &machine.id).collect::<BTreeSet<_>>();
        let listed = environment.apps.iter().flatten().collect::<BTreeSet<_>>().into_iter().filter_map(|app| found(&within, app).err());
        let serving = environment.instances.iter().flat_map(|instance| {
            let subject = Subject::from(&instance.id);
            instance.serves.iter().flatten().collect::<BTreeSet<_>>().into_iter().filter_map(move |serve| match serve {
                Serve::App(app) => found(&subject, app).err(),
                Serve::Queue(name) => (!requested.contains(name)).then(|| Refusal::Unresolved {
                    subject: subject.clone(),
                    names: Subject::Owner(Owner::Backend { name: name.clone() }),
                    within: Box::new(Subject::Backend),
                }),
            })
        });
        let placing = environment.place.iter().flat_map(|Place { thing, on, replicas: _ }| {
            let row = Subject::from(Row::Place { thing: thing.clone() });
            let held = |holds: bool, names: Subject| (!holds).then(|| lacked(row.clone(), names));
            let (missing, of) = match thing {
                Thing::Process(reference) => (process_of(row.clone(), reference).err(), None),
                Thing::Container(id) => (held(containers.contains_key(id), Subject::from(id)), None),
                Thing::Daemon(id) => (held(daemons.contains(id), Subject::from(id)), None),
                Thing::Instance(id) => instances.get(id).map_or_else(|| (Some(lacked(row.clone(), Subject::from(id))), None), |part| (None, Some(Category::from(*part)))),
                Thing::Part(part) => (None, Some(Category::from(*part))),
            };
            let placed = match on {
                Some(On::Machines(stated)) => {
                    let outside = stated.iter().collect::<BTreeSet<_>>().into_iter().filter(|machine| !machines.contains(*machine));
                    outside.map(|machine| lacked(row.clone(), Subject::from(machine))).collect()
                }
                Some(On::Form(form)) if of.is_none_or(|served| zirbana_providers::category(*form) != Some(served)) =>
                    vec![Refusal::Unhonored { subject: row.clone(), field: Field::On, by: By::Form(*form) }],
                Some(On::Form(_)) | None => Vec::new(),
            };
            iter::chain(missing, placed)
        });
        let set = environment.settings.iter().flat_map(|Set { app, values }| {
            let subject = Subject::from(Row::Set { app: app.clone() });
            let (of, refused) = found(&subject, app).map_or_else(|unresolved| (None, Some(unresolved)), |declaring| (Some(declaring), None));
            let keyed = of.into_iter().flat_map(|declaring| values.keys().map(move |key| (key, declaring.settings.get(key))));
            let keys = keyed.filter_map(move |(key, setting)| match setting {
                None => Some(Refusal::Unresolved { subject: subject.clone(), names: Subject::Owner(Owner::App { app: app.clone(), key: key.clone() }), within: Box::new(Subject::from(app)) }),
                Some(Setting::Secret) => Some(Refusal::Unhonored { subject: subject.clone(), field: Field::Value(key.clone()), by: By::Secret }),
                Some(Setting::Plain(_)) => None,
            });
            iter::chain(refused, keys)
        });
        let (answering, misnamed): (Vec<_>, Vec<_>) = environment.routes.iter().map(|route| answered(environment, route).map(|name| (route, name))).partition_result();
        let zoneless = answering.iter().any(|(_, name)| name.is_none()).then(|| Refusal::Unhonored { subject: within.clone(), field: Field::Routes, by: By::NoZone });
        let addressed = answering.into_iter().filter_map(|(route, name)| name.map(|(zone, subdomain)| (route, zone, subdomain))).collect::<Vec<_>>();
        let address = |(route, zone, subdomain): &(&Route, ZoneId, Option<Domain>)| {
            Subject::from(Row::Route { zone: zone.clone(), subdomain: subdomain.clone(), path: route.path.clone().filter(|path| *path != root) })
        };
        let unported = addressed.iter().filter_map(|routed| {
            let at = address(routed);
            let ported = match &routed.0.target {
                Target::Process(reference) => process_of(at.clone(), reference).map(|process| process.port.is_some()),
                Target::Container(id) => containers.get(id).map(Option::is_some).ok_or_else(|| lacked(at.clone(), Subject::from(id))),
                Target::Identity => Ok(true),
            };
            match ported {
                Ok(true) => None,
                Ok(false) => Some(Refusal::Unhonored { subject: at, field: Field::Target, by: By::Port }),
                Err(refused) => Some(refused),
            }
        });
        let directories = addressed.iter().filter(|(route, _, _)| matches!(route.target, Target::Identity)).map(|(_, zone, subdomain)| (zone, subdomain)).collect::<BTreeSet<_>>();
        let hosts = repeated(addressed.iter().map(|routed| ((&routed.1, &routed.2), address(routed))));
        let claimed = hosts.into_iter().filter(|(host, _)| directories.contains(host));
        let claimed = claimed.map(|((zone, subdomain), by)| Refusal::Duplicate { subject: Subject::from(Row::Route { zone: zone.clone(), subdomain: subdomain.clone(), path: None }), by });
        let twice = duplicates(environment.instances.iter().map(|instance| &instance.id), within.clone())
            .chain(duplicates(environment.place.iter().map(|row| Subject::from(Row::Place { thing: row.thing.clone() })), within.clone()))
            .chain(duplicates(environment.settings.iter().map(|row| Subject::from(Row::Set { app: row.app.clone() })), within.clone()))
            .chain(duplicates(addressed.iter().map(address), within.clone()));
        let names = addressed.iter().map(|(_, zone, subdomain)| ((zone.clone(), subdomain.clone()), within.clone())).collect::<Vec<_>>();
        let rules = listed.chain(serving).chain(placing).chain(set).chain(zoneless).chain(misnamed).chain(unported).chain(claimed).chain(twice);
        (names, kept(&within, &environment.containers, &environment.daemons).chain(rules).collect::<Vec<_>>())
    };
    let (names, refused): (Vec<_>, Vec<_>) = environments.iter().map(each).unzip();
    let records = repeated(names.into_iter().flatten()).into_iter().map(|((zone, subdomain), by)| Refusal::Duplicate { subject: Subject::from(Row::Route { zone, subdomain, path: None }), by });
    let stated = duplicates(environments.iter().map(|environment| &environment.id), Subject::Backend);
    let machines = duplicates(environments.iter().flat_map(|environment| environment.machines.iter().map(|machine| &machine.id)), Subject::Backend);
    let owned = environments.iter().flat_map(|environment| &environment.machines).filter(|machine| matches!(machine.capacity, Capacity::Ssh(_)));
    let engine = iter::once((ROOT_KEY.to_owned(), Subject::Backend)).chain(owned.map(|machine| (machine_key(&machine.id), Subject::from(&machine.id)))).collect::<BTreeMap<_, _>>();
    let secrets = apps
        .iter()
        .flat_map(|app| app.settings.iter().filter(|(_, setting)| **setting == Setting::Secret).map(|(key, _)| (variable(key), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() }))));
    let held = engine.iter().map(|(name, holder)| (name.clone(), holder.clone())).chain(secrets.filter(|(name, _)| engine.contains_key(name)));
    let taken = repeated(held).into_iter().map(|(name, by)| Refusal::Duplicate { subject: Subject::Secret(Secret::Named(name)), by });
    stated.chain(machines).chain(records).chain(taken).chain(refused.into_iter().flatten())
}
