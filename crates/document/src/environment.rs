//! An environment of the backend: the machines it places things on, how it hosts and schedules, the instances, rows, containers, and daemons it
//! holds, and the rules across them, which `local` takes as the environment of this computer, one that holds no machine.

use core::iter;
use core::marker::PhantomData;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use nonempty_collections::{NEBTreeSet, NEVec};
use schemars::JsonSchema;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, Error as _, IntoDeserializer as _, MapAccess};
use serde::{Deserialize, Deserializer};
use serde_with::{DeserializeAs as _, MapPreventDuplicates, serde_as};
use zirbana_types::{
    By, Domain, ExternallyTagged, Field, Host, HttpPath, Id, Keep, Key, Kind, Lifetime, Name, Object, Owner, ProcessReference, Refusal, Restart, Row, Subject, Tagged, Word, ZoneId, grouped,
};

use crate::document::duplicates;
use crate::{App, Binary, Bucket, Capacity, Container, Daemon, Document, Form, Member, Process, Program, Queue, Request, Setting, Zone};

/// An environment of the backend, holding what its writer stated, each field left out at the default the resolver applies.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "environment", "module": "zirbana", "positional": ["id"] } }))]
pub struct Environment {
    /// Identity of this environment: `environment:` and the name its writer chose, which is never `local`.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Environment }>,
    /// Machines this environment can place things on, each of which sits in this environment alone.
    #[serde_as(deserialize_as = "Vec<Object<Machine>>")]
    #[serde(default)]
    pub machines: Vec<Machine> = Vec::new(),
    /// Machine everything lands on unless a field or a place row names another: its one machine unless stated.
    pub on: Option<Id<{ Kind::Machine }>> = None,
    /// Form every part takes unless `forms` names another: `'self'` unless stated.
    #[serde_as(deserialize_as = "Option<Word<Hosting>>")]
    pub hosting: Option<Hosting> = None,
    /// Docker per machine, or one cluster across them: `'machine'` unless stated.
    #[serde_as(deserialize_as = "Option<Word<Scheduling>>")]
    pub scheduling: Option<Scheduling> = None,
    /// Machines that run a cluster's control plane: its one machine unless stated.
    #[schemars(with = "Option<Vec<Id<{ Kind::Machine }>>>", length(min = 1))]
    pub servers: Option<NEVec<Id<{ Kind::Machine }>>> = None,
    /// Each category that takes a vendor's form, against `hosting`.
    #[serde_as(deserialize_as = "Vec<Word<Form>>")]
    #[serde(default)]
    pub forms: Vec<Form> = Vec::new(),
    /// Each category served by a member other than its default.
    #[serde_as(deserialize_as = "Vec<Word<Member>>")]
    #[serde(default)]
    pub members: Vec<Member> = Vec::new(),
    /// Where every stateful part of this environment backs up.
    pub backup: Option<Bucket> = None,
    /// Instances that need their own values or their own machine, where the requests of the apps derive the rest.
    #[serde_as(deserialize_as = "Vec<Object<Instance>>")]
    #[serde(default)]
    pub instances: Vec<Instance> = Vec::new(),
    /// Apps of the backend that run here: every app unless stated.
    #[schemars(with = "Option<Vec<Id<{ Kind::App }>>>", length(min = 1))]
    pub apps: Option<NEVec<Id<{ Kind::App }>>> = None,
    /// Each process that runs on a machine other than `on`.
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
    /// Containers of this environment, each on `on` unless it names its own.
    #[serde_as(deserialize_as = "Vec<Object<Container>>")]
    #[serde(default)]
    pub containers: Vec<Container> = Vec::new(),
    /// Programs a host's supervisor runs here, each on `on` unless it names its own.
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

/// Form every part of an environment takes unless `forms` names another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Hosting {
    /// Each part runs on this environment's machines.
    #[serde(rename = "self")]
    SelfHosted,
    /// Each category takes the one vendor of the backend that offers it.
    Vendor,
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

/// An instance a writer names, for a part that needs its own values or its own machine.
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
    /// Machine of its environment it runs on, where it runs on its environment's own otherwise.
    pub on: Option<Id<{ Kind::Machine }>> = None,
    /// Major version it holds or raises, the one place a writer names a version.
    pub major: Option<NonZero<u16>> = None,
    /// Apps and named requests whose shares sit on it, where a second instance of one member takes them from the first: every app unless stated.
    #[schemars(with = "Option<Vec<Serve>>", length(min = 1))]
    pub serves: Option<NEVec<Serve>> = None,
    /// How it is kept running: as a self-hosted part is unless stated, and refused as stated at a hosted or embedded form.
    #[serde_as(deserialize_as = "Option<Object<Keep>>")]
    #[serde(default)]
    pub keep: Option<Keep> = None,
}

