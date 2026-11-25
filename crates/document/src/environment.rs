//! An environment of the backend: its zone, its label, the machines it places things on, how it schedules, the instances, rows, containers, and
//! daemons it holds, and the rules across them, which `local` takes as the environment of this computer, one that holds no machine.

use core::iter;
use core::marker::PhantomData;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use nonempty_collections::NEVec;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, Error as _, IntoDeserializer as _, MapAccess, SeqAccess, Unexpected};
use serde::{Deserialize, Deserializer};
use serde_with::{DeserializeAs as _, MapPreventDuplicates, serde_as};
use zirbana_catalog::Category;
use zirbana_types::{
    By, Domain, Duration, ExternallyTagged, Field, Form, Host, HttpPath, Id, Key, Kind, Lifetime, Name, Object, Owner, Part, ProcessReference, Refusal, Restart, Row, Subject, Tagged, Thing, Word,
    ZoneId, grouped, repeated,
};

use crate::document::duplicates;
use crate::{App, Binary, Bucket, Capacity, Container, Daemon, Document, Member, Process, Program, Queue, Setting, Zone, offered, shared};

/// An environment of the backend, holding what its writer stated, each field left out at the default the resolver applies.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "environment", "module": "zirbana", "positional": ["id"] } }))]
pub struct Environment {
    /// Identity of this environment: `environment:` and the name its writer chose, which is never `local`.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Environment }>,
    /// Zone its routes answer under, where a route names no zone of its own (decision 627).
    pub zone: Option<Zone> = None,
    /// Prefix of each of its names, so it shares a zone and a list of routes with another environment (decision 625).
    #[schemars(with = "Option<String>")]
    pub label: Option<Name> = None,
    /// Machines this environment can place things on, each of which sits in this environment alone.
    #[serde_as(deserialize_as = "Vec<Object<Machine>>")]
    #[serde(default)]
    pub machines: Vec<Machine> = Vec::new(),
    /// Docker per machine, or one cluster across them: `'machine'` unless stated.
    #[serde_as(deserialize_as = "Option<Word<Scheduling>>")]
    pub scheduling: Option<Scheduling> = None,
    /// Each category, and each slot of the backend, whose form here differs from the backend's `forms` (decision 620).
    #[serde_as(deserialize_as = "Vec<Word<Form>>")]
    #[serde(default)]
    pub forms: Vec<Form> = Vec::new(),
    /// Each category served by a member other than its default.
    #[serde_as(deserialize_as = "Vec<Word<Member>>")]
    #[serde(default)]
    pub members: Vec<Member> = Vec::new(),
    /// Where every stateful part of this environment backs up.
    pub backup: Option<Bucket> = None,
    /// Instances that need their own values, where the requests of the apps derive the rest.
    #[serde_as(deserialize_as = "Vec<Object<Instance>>")]
    #[serde(default)]
    pub instances: Vec<Instance> = Vec::new(),
    /// Apps of the backend that run here: every app unless stated.
    #[schemars(with = "Option<Vec<Id<{ Kind::App }>>>", length(min = 1))]
    pub apps: Option<NEVec<Id<{ Kind::App }>>> = None,
    /// Where a process, a container, a daemon, or an instance runs, and how many copies (decision 623).
    #[serde_as(deserialize_as = "Vec<Object<Place>>")]
    #[serde(default)]
    pub place: Vec<Place> = Vec::new(),
    /// Host names and paths that reach a process or a container, beside the routes the resolver derives.
    #[serde_as(deserialize_as = "Vec<Object<Route>>")]
    #[serde(default)]
    pub routes: Vec<Route> = Vec::new(),
    /// Values of an app's settings here, one row per app.
    #[serde_as(deserialize_as = "Vec<Object<Set>>")]
    #[serde(default)]
    pub settings: Vec<Set> = Vec::new(),
    /// Containers of this environment.
    #[serde_as(deserialize_as = "Vec<Object<Container>>")]
    #[serde(default)]
    pub containers: Vec<Container> = Vec::new(),
    /// Programs a host's supervisor runs here.
    #[serde_as(deserialize_as = "Vec<Object<Daemon>>")]
    #[serde(default)]
    pub daemons: Vec<Daemon> = Vec::new(),
}

