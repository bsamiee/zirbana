use core::iter;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Component, PathBuf};
use std::sync::LazyLock;

use heck::AsShoutySnakeCase;
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec, NonEmptyIterator, nebts};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error, MapAccess};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::{DeserializeAs, MapPreventDuplicates, serde_as};

use crate::definition::{duplicates, unhonored};
use crate::catalog::postgres::{Postgres, Structure};
use crate::service::{Sharing, database_reference};
use crate::wire::ExternallyTagged;
use crate::literal;
use crate::application::source::{Base, SOURCE, SOURCE_DATE_EPOCH, Source};
use crate::catalog::{ClientType, Member, Property, interface};
use crate::category::Category;
use crate::contract::Role;
use crate::environment::Environment;
use crate::error::{By, Field, Refusal, Subject, grouped, repeated};
use crate::identity::{Id, Kind, Owner, ProcessReference};
use crate::measure::Size;
use crate::names::{Key, Name, VariableName};
use crate::process::{Ready, Stop};
use crate::service::{Identity, Queue, QueueRole, Receive, Request};
use crate::wire::{Tagged, Text};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const ROOT_KEY: &str = "ZIRBANA_ROOT_KEY";
const APP_SECRET: &str = "ZIRBANA_APP_";
static IMPLIED: LazyLock<(Name, Process)> = LazyLock::new(|| (literal!(Name, "web"), Process { .. }));

// --- [MODELS] --------------------------------------------------------------------------

// --- [APP]

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "An app of a backend: its identity and source, the parts it needs, the settings it reads, and the processes it runs.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "app", module: "zirbana", positional: vec!["id", "source"] })]
pub struct App {
    #[schemars(description = "Identity of this app: `app:` and the name its writer chose.")]
    #[schemars(transform = Role::Identity)]
    pub id: Id<{ Kind::App }>,
    #[schemars(description = "What the engine builds this app's image from.")]
    pub source: Source,
    #[schemars(description = "Each share of a part this app requests, under the key its code reads it by.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub needs: BTreeMap<Key, Request> = BTreeMap::new(),
    #[schemars(description = "Each setting this app reads, under its key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub settings: BTreeMap<Key, Setting> = BTreeMap::new(),
    #[schemars(description = "Each process this app runs, by its name, each of which its builder returns with a reference that a place row and a \
        route print.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(transform = Role::Attach(&ProcessReference::schema_name()))]
    pub processes: BTreeMap<Name, Process> = BTreeMap::new(),
}

impl App {
    #[must_use]
    pub const fn new(id: Id<{ Kind::App }>, source: Source) -> Self { Self { id, source, .. } }

    #[must_use]
    pub fn process(&self, name: &Name) -> Option<&Process> {
        match self.processes.is_empty() {
            true => (*name == IMPLIED.0).then_some(&IMPLIED.1),
            false => self.processes.get(name),
        }
    }

    pub fn queue_database(&self, need: &Key, within: &Subject) -> Result<Option<&Key>, Refusal> {
        let (field, selected) = match self.needs.get(need) {
            Some(Request::Queue(Queue::Private { database, .. }) | Request::Receive(Receive { database, .. })) => (Field::Database, database.as_ref()),
            Some(Request::Queue(Queue::Named { from, .. })) => (Field::From, from.as_ref()),
            _ => return Ok(None),
        };
        let databases = self.needs.iter().filter_map(|(key, request)| matches!(request, Request::Postgres(_)).then_some(key));
        match selected {
            Some(selected) if matches!(self.needs.get(selected), Some(Request::Postgres(_))) => Ok(Some(selected)),
            Some(selected) => Err(Refusal::Unresolved { subject: owner(self, need), names: owner(self, selected), within: Box::new(Subject::from(&self.id)) }),
            None => databases.at_most_one().map_err(|_| unhonored(owner(self, need), field, By::Databases, within)),
        }
    }

    pub fn processes(&self) -> impl Iterator<Item = (&Name, &Process)> {
        let implied = self.processes.is_empty().then(|| (&IMPLIED.0, &IMPLIED.1));
        iter::chain(implied, &self.processes)
    }