/// Part an instance runs, which a queue is not, since its share sits on PostgreSQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    /// PostgreSQL.
    Postgres,
    /// Object storage.
    Bucket,
    /// A cache.
    Cache,
    /// A stream.
    Stream,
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
                Queue { name: Some(name), retention: _ } => Ok(Self::Shared(name)),
                Queue { name: None, retention: _ } => Err(A::Error::missing_field("name")),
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

/// A process placed on a machine other than its environment's `on`.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "place", "module": "zirbana", "positional": ["process", "machine"] } }))]
pub struct Place {
    /// The process, by its app and its name.
    #[serde_as(deserialize_as = "Object<ProcessReference>")]
    pub process: ProcessReference,
    /// Machine of its environment it runs on.
    pub machine: Id<{ Kind::Machine }>,
}

/// A host name and path under a zone of the account that reach a process or a container.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "route", "module": "zirbana", "positional": ["zone", "target"] } }))]
pub struct Route {
    /// Zone whose names it answers.
    pub zone: ZoneId,
    /// What it reaches, at that thing's `port`.
    #[serde_as(deserialize_as = "ExternallyTagged<Target>")]
    pub target: Target,
    /// Labels under the zone it answers: the zone's apex unless stated.
    #[schemars(with = "Option<String>")]
    pub subdomain: Option<Domain> = None,
    /// Path from `/` it answers under: every path unless stated.
    #[schemars(with = "Option<String>")]
    pub path: Option<HttpPath> = None,
}

/// What a route reaches: a process of an app, or a container of its environment.
///
/// Its schema sits inline in `target`, so that a builder takes a process row or a container where each is printed by reference.
#[derive(Debug, Clone, PartialEq, Eq, JsonSchema)]
#[schemars(inline, untagged)]
pub enum Target {
    Process(ProcessReference),
    Container(Id<{ Kind::Container }>),
}

impl<'de> Tagged<'de> for Target {
    const EXPECTED: &'static str = "a process, one object of `app` and `process`, or a container's identity";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Id::deserialize(word.into_deserializer()).map(Self::Container)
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

/// A route, as a refusal names it: by the address it answers.
impl From<&Route> for Subject {
    fn from(value: &Route) -> Self { Self::from(Row::Route { zone: value.zone.clone(), subdomain: value.subdomain.clone(), path: value.path.clone() }) }
}

/// What names a machine outside `machines` of its environment, `within`.
fn outside(within: &Subject, machines: &[Machine], (subject, on): (Subject, &Id<{ Kind::Machine }>)) -> Option<Refusal> {
    (!machines.iter().any(|machine| machine.id == *on)).then(|| Refusal::Unresolved { subject, names: Subject::from(on), within: Box::new(within.clone()) })
}

/// Each rule across the containers and daemons of one environment, `local` or a named one, that they break: an identity declared twice, an `on`
/// outside `machines`, an ephemeral container that restarts, a bare program other than the name of the file its `binary` uploads (decision 383), a
/// daemon after one the environment does not declare, and a daemon after itself through `after`. A user under user scope is the resolver's to refuse,
/// since its refusal names the supervisor.
pub(crate) fn kept<'environment>(
    within: Subject,
    machines: &'environment [Machine],
    containers: &'environment [Container],
    daemons: &'environment [Daemon],
) -> impl Iterator<Item = Refusal> + 'environment {
    let placed = iter::chain(containers.iter().map(|container| (Subject::from(&container.id), &container.on)), daemons.iter().map(|daemon| (Subject::from(&daemon.id), &daemon.on)));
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
    let unplaced = placed.filter_map(move |(subject, on)| outside(&within, machines, (subject, on.as_ref()?)));
    repeats.chain(ordering).chain(restarts).chain(renamed).chain(unplaced)
}