/// A machine of an environment, and what it runs on.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "machine", "module": "zirbana", "positional": ["id", "capacity"] } }))]
pub struct Machine {
    /// Identity of this machine: `machine:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Machine }>,
    /// What it runs on.
    pub capacity: Capacity,
}

/// A machine a project owns, reached over SSH by a user who holds passwordless sudo there, its key held in the secret store by machine name.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Ssh {
    /// Its IP address or host name.
    #[schemars(with = "String")]
    pub host: Host,
    /// User it is reached as: `root` unless stated.
    pub user: Option<String> = None,
}

/// How an environment places what runs on its machines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Scheduling {
    /// Docker on each machine, each thing on one machine.
    Machine,
    /// One cluster across the machines, whose scheduler places what no row constrains.
    Cluster,
}

/// An instance a writer names, for a part that needs its own values.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "instance", "module": "zirbana", "positional": ["part", "id"] } }))]
pub struct Instance {
    /// Part it runs, by the word of its request's builder.
    #[serde_as(deserialize_as = "Word<Part>")]
    #[schemars(extend("x-zirbana" = { "uncalled": "Request" }))]
    pub part: Part,
    /// Identity of this instance: `instance:` and the name its writer chose, its part no part of it.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Instance }>,
    /// Major version it holds or raises, the one place a writer names a version, which a hosted form serves where its vendor serves it (decision 638).
    pub major: Option<NonZero<u16>> = None,
    /// Apps and named requests whose shares sit on it, where a second instance of one member takes them from the first: every app unless stated.
    #[schemars(with = "Option<Vec<Serve>>", length(min = 1))]
    pub serves: Option<NEVec<Serve>> = None,
    /// Method of the move a change of its machine or form takes, where its writer states one in place of the method the plan derives (decision 624).
    #[serde_as(deserialize_as = "Option<Word<Move>>")]
    #[serde(default)]
    pub r#move: Option<Move> = None,
}

/// How a stateful instance moves to another machine or form, from the closed set a writer states one from (decision 624).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Move {
    /// A physical standby of the source, promoted.
    Physical,
    /// Logical replication from the source.
    Logical,
    /// A copy of the source taken while its writes are fenced.
    Copy,
    /// The target vendor's import, which carries what its vendor carries and states each kind of record it loses.
    Import,
}

/// What an instance serves: an app by its identity, or a named request as `needs` prints it.
///
/// Its schema sits inline in `serves`, so that a builder takes an app where its identity is printed.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, JsonSchema)]
#[schemars(inline)]
pub enum Serve {
    /// A queue the backend owns, by its name.
    #[schemars(rename = "queue")]
    Shared(#[schemars(with = "Queue")] Name),
    /// An app, by its identity.
    #[schemars(untagged)]
    App(Id<{ Kind::App }>),
}

impl<'de> Tagged<'de> for Serve {
    const EXPECTED: &'static str = "an app's identity, or one key `queue` holding its name";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Id::deserialize(word.into_deserializer()).map(Self::App)
    }

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match &map.next_key::<String>()? {
            Some("queue") => match map.next_value_seed(Object::<Queue>(PhantomData))? {
                Queue { name: Some(name), retention: _, database: _ } => Ok(Self::Shared(name)),
                Queue { name: None, retention: _, database: _ } => Err(A::Error::missing_field("name")),
            },
            Some(tag) => Err(A::Error::unknown_variant(tag, &["queue"])),
            None => Err(A::Error::invalid_length(0, &Self::EXPECTED)),
        }
    }
}

/// What an instance serves decodes by its forms in each item of `serves`.
impl<'de> Deserialize<'de> for Serve {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        ExternallyTagged::<Self>::deserialize_as(deserializer)
    }
}