    pub fn given(&self) -> impl Iterator<Item = (&Key, Need<'_>)> {
        let root = self.source.folder();
        self.needs.iter().map(move |(key, request)| {
            let (category, variable) = (Category::from(request), VariableName::from(key));
            let stated = interface(category);
            let client_type = match (request, &self.source) {
                (Request::Identity(Identity { callback: Some(_), native: _ }), Source::Files(_)) => Some(ClientType::PublicClient),
                (Request::Identity(Identity { callback: Some(_), native: _ }), Source::Base(_) | Source::Image(_)) => Some(ClientType::ConfidentialClient),
                _ => None,
            };
            let properties = iter::chain(stated.properties, client_type.map_or_default(ClientType::properties));
            let variables =
                properties.filter(|property| !matches!(self.source, Source::Files(_)) || !crate::catalog::secret(**property)).map(|property| (*property, named(format!("{variable}_{property}")))).collect();
            let request = match (request, &root) {
                (Request::Postgres(Postgres { extensions, settings, structure: Some(Structure { folder: written, allow }) }), Some(base)) => {
                    let structure = Structure { folder: base.join(written), allow: allow.clone() };
                    Cow::Owned(Request::Postgres(Postgres { extensions: extensions.clone(), settings: settings.clone(), structure: Some(structure) }))
                }
                _ => Cow::Borrowed(request),
            };
            (key, Need { category, member: stated.instance.map(|(_, member)| member), client_type, variable, variables, request })
        })
    }
}

// --- [NEEDS]

#[derive(Debug)]
pub struct Need<'app> {
    pub category: Category,
    pub member: Option<Member>,
    pub client_type: Option<ClientType>,
    pub variable: VariableName,
    pub variables: Vec<(Property, VariableName)>,
    pub request: Cow<'app, Request>,
}

// --- [SETTINGS]

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A setting an app reads: a plain value with its default, or a secret the secret store holds.")]
#[serde(rename_all = "lowercase")]
pub enum Setting {
    #[schemars(description = "A plain value, with its default.")]
    #[serde(rename = "setting")]
    #[schemars(transform = Role::Builder { name: "setting", module: "zirbana", positional: vec!["setting"] })]
    Plain(#[serde_as(deserialize_as = "Text")] String),
    #[schemars(description = "A value never written in code.")]
    #[schemars(transform = Role::Builder { name: "secret", module: "zirbana", positional: vec![] })]
    Secret,
}

// --- [PROCESSES]

#[serde_as]
#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A process of an app, as its writer departs from a run of its base's entry with no port, which restarts whenever it exits.")]
#[serde(default, deny_unknown_fields)]
pub struct Process {
    #[schemars(description = "Arguments it runs, the first a program or a file of app code inside the built app: its base's entry unless stated.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub entry: Option<NEVec<String>> = None,
    #[schemars(description = "Port it listens on, which a route reaches: none unless stated, so no route reaches it.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory one copy needs, and may hold: no limit unless stated.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "Processors one copy needs, and may use: no limit unless stated.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "GPUs one copy needs: none unless stated.")]
    pub gpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Run continuously, once per release, or once for the database named by an app-local PostgreSQL request.")]
    pub once: Once = Once::Continuous,
    #[schemars(description = "When a copy counts as ready, and how it stops: ready once started unless stated.")]
    pub keep: Steady = Steady { .. },
}

impl Process {
    #[must_use]
    pub const fn serving_port(&self) -> Option<NonZero<u16>> {
        match self.once {
            Once::Continuous => self.port,
            Once::Release | Once::Seed { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Once {
    #[default]
    Continuous,
    Release,
    Seed {
        database: Key,
    },
}

impl Once {
    #[must_use]
    pub const fn is_task(&self) -> bool { matches!(self, Self::Release | Self::Seed { .. }) }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "Seed")]
struct Seed<K = Key> {
    seed: SeedTarget<K>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "SeedTarget")]
struct SeedTarget<K = Key> {
    #[schemars(transform = database_reference())]
    database: K,
}

impl JsonSchema for Once {
    fn schema_name() -> Cow<'static, str> { Cow::Borrowed(stringify!(Once)) }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let seed = generator.subschema_for::<Seed<Key>>();
        json_schema!({ "oneOf": [{ "type": "boolean" }, seed] })
    }
}

impl<'de> Deserialize<'de> for Once {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { ExternallyTagged::<Self>::deserialize_as(deserializer) }
}

impl<'de> Tagged<'de> for Once {
    const EXPECTED: &'static str = "a boolean for continuous or release execution, or a seed naming its database";

    fn boolean<E: Error>(enabled: bool) -> Result<Self, E> {
        Ok(match enabled {
            true => Self::Release,
            false => Self::Continuous,
        })
    }

