use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Component, PathBuf};

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NonEmptyIterator, nebts};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{MapPreventDuplicates, serde_as};

use crate::app::process::{HttpPath, IMPLIED, Once, Process};
use crate::app::source::{Base, SOURCE, SOURCE_DATE_EPOCH, Source};
use crate::decoding::Text;
use crate::environment::Environment;
use crate::errors::{By, Field, Refusal, Subject, grouped, repeated};
use crate::names::{Key, Name, VariableName};
use crate::project::{Index, Lookup, cycles, duplicates};
use crate::reference::{Id, Kind, Owner, ProcessReference};
use crate::resource::connection::Connection;
use crate::resource::postgres::{Postgres, Structure};
use crate::resource::queue::{Queue, Receive, Role};
use crate::resource::stream::Stream;
use crate::resource::{Request, Sharing};
use crate::schema::Annotation;

// --- [MODULES] -------------------------------------------------------------------------

pub mod process;
pub mod source;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "An app of a backend: its identity and source, the parts it needs, the settings it reads, and the processes it runs.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "app", module: "zirbana", positional: vec!["id", "source"] })]
pub struct App {
    #[schemars(description = "Identity of this app: `app:` and the name its writer chose.")]
    #[schemars(transform = Annotation::Identity)]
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
    #[schemars(transform = Annotation::Attach(&ProcessReference::schema_name()))]
    pub processes: BTreeMap<Name, Process> = BTreeMap::new(),
}

impl App {
    #[must_use]
    pub const fn new(id: Id<{ Kind::App }>, source: Source) -> Self { Self { id, source, .. } }

    #[must_use]
    pub fn process(&self, name: &Name) -> Option<&Process> { self.processes.get(name).or_else(|| (self.processes.is_empty() && *name == IMPLIED.0).then_some(&IMPLIED.1)) }

    #[must_use]
    pub const fn serving_port(&self, process: &Process) -> Option<NonZero<u16>> {
        match (process.once.is_task(), process.port) {
            (true, _) => None,
            (false, Some(port)) => Some(port),
            (false, None) => self.source.default_port(),
        }
    }

    pub fn queue_database(&self, need: &Key, within: &Subject) -> Result<Option<&Key>, Refusal> {
        let (field, selected) = match self.needs.get(need) {
            Some(Request::Queue(Queue::Private { database, .. }) | Request::Receive(Receive { database, .. })) => (Field::Database, database.as_ref()),
            Some(Request::Queue(Queue::Named { from, .. })) => (Field::From, from.as_ref()),
            _ => return Ok(None),
        };
        self.publishing_database(need, selected, Some((field, within)))
    }

    pub fn stream_database(&self, need: &Key) -> Result<Option<&Key>, Refusal> {
        match self.needs.get(need) {
            Some(Request::Stream(Stream { from, .. })) => self.publishing_database(need, from.as_ref(), None),
            _ => Ok(None),
        }
    }

    fn publishing_database<'app>(&'app self, need: &Key, selected: Option<&'app Key>, required: Option<(Field, &Subject)>) -> Result<Option<&'app Key>, Refusal> {
        let databases = || self.needs.iter().filter_map(|(key, request)| matches!(request, Request::Postgres(_)).then_some(key));
        match selected {
            Some(selected) if matches!(self.needs.get(selected), Some(Request::Postgres(_))) => Ok(Some(selected)),
            Some(selected) => Err(Refusal::Unresolved { subject: owner(self, need), names: owner(self, selected), within: Box::new(Subject::from(&self.id)) }),
            None => match (databases().at_most_one(), required) {
                (Ok(database), _) => Ok(database),
                (Err(_), Some((field, within))) => Err(Refusal::unhonored(owner(self, need), field, By::Databases, within)),
                (Err(_), None) => Ok(None),
            },
        }
    }

    pub fn processes(&self) -> impl Iterator<Item = (&Name, &Process)> {
        let implied = self.processes.is_empty().then(|| (&IMPLIED.0, &IMPLIED.1));
        iter::chain(implied, &self.processes)
    }