/// Where a thing of an environment runs, and how many copies run (decision 623).
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "place", "module": "zirbana", "positional": ["thing"] } }))]
pub struct Place {
    /// What it places: a process of an app, a container, a daemon, an instance, or a part's builder passed uncalled for its derived instance.
    #[serde_as(deserialize_as = "ExternallyTagged<Thing>")]
    pub thing: Thing,
    /// Where it runs, a hard constraint: a machine of its environment, a list of them, or a vendor's form of the thing's category, every machine
    /// of its environment unless stated.
    #[serde_as(deserialize_as = "Option<ExternallyTagged<On>>")]
    #[serde(default)]
    pub on: Option<On> = None,
    /// How many copies run in all, a stateful instance's primary and its standbys: one on each machine `on` counts unless stated.
    pub replicas: Option<NonZero<u16>> = None,
}

/// Where a place row puts its thing: on machines of its environment, one or a list, or at a vendor's form.
///
/// Its schema sits inline in `on`, so that a builder takes a machine, a list of them, or a form where each is printed.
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

/// Where a place row puts its thing reads a machine's identity, a list of them, each refused at its own index, or a vendor's form.
impl<'de> Tagged<'de> for On {
    const EXPECTED: &'static str = "a machine's identity, a list of at least one, or a vendor's form";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        match word.split_once(':') {
            Some(_) => Id::deserialize(word.into_deserializer()).map(|machine| Self::Machines(NEVec::new(machine))),
            None => Form::deserialize(word.into_deserializer()).map(Self::Form),
        }
    }

    fn entries<A>(_: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Err(A::Error::invalid_type(Unexpected::Map, &Self::EXPECTED))
    }

    fn items<A>(mut seq: A) -> Result<Self, A::Error>
    where A: SeqAccess<'de> {
        let machines = iter::from_fn(|| seq.next_element().transpose()).try_collect::<Vec<_>>()?;
        NEVec::try_from_vec(machines).map(Self::Machines).ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))
    }
}

/// A host name and path under its environment's zone, or a zone of its own, that reach a process, a container, or the directory.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "route", "module": "zirbana", "positional": ["target"] } }))]
pub struct Route {
    /// What it reaches, at that thing's `port`.
    #[serde_as(deserialize_as = "ExternallyTagged<Target>")]
    pub target: Target,
    /// Labels under the zone it answers: the zone's apex unless stated, and the directory's `auth`.
    #[schemars(with = "Option<String>")]
    pub subdomain: Option<Domain> = None,
    /// Path from `/` it answers under: every path unless stated.
    #[schemars(with = "Option<String>")]
    pub path: Option<HttpPath> = None,
    /// How long the reverse proxy waits for an answer: its member's own unless stated.
    pub timeout: Option<Duration> = None,
    /// Zone it answers under, where it is another than its environment's.
    pub zone: Option<Zone> = None,
}

/// What a route reaches: a process of an app, a container of its environment, or the environment's directory.
///
/// Its schema sits inline in `target`, so that a builder takes a process row, a container, or `identity` uncalled where each is printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Process(ProcessReference),
    Container(Id<{ Kind::Container }>),
    /// The directory, whose host users see and its passkeys bind to (decision 625).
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

/// Values of one app's settings in an environment.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "set", "module": "zirbana", "positional": ["app", "values"] } }))]
pub struct Set {
    /// The app whose settings it sets.
    pub app: Id<{ Kind::App }>,
    /// Text of each plain setting it sets, by the setting's key.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[schemars(with = "BTreeMap<String, String>")]
    pub values: BTreeMap<Key, String>,
}

/// The name a route of `environment` answers: its zone and its labels under that zone, with the environment's `label` before them (decision 625).
///
/// It is `<label>` at the apex, `<label>-<subdomain>` under it, and `auth-<label>` for the directory's host where the route states none, and none
/// where neither the route nor its environment names a zone.
///
/// # Errors
/// A name the label makes that is no domain, its first label past 63 characters.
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