    fn entries<A: MapAccess<'de>>(map: A) -> Result<Self, A::Error> {
        let Seed { seed: SeedTarget { database } } = Seed::deserialize(MapAccessDeserializer::new(map))?;
        Ok(Self::Seed { database })
    }
}

impl Serialize for Once {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Continuous | Self::Release => serializer.serialize_bool(self.is_task()),
            Self::Seed { database } => Seed { seed: SeedTarget { database } }.serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "How an app process is kept, as its writer departs from no probe and a stop's own defaults.\n\nIt states when a copy \
    counts as ready and how it stops, since a process restarts whenever it exits under every scheduling.")]
#[serde(default, deny_unknown_fields)]
pub struct Steady {
    #[schemars(description = "When a started copy counts as ready, where none makes it ready once started.")]
    pub ready: Option<Ready> = None,
    #[schemars(description = "How it is stopped.")]
    pub stop: Stop = Stop { .. },
}

// --- [CODECS] --------------------------------------------------------------------------

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn app_secret(app: &Id<{ Kind::App }>, key: &Key) -> VariableName {
    let owner = AsShoutySnakeCase(app.name().as_ref());
    let setting = AsShoutySnakeCase(key.as_ref());
    named(format!("{APP_SECRET}{owner}__{setting}"))
}

#[must_use]
pub fn app_secret_input(name: &OsStr) -> bool { name.as_encoded_bytes().starts_with(APP_SECRET.as_bytes()) }

#[must_use]
pub fn machine_key(machine: &Id<{ Kind::Machine }>) -> VariableName {
    let name = AsShoutySnakeCase(machine.name().as_ref());
    named(format!("ZIRBANA_MACHINE_{name}_KEY"))
}

pub(crate) fn broken(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let written = apps.iter().filter_map(|app| {
        let base = app.source.base()?;
        let folder = base.folder().components().filter(|&part| part != Component::CurDir).collect::<PathBuf>();
        Some((folder, Subject::from(&app.id)))
    });
    let folders = repeated(written).into_iter().map(|(place, by)| Refusal::Duplicate { subject: Subject::Folder(place), by });
    let within = apps.iter().flat_map(|app| {
        let yielded = app.given().flat_map(|(key, need)| need.variables.into_iter().map(move |(_, name)| (name, owner(app, key))));
        let yielded = yielded.chain(app.settings.keys().map(|key| (VariableName::from(key), owner(app, key))));
        let variables = repeated(yielded).into_iter().map(move |(name, by)| Refusal::Duplicate { subject: Subject::Variable { app: app.id.clone(), name: name.to_string() }, by });
        let both = app.needs.keys().filter(move |&key| app.settings.contains_key(key));
        let both = both.map(move |key| Refusal::Duplicate { subject: owner(app, key), by: NEBTreeSet::new(Subject::from(&app.id)) });
        let cased = repeated(app.needs.keys().chain(app.settings.keys()).map(|key| (key.as_ref().to_ascii_lowercase(), owner(app, key))));
        let keys = both.chain(cased.into_values().map(|by| Refusal::Duplicate { subject: by.nonempty_iter().min().clone(), by }));
        let homed = app.needs.keys().filter_map(|key| app.queue_database(key, &Subject::Backend).err());
        let tasks = app.processes.iter().filter(|(_, process)| process.once.is_task()).flat_map(|(name, process)| {
            let subject = Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() });
            let unresolved = match &process.once {
                Once::Seed { database } if !matches!(app.needs.get(database), Some(Request::Postgres(_))) =>
                    Some(Refusal::Unresolved { subject: subject.clone(), names: owner(app, database), within: Box::new(Subject::from(&app.id)) }),
                Once::Continuous | Once::Release | Once::Seed { .. } => None,
            };
            let settings = [(Field::Port, process.port.is_some()), (Field::Ready, process.keep.ready.is_some())];
            settings.into_iter().filter(|(_, present)| *present).map(move |(field, _)| unhonored(subject.clone(), field, By::Task, &Subject::Backend)).chain(unresolved)
        });
        variables.chain(keys).chain(env(app)).chain(homed).chain(tasks)
    });
    duplicates(apps.iter().map(|app| &app.id), Subject::Backend).chain(within).chain(sharing_refusals(apps, &Subject::Backend)).chain(folders)
}