    pub fn connections(&self) -> impl ExactSizeIterator<Item = (&Key, Connection<'_>)> { self.needs.iter().map(move |(key, request)| (key, Connection::new(key, request, &self.source))) }

    #[must_use]
    pub fn structure(&self, postgres: &Postgres) -> Option<Structure> {
        let Structure { folder, allow } = postgres.structure.as_ref()?;
        let folder = self.source.folder().map_or_else(|| folder.clone(), |root| root.join(folder));
        Some(Structure { folder, allow: allow.clone() })
    }

    pub fn exposed_settings(&self) -> impl Iterator<Item = (&Key, &Setting)> { self.settings.iter().filter(|(_, setting)| !matches!((&self.source, setting), (Source::Files(_), Setting::Secret))) }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A setting an app reads: a plain value with its default, or a secret the secret store holds.")]
#[serde(rename_all = "lowercase")]
pub enum Setting {
    #[schemars(description = "A plain value, with its default.")]
    #[serde(rename = "setting")]
    #[schemars(transform = Annotation::Builder { name: "setting", module: "zirbana", positional: vec!["setting"] })]
    Plain(#[serde_as(deserialize_as = "Text")] String),
    #[schemars(description = "A value never written in code.")]
    #[schemars(transform = Annotation::Builder { name: "secret", module: "zirbana", positional: vec![] })]
    Secret,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let written = apps.iter().filter_map(|app| {
        let base = app.source.base()?;
        let folder = base.folder().components().filter(|&part| part != Component::CurDir).collect::<PathBuf>();
        Some((folder, Subject::from(&app.id)))
    });
    let folders = repeated(written).into_iter().map(|(place, by)| Refusal::Duplicate { subject: Subject::Folder(place), by });
    let within = apps.iter().flat_map(|app| {
        let yielded = app.connections().flat_map(|(key, connection)| connection.fields.into_iter().map(move |field| (field.variable, owner(app, key))));
        let yielded = yielded.chain(app.settings.keys().map(|key| (VariableName::from(key), owner(app, key))));
        let variables = repeated(yielded).into_iter().map(move |(name, by)| Refusal::Duplicate { subject: Subject::Variable { app: app.id.clone(), name: name.to_string() }, by });
        let both = app.needs.keys().filter(move |&key| app.settings.contains_key(key));
        let both = both.map(move |key| Refusal::Duplicate { subject: owner(app, key), by: NEBTreeSet::new(Subject::from(&app.id)) });
        let cased = repeated(app.needs.keys().chain(app.settings.keys()).map(|key| (key.as_ref().to_ascii_lowercase(), owner(app, key))));
        let keys = both.chain(cased.into_values().map(|by| Refusal::Duplicate { subject: by.nonempty_iter().min().clone(), by }));
        let homed = app.needs.keys().filter_map(|key| app.queue_database(key, &Subject::Backend).and_then(|_| app.stream_database(key)).err());
        let tasks = app.processes.iter().filter(|(_, process)| process.once.is_task()).flat_map(|(name, process)| {
            let subject = Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() });
            let unresolved = match &process.once {
                Once::Seed { database } if !matches!(app.needs.get(database), Some(Request::Postgres(_))) =>
                    Some(Refusal::Unresolved { subject: subject.clone(), names: owner(app, database), within: Box::new(Subject::from(&app.id)) }),
                Once::Continuous | Once::Release | Once::Seed { .. } => None,
            };
            let settings = [(Field::Port, process.port.is_some()), (Field::Ready, process.keep.ready.is_some())];
            settings.into_iter().filter(|(_, present)| *present).map(move |(field, _)| Refusal::unhonored(subject.clone(), field, By::Task, &Subject::Backend)).chain(unresolved)
        });
        let callbacks = app.needs.iter().filter_map(|(key, request)| match request {
            Request::Identity(identity) if identity.callback.as_ref().is_some_and(HttpPath::has_query) => Some(Refusal::unhonored(owner(app, key), Field::Callback, By::RouteQuery, &Subject::Backend)),
            _ => None,
        });
        variables.chain(keys).chain(check_build_variables(app)).chain(homed).chain(tasks).chain(callbacks)
    });
    duplicates(apps.iter().map(|app| &app.id), Subject::Backend).chain(within).chain(check_sharing(apps, &Subject::Backend)).chain(folders)
}

fn check_build_variables(app: &App) -> impl Iterator<Item = Refusal> {
    let env = app.source.base().map(Base::environment);
    let variable_named = move |name: &VariableName| Subject::Variable { app: app.id.clone(), name: name.to_string() };
    let argued = env.into_iter().flat_map(|stated| [SOURCE, SOURCE_DATE_EPOCH].into_iter().filter_map(move |name| stated.get_key_value(name)));
    let argued = argued.map(move |(name, setting)| (variable_named(name), nebts![Subject::Backend, owner(app, setting)]));
    let unbuilt = env.into_iter().flatten().filter_map(move |(name, setting)| match app.settings.get(setting) {
        None => Some(Refusal::Unresolved { subject: variable_named(name), names: owner(app, setting), within: Box::new(Subject::from(&app.id)) }),
        Some(Setting::Secret) => Some(Refusal::unhonored(variable_named(name), Field::Env(setting.clone()), By::Secret, &Subject::Backend)),
        Some(Setting::Plain(_)) => None,
    });
    argued.map(|(subject, by)| Refusal::Duplicate { subject, by }).chain(unbuilt)
}

pub(crate) fn check_processes<'document>(
    apps: &'document [App],
    environments: &'document [Environment],
    declared: &'document Index<'document, Id<{ Kind::App }>, App>,
) -> impl Iterator<Item = Refusal> {
    let links = apps.iter().flat_map(|app| {
        app.needs.iter().filter_map(move |(key, need)| match need {
            Request::Process(reference) => Some((app, key, reference)),
            _ => None,
        })
    });
    let cyclic = cycles(links.clone().filter_map(|(source, _, reference)| {
        let target = declared.get(&reference.app).unique()?;
        target.serving_port(target.process(&reference.process)?)?;
        (source.id != target.id && !matches!(source.source, Source::Files(_)) && declared.get(&source.id).unique().is_some()).then_some((&source.id, &target.id))
    }))
    .into_iter()
    .map(|app| Refusal::unhonored(Subject::from(app), Field::Needs, By::ProcessCycle, &Subject::Backend));
    links
        .flat_map(move |(app, key, reference)| {
            let subject = owner(app, key);
            let denied = matches!(app.source, Source::Files(_)).then(|| Refusal::unhonored(subject.clone(), Field::Target, By::PrivateEndpoint, &Subject::Backend));
            let recursive = match (app.id == reference.app, app.processes().any(|(_, process)| matches!(process.once, Once::Release))) {
                (true, true) => Some(By::ReleaseDependency),
                (true, false) if app.processes().count() == 1 => Some(By::ProcessCycle),
                _ => None,
            }
            .map(|by| Refusal::unhonored(subject.clone(), Field::Target, by, &Subject::Backend));
            let (exists, referenced) = match declared.get(&reference.app) {
                Lookup::Missing => (false, Some(Refusal::Unresolved { subject: subject.clone(), names: Subject::from(&reference.app), within: Box::new(Subject::Backend) })),
                Lookup::Ambiguous => (false, None),
                Lookup::Found(target) => match target.process(&reference.process) {
                    None => (false, Some(Refusal::Unresolved { subject: subject.clone(), names: Subject::Process(reference.clone()), within: Box::new(Subject::from(&target.id)) })),
                    Some(process) if target.serving_port(process).is_none() => (false, Some(Refusal::unhonored(subject.clone(), Field::Target, By::NonServing(reference.clone()), &Subject::Backend))),
                    Some(_) => (true, None),
                },
            };
            let isolated = environments
                .iter()
                .filter(move |scope| exists && scope.apps.as_ref().is_some_and(|active| active.contains(&app.id) && !active.contains(&reference.app)))
                .map(move |scope| Refusal::Unresolved { subject: subject.clone(), names: Subject::Process(reference.clone()), within: Box::new(Subject::from(&scope.id)) });
            iter::chain(denied, referenced).chain(recursive.filter(|_| exists)).chain(isolated)
        })
        .chain(cyclic)
}

#[must_use]
pub fn check_sharing<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject) -> Vec<Refusal> {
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
            let receivers = entries.iter().filter(|(_, role, _)| *role == Some(Role::Receiver)).map(|(_, _, owner)| owner.clone()).collect();
            let receivers = NEBTreeSet::try_from_set(receivers);
            let received = match (queued, receivers) {
                (true, None) => Some(Refusal::unhonored(backend(), Field::Name, By::Unreceived, within)),
                (true, Some(by)) if by.len().get() > 1 && differed.as_ref() != Some(&by) => Some(Refusal::Duplicate { subject: backend(), by }),
                (true, Some(_)) | (false, _) => None,
            };
            iter::chain(differed.map(|by| Refusal::Duplicate { subject: backend(), by }), received)
        })
        .collect()
}

pub(super) fn owner(app: &App, key: &Key) -> Subject { Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() }) }