/// The category of the instance a part's word names (decision 623).
#[must_use]
pub const fn category(part: Part) -> Category {
    match part {
        Part::Postgres => Category::RelationalDatabase,
        Part::Bucket => Category::ObjectStorage,
        Part::Cache => Category::Cache,
        Part::Kv => Category::KeyValue,
        Part::Stream => Category::Stream,
        Part::Identity => Category::Identity,
    }
}

/// Each rule across the containers and daemons of one environment, `local` or a named one, that they break: an identity declared twice, an
/// ephemeral container that restarts, a bare program other than the name of the file its `binary` uploads (decision 383), a daemon after one the
/// environment does not declare, and a daemon after itself through `after`. A user under user scope is the resolver's to refuse, since its refusal
/// names the supervisor.
pub(crate) fn kept<'environment>(within: &Subject, containers: &'environment [Container], daemons: &'environment [Daemon]) -> impl Iterator<Item = Refusal> + use<'environment> {
    let repeats = duplicates(containers.iter().map(|container| &container.id), within.clone()).chain(duplicates(daemons.iter().map(|daemon| &daemon.id), within.clone()));
    let ephemeral = containers.iter().filter(|container| container.lifetime == Lifetime::Ephemeral);
    let restarts = ephemeral.filter_map(|container| container.keep.restart.filter(|restart| *restart != Restart::Never).map(|restart| (&container.id, restart)));
    let restarts = restarts.map(|(id, restart)| Refusal::Unhonored { subject: Subject::from(id), field: Field::Restart(restart), by: By::Ephemeral });
    let renamed = daemons.iter().filter_map(|daemon| match (&daemon.binary, &daemon.command.program) {
        (Binary::File(file), Program::Bare(program)) if Path::new(file).file_name().is_none_or(|name| name != program.as_str()) =>
            Some(Refusal::Unhonored { subject: Subject::from(&daemon.id), field: Field::Program(program.clone()), by: By::Upload }),
        (Binary::File(_) | Binary::Present, Program::Bare(_) | Program::Absolute(_)) => None,
    });
    let after = grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| (&daemon.id, &daemon.after)));
    // Every daemon one starts after, directly or through others, grown until a step adds none.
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
    let ordering = undeclared.chain(after.keys().filter(|daemon| reached(**daemon).is_some_and(|reached| reached.contains(**daemon))).map(|daemon| Refusal::Cycle { daemon: (*daemon).clone() }));
    let ordering = ordering.collect::<Vec<_>>();
    repeats.chain(ordering).chain(restarts).chain(renamed)
}