pub(crate) fn process_refusals<'document>(apps: &'document [App], environments: &'document [Environment]) -> impl Iterator<Item = Refusal> {
    let mut declared = BTreeMap::new();
    apps.iter().for_each(|app| {
        declared.entry(&app.id).and_modify(|existing| *existing = None).or_insert(Some(app));
    });
    let links = apps.iter().flat_map(|app| {
        app.needs.iter().filter_map(move |(key, need)| match need {
            Request::Process(reference) => Some((app, key, reference)),
            _ => None,
        })
    });
    links.flat_map(move |(app, key, reference)| {
        let subject = owner(app, key);
        let denied = matches!(app.source, Source::Files(_)).then(|| unhonored(subject.clone(), Field::Target, By::PrivateEndpoint, &Subject::Backend));
        let (exists, referenced) = match declared.get(&reference.app) {
            None => (false, Some(Refusal::Unresolved { subject: subject.clone(), names: Subject::from(&reference.app), within: Box::new(Subject::Backend) })),
            Some(None) => (false, None),
            Some(Some(target)) => match target.process(&reference.process) {
                None => (false, Some(Refusal::Unresolved { subject: subject.clone(), names: Subject::Process(reference.clone()), within: Box::new(Subject::from(&target.id)) })),
                Some(process) if process.serving_port().is_none() => (false, Some(unhonored(subject.clone(), Field::Target, By::NonServing(reference.clone()), &Subject::Backend))),
                Some(_) => (true, None),
            },
        };
        let isolated = environments
            .iter()
            .filter(move |scope| exists && scope.apps.as_ref().is_some_and(|active| active.contains(&app.id) && !active.contains(&reference.app)))
            .map(move |scope| Refusal::Unresolved { subject: subject.clone(), names: Subject::Process(reference.clone()), within: Box::new(Subject::from(&scope.id)) });
        iter::chain(denied, referenced).chain(isolated)
    })
}

#[must_use]
pub fn sharing_refusals<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject) -> Vec<Refusal> {
    let stated = apps.into_iter().flat_map(|app| {
        app.needs.iter().filter_map(move |(key, request)| {
            let (name, sharing) = request.sharing()?;
            Some((name, [(sharing, request.queue_role(), owner(app, key))]))
        })
    });
    grouped::<_, _, Vec<_>>(stated)
        .into_iter()
        .flat_map(|(name, entries)| {
            let backend = || Subject::Owner(Owner::Backend { name: name.clone() });
            let differing = entries.first().is_some_and(|(first, _, _)| entries.iter().any(|(held, _, _)| held != first));
            let differed = differing.then(|| entries.iter().map(|(_, _, owner)| owner.clone()).collect()).and_then(NEBTreeSet::try_from_set);
            let queued = entries.iter().any(|(sharing, _, _)| matches!(sharing, Sharing::Queue(_)));
            let receivers = entries.iter().filter(|(_, role, _)| *role == Some(QueueRole::Receiver)).map(|(_, _, owner)| owner.clone()).collect();
            let receivers = NEBTreeSet::try_from_set(receivers);
            let received = match (queued, receivers) {
                (true, None) => Some(unhonored(backend(), Field::Name, By::Unreceived, within)),
                (true, Some(by)) if by.len().get() > 1 => Some(Refusal::Duplicate { subject: backend(), by }),
                (true, Some(_)) | (false, _) => None,
            };
            iter::chain(differed.map(|by| Refusal::Duplicate { subject: backend(), by }), received)
        })
        .collect()
}

fn env(app: &App) -> impl Iterator<Item = Refusal> {
    let env = app.source.base().map(Base::environment);
    let variable_named = move |name: &VariableName| Subject::Variable { app: app.id.clone(), name: name.to_string() };
    let argued = env.into_iter().flat_map(|stated| [SOURCE, SOURCE_DATE_EPOCH].into_iter().filter_map(move |name| stated.get_key_value(name)));
    let argued = argued.map(move |(name, setting)| (variable_named(name), nebts![Subject::Backend, owner(app, setting)]));
    let unbuilt = env.into_iter().flatten().filter_map(move |(name, setting)| match app.settings.get(setting) {
        None => Some(Refusal::Unresolved { subject: variable_named(name), names: owner(app, setting), within: Box::new(Subject::from(&app.id)) }),
        Some(Setting::Secret) => Some(unhonored(variable_named(name), Field::Env(setting.clone()), By::Secret, &Subject::Backend)),
        Some(Setting::Plain(_)) => None,
    });
    argued.map(|(subject, by)| Refusal::Duplicate { subject, by }).chain(unbuilt)
}

fn owner(app: &App, key: &Key) -> Subject { Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() }) }

#[expect(clippy::expect_used, reason = "`ZIRBANA_` and a machine's name or a variable and a property in upper snake case is a variable name")]
fn named(text: String) -> VariableName { VariableName::try_new(text).expect("a variable name") }

pub mod source;