/// Each rule across the environments, and the apps and account they name, that a document breaks: an environment or a machine declared twice in the
/// backend, one zone and subdomain routed from two environments, and each rule of each environment (decisions 141 to 162).
pub(crate) fn broken(document: &Document) -> impl Iterator<Item = Refusal> + '_ {
    let Document { schema: _, backend: _, account, local: _, apps, environments } = document;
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
    let requested = move |name: &Name| apps.iter().flat_map(|app| app.needs.values()).any(|request| matches!(request, Request::Queue(Queue { name: Some(queue), retention: _ }) if queue == name));
    let zones = account.iter().flat_map(|account| account.zones.iter().map(|Zone::Cloudflare(zone)| &zone.id)).collect::<BTreeSet<_>>();
    // Each rule of one environment past its containers and daemons: a field naming a machine outside `machines`, once however many fields name it,
    // `servers` under a stated `'machine'`, an instance declared twice, an app the backend does not declare or `apps` leaves out, once however
    // often `apps` lists it, a named queue no app requests, a row's process its app does not declare, a set row's key its app does not set or holds
    // as a secret, a second set row of one app, and a route whose zone `account.zones` lacks, whose target its environment lacks or states no
    // `port`, or whose zone, subdomain, and path another route states (decisions 143, 147, 152, 158, 160, 161, and 196).
    let each = move |environment: &Environment| -> Vec<Refusal> {
        let within = Subject::from(&environment.id);
        let own = iter::chain(&environment.on, environment.servers.iter().flatten()).collect::<BTreeSet<_>>().into_iter().map(|on| (within.clone(), on));
        let instances = environment.instances.iter().filter_map(|instance| Some((Subject::from(&instance.id), instance.on.as_ref()?)));
        let unplaced = own.chain(instances).filter_map(|placed| outside(&within, &environment.machines, placed));
        let clustered = environment.scheduling == Some(Scheduling::Machine) && environment.servers.is_some();
        let unclustered = clustered.then(|| Refusal::Unhonored { subject: within.clone(), field: Field::Servers, by: By::Unclustered });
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
        let placing = environment.place.iter().flat_map(|Place { process, machine }| {
            let row = Subject::from(Row::Place { process: process.clone(), machine: machine.clone() });
            iter::chain(outside(&within, &environment.machines, (row.clone(), machine)), process_of(environment, row, process).err())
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
        let routes = environment.routes.iter().flat_map(|route| {
            let address = Subject::from(route);
            let unzoned = (!zones.contains(&route.zone)).then(|| Refusal::Unresolved { subject: address.clone(), names: Subject::Zone(route.zone.clone()), within: Box::new(Subject::Account) });
            let ported = match &route.target {
                Target::Process(reference) => process_of(environment, address.clone(), reference).map(|process| process.port),
                Target::Container(id) => environment.containers.iter().find(|container| container.id == *id).map(|container| container.port).ok_or_else(|| Refusal::Unresolved {
                    subject: address.clone(),
                    names: Subject::from(id),
                    within: Box::new(within.clone()),
                }),
            };
            iter::chain(unzoned, ported.map_or_else(Some, |port| port.is_none().then_some(Refusal::Unhonored { subject: address, field: Field::Target, by: By::Port })))
        });
        let twice = duplicates(environment.instances.iter().map(|instance| &instance.id), within.clone())
            .chain(duplicates(environment.settings.iter().map(|row| Subject::from(Row::Set { app: row.app.clone() })), within.clone()))
            .chain(duplicates(environment.routes.iter().map(Subject::from), within.clone()));
        let rules = unplaced.chain(unclustered).chain(named).chain(serving).chain(placing).chain(set).chain(routes).chain(twice);
        iter::chain(kept(within.clone(), &environment.machines, &environment.containers, &environment.daemons), rules).collect()
    };
    // Each zone and subdomain by the environments that route it, one DNS record however many paths each states.
    let records = environments.iter().flat_map(|environment| {
        environment.routes.iter().map(|route| (Subject::from(Row::Route { zone: route.zone.clone(), subdomain: route.subdomain.clone(), path: None }), [Subject::from(&environment.id)]))
    });
    let records = grouped::<_, _, BTreeSet<_>>(records).into_iter();
    let records = records.filter_map(|(subject, by)| NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1).map(|by| Refusal::Duplicate { subject, by }));
    let named = duplicates(environments.iter().map(|environment| &environment.id), Subject::Backend);
    let machines = duplicates(environments.iter().flat_map(|environment| environment.machines.iter().map(|machine| &machine.id)), Subject::Backend);
    named.chain(machines).chain(records).chain(environments.iter().flat_map(each))
}