/// Each rule across the environments, and the apps they name, that a document breaks: an environment or a machine declared twice in the backend,
/// one name of a zone routed from two environments, and each rule of each environment (decisions 141 to 161, 623, 625, and 627).
pub(crate) fn broken<'document>(document: &'document Document) -> impl Iterator<Item = Refusal> + 'document {
    let Document { schema: _, backend: _, network: _, forms: _, local: _, apps, environments } = document;
    // The app a row of an environment names, or its refusal by that row: an app the backend does not declare, or one its `apps` leaves out.
    let found = move |environment: &Environment, subject: &Subject, app: &Id<{ Kind::App }>| -> Result<&App, Refusal> {
        let declared =
            apps.iter().find(|declared| declared.id == *app).ok_or_else(|| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(app), within: Box::new(Subject::Backend) })?;
        let runs = environment.apps.as_ref().is_none_or(|runs| runs.contains(app));
        runs.then_some(declared).ok_or_else(|| Refusal::Unresolved { subject: subject.clone(), names: Subject::from(app), within: Box::new(Subject::from(&environment.id)) })
    };
    // The process a row names, or its refusal by that row: its app's, or one its app does not declare, the implied `web` of an app of no processes
    // among them (decision 372).
    let process_of = move |environment: &Environment, subject: Subject, reference: &ProcessReference| -> Result<&Process, Refusal> {
        let app = found(environment, &subject, &reference.app)?;
        app.processes.get(&reference.process).ok_or_else(|| Refusal::Unresolved { subject, names: Subject::Process(reference.clone()), within: Box::new(Subject::from(&app.id)) })
    };
    let requested = move |name: &Name| apps.iter().flat_map(|app| app.needs.values()).any(|request| shared(request) == Some(name));
    // Each route of an environment with the name it answers, none where no zone holds it, beside the refusal of each name its label makes no domain.
    let naming = |environment: &'document Environment| {
        environment.routes.iter().fold((Vec::new(), Vec::new()), |(mut named, mut refused), route| {
            match answered(environment, route) {
                Ok(name) => named.push((route, name)),
                Err(refusal) => refused.push(refusal),
            }
            (named, refused)
        })
    };
    // Each rule of one environment past its containers and daemons: an instance declared twice, an app the backend does not declare or `apps`
    // leaves out, once however often `apps` lists it, a named queue no app requests, a place row naming what its environment lacks, a machine
    // outside `machines`, or a form of another category than its thing's, a thing placed by two rows, a set row's key its app does not set or holds
    // as a secret, a second set row of one app, routes under no zone, and a route whose target its environment lacks or states no `port`, whose
    // name its label makes no domain, or whose name and path another route states (decisions 143, 152, 160, 161, 196, 623, 625, and 627).
    let each = move |environment: &'document Environment| -> Vec<Refusal> {
        let within = Subject::from(&environment.id);
        let named = environment.apps.iter().flatten().collect::<BTreeSet<_>>().into_iter().filter_map(|app| found(environment, &within, app).err());
        let serving = environment.instances.iter().flat_map(|instance| {
            instance.serves.iter().flatten().collect::<BTreeSet<_>>().into_iter().filter_map(move |serve| match serve {
                Serve::App(app) => found(environment, &Subject::from(&instance.id), app).err(),
                Serve::Shared(name) => (!requested(name)).then(|| Refusal::Unresolved {
                    subject: Subject::from(&instance.id),
                    names: Subject::Owner(Owner::Backend { name: name.clone() }),
                    within: Box::new(Subject::Backend),
                }),
            })
        });
        let placing = environment.place.iter().flat_map(|Place { thing, on, replicas: _ }| {
            let row = Subject::from(Row::Place { thing: thing.clone() });
            let lacked = |names: Subject| Refusal::Unresolved { subject: row.clone(), names, within: Box::new(within.clone()) };
            // The thing a row names, or its refusal, and the category of the instance it places, none for a thing no form serves.
            let (missing, of) = match thing {
                Thing::Process(reference) => (process_of(environment, row.clone(), reference).err(), None),
                Thing::Container(id) => ((!environment.containers.iter().any(|container| container.id == *id)).then(|| lacked(Subject::from(id))), None),
                Thing::Daemon(id) => ((!environment.daemons.iter().any(|daemon| daemon.id == *id)).then(|| lacked(Subject::from(id))), None),
                Thing::Instance(id) => match environment.instances.iter().find(|instance| instance.id == *id) {
                    Some(instance) => (None, Some(category(instance.part))),
                    None => (Some(lacked(Subject::from(id))), None),
                },
                Thing::Part(part) => (None, Some(category(*part))),
            };
            let placed = match on {
                Some(On::Machines(machines)) => {
                    let outside = machines.iter().collect::<BTreeSet<_>>().into_iter().filter(|machine| !environment.machines.iter().any(|held| held.id == **machine));
                    outside.map(|machine| Refusal::Unresolved { subject: row.clone(), names: Subject::from(machine), within: Box::new(within.clone()) }).collect()
                }
                Some(On::Form(form)) if offered(*form).is_none() || offered(*form) != of => vec![Refusal::Unhonored { subject: row.clone(), field: Field::On, by: By::Form(*form) }],
                Some(On::Form(_)) | None => Vec::new(),
            };
            iter::chain(missing, placed)
        });
        let set = environment.settings.iter().flat_map(|Set { app, values }| {
            let subject = Subject::from(Row::Set { app: app.clone() });
            let declared = found(environment, &subject, app);
            let keys = declared.as_ref().ok().copied().into_iter().flat_map(|declared| values.keys().map(|key| (key, declared.settings.get(key))));
            let keys = keys.filter_map(move |(key, setting)| match setting {
                None => Some(Refusal::Unresolved { subject: subject.clone(), names: Subject::Owner(Owner::App { app: app.clone(), key: key.clone() }), within: Box::new(Subject::from(app)) }),
                Some(Setting::Secret) => Some(Refusal::Unhonored { subject: subject.clone(), field: Field::Value(key.clone()), by: By::Secret }),
                Some(Setting::Plain(_)) => None,
            });
            iter::chain(declared.err(), keys)
        });
        let (named_routes, unnamed) = naming(environment);
        let addressed = named_routes.into_iter().map(|(route, name)| (route, name.map(|(zone, subdomain)| Subject::from(Row::Route { zone, subdomain, path: route.path.clone() }))));
        let addressed = addressed.collect::<Vec<_>>();
        let zoneless = addressed.iter().any(|(_, address)| address.is_none()).then(|| Refusal::Unhonored { subject: within.clone(), field: Field::Routes, by: By::NoZone });
        let routes = addressed.iter().filter_map(|(route, address)| Some((*route, address.clone()?))).flat_map(|(route, address)| {
            let ported = match &route.target {
                Target::Process(reference) => process_of(environment, address.clone(), reference).map(|process| process.port.map(|_| ())),
                Target::Container(id) => environment.containers.iter().find(|container| container.id == *id).map(|container| container.port.map(|_| ())).ok_or_else(|| Refusal::Unresolved {
                    subject: address.clone(),
                    names: Subject::from(id),
                    within: Box::new(within.clone()),
                }),
                Target::Identity => Ok(Some(())),
            };
            ported.map_or_else(|refused| vec![refused], |port| port.is_none().then_some(Refusal::Unhonored { subject: address, field: Field::Target, by: By::Port }).into_iter().collect())
        });
        let twice = duplicates(environment.instances.iter().map(|instance| &instance.id), within.clone())
            .chain(duplicates(environment.place.iter().map(|row| Subject::from(Row::Place { thing: row.thing.clone() })), within.clone()))
            .chain(duplicates(environment.settings.iter().map(|row| Subject::from(Row::Set { app: row.app.clone() })), within.clone()))
            .chain(duplicates(addressed.iter().filter_map(|(_, address)| address.clone()), within.clone()));
        let rules = named.chain(serving).chain(placing).chain(set).chain(zoneless).chain(unnamed).chain(routes).chain(twice);
        iter::chain(kept(&within, &environment.containers, &environment.daemons), rules).collect()
    };
    // Each name of a zone by the environments that route it, one DNS record however many paths each states.
    let records = environments.iter().flat_map(|environment| {
        // A name its label makes no domain is its environment's refusal, which its own rules report.
        let names = naming(environment).0.into_iter().filter_map(|(_, name)| name).collect::<BTreeSet<_>>();
        names.into_iter().map(|(zone, subdomain)| (Subject::from(Row::Route { zone, subdomain, path: None }), Subject::from(&environment.id)))
    });
    let records = repeated(records).into_iter().map(|(subject, by)| Refusal::Duplicate { subject, by });
    let named = duplicates(environments.iter().map(|environment| &environment.id), Subject::Backend);
    let machines = duplicates(environments.iter().flat_map(|environment| environment.machines.iter().map(|machine| &machine.id)), Subject::Backend);
    named.chain(machines).chain(records).chain(environments.iter().flat_map(each))
}
