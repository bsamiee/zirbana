use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Component, PathBuf};

use itertools::Itertools;
use schemars::JsonSchema;
use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeSeed, Error, IntoDeserializer, MapAccess};
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::{DeserializeAs, MapPreventDuplicates, serde_as};

use crate::app::process::{HttpPath, IMPLIED, Once, Process};
use crate::app::source::{Base, Files, SOURCE, SOURCE_DATE_EPOCH, Source};
use crate::decoding::{ExternallyTagged, Tagged, Text};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, grouped, listed, repeated};
use crate::names::{Key, Name, VariableName};
use crate::project::cycles;
use crate::reference::{Id, Kind, Owner, ProcessReference};
use crate::resource::connection::Connection;
use crate::resource::postgres::{Postgres, Structure};
use crate::resource::queue::{Queue, Receive, Role};
use crate::resource::stream::Stream;
use crate::resource::{Request, RequestTag, Sharing};
use crate::schema::Annotation;

// --- [MODULES] -------------------------------------------------------------------------

pub mod process;
pub mod source;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Deployable application with a source, processes, resource requests, and settings.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "app", module: "zirbana", positional: vec!["id", "source"] })]
pub struct App {
    #[schemars(description = "Unique app name within the backend. The serialized ID starts with `app:`.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::App }>,
    #[schemars(description = "Application build input, static files, or prebuilt image.")]
    pub source: Source,
    #[schemars(description = "Resource and process requests keyed by the names the app uses to access them.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub resources: BTreeMap<Key, Request> = BTreeMap::new(),
    #[schemars(description = "Application settings keyed by name. Plain values can be overridden per environment.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub settings: BTreeMap<Key, Setting> = BTreeMap::new(),
    #[schemars(description = "Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(transform = Annotation::Attach { reference: &ProcessReference::schema_name(), implied: IMPLIED.0.as_ref() })]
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

    pub fn publishing_database(&self, key: &Key) -> Result<Option<&Key>, Refusal> { self.publishing_database_at(key, || Site::from(owner(self, key))) }

    fn publishing_database_at(&self, key: &Key, request_at: impl FnOnce() -> Site) -> Result<Option<&Key>, Refusal> {
        let Some(request) = self.resources.get(key) else { return Ok(None) };
        let (field, selected, required) = match request {
            Request::Queue(Queue::Private { database, .. }) | Request::Receive(Receive { database, .. }) => ("database", database.as_ref(), true),
            Request::Queue(Queue::Named { from, .. }) => ("from", from.as_ref(), true),
            Request::Stream(Stream { from, .. }) => ("from", from.as_ref(), false),
            _ => return Ok(None),
        };
        let at = || request_at().key(<&str>::from(RequestTag::from(request))).key(field);
        match selected {
            Some(selected) if matches!(self.resources.get(selected), Some(Request::Postgres(_))) => Ok(Some(selected)),
            Some(selected) => Err(at().refuse(format!("`{}` has no PostgreSQL request `{selected}`", self.id))),
            None => match self.resources.iter().filter(|(_, held)| matches!(held, Request::Postgres(_))).map(|(database, _)| database).at_most_one() {
                Ok(database) => Ok(database),
                Err(_) if required => Err(at().refuse("must name one of the app's PostgreSQL requests")),
                Err(_) => Ok(None),
            },
        }
    }

    pub fn processes(&self) -> impl Iterator<Item = (&Name, &Process)> {
        let implied = self.processes.is_empty().then(|| (&IMPLIED.0, &IMPLIED.1));
        iter::chain(implied, &self.processes)
    }

    pub fn connections(&self) -> impl ExactSizeIterator<Item = (&Key, Connection<'_>)> { self.resources.iter().map(move |(key, request)| (key, Connection::new(key, request, &self.source))) }

    #[must_use]
    pub fn fixture(&self, postgres: &Postgres) -> Postgres { Postgres { structure: self.structure(postgres), queries: None, ..postgres.clone() } }

    #[must_use]
    pub fn structure(&self, postgres: &Postgres) -> Option<Structure> {
        let structure = postgres.structure.clone()?;
        Some(Structure { folder: self.source.folder().map_or_else(|| structure.folder.clone(), |root| root.join(&structure.folder)), ..structure })
    }

    pub fn exposed_settings(&self) -> impl Iterator<Item = (&Key, &Setting)> { self.settings.iter().filter(|(_, setting)| !matches!((&self.source, setting), (Source::Files(_), Setting::Secret {}))) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(description = "Application setting supplied as a plain value or retrieved from the secret store.")]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Setting {
    #[schemars(description = "Value resolved from the environment's secret store.")]
    #[schemars(transform = Annotation::Builder { name: "secret", module: "zirbana", positional: vec![] })]
    #[expect(clippy::empty_enum_variants_with_brackets, reason = "A unit variant serializes to the plain setting value \"secret\".")]
    Secret {},
    #[schemars(description = "Plain default value that an environment can override.")]
    #[serde(untagged)]
    Plain(String),
}

struct Secret;

struct NoFields;

impl<'de> DeserializeSeed<'de> for NoFields {
    type Value = !;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        Err(D::Error::unknown_field(&String::deserialize(deserializer)?, &[]))
    }
}

impl<'de> Tagged<'de> for Secret {
    const EXPECTED: &'static str = "an empty object for a secret reference";

    fn entries<A: MapAccess<'de>>(mut map: A) -> Result<Self, A::Error> {
        let None = map.next_key_seed(NoFields)?;
        Ok(Self)
    }
}

impl<'de> Deserialize<'de> for Setting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { ExternallyTagged::<Self>::deserialize_as(deserializer) }
}

impl<'de> Tagged<'de> for Setting {
    const EXPECTED: &'static str = "a plain string or a secret reference";

    fn word<E: Error>(word: &str) -> Result<Self, E> { Text::deserialize_as(word.into_deserializer()).map(Self::Plain) }

    fn entries<A: MapAccess<'de>>(map: A) -> Result<Self, A::Error> {
        #[serde_as]
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reference {
            #[serde_as(deserialize_as = "ExternallyTagged<Secret>")]
            secret: Secret,
        }
        Reference::deserialize(MapAccessDeserializer::new(map)).map(|Reference { secret: Secret }| Self::Secret {})
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn declarations(apps: &[App]) -> impl Iterator<Item = (Site, &App)> + Clone {
    let list = Site::from(Subject::Backend).key("apps");
    apps.iter().enumerate().map(move |(index, app)| (list.index(index).declaration(&app.id), app))
}

pub(crate) fn check(apps: &[App]) -> Vec<Refusal> {
    let declarations = declarations(apps);
    let folders = declarations.clone().filter_map(|(root, app)| {
        let folder = app.source.base()?.folder().components().filter(|&part| part != Component::CurDir).collect::<PathBuf>();
        Some((folder, root.key("source")))
    });
    let folders = repeated(folders, |folder| format!("folder `{}` is the source of more than one app", folder.display()));
    let within = declarations.clone().flat_map(|(root, app)| {
        let setting = |key: &Key| root.key("settings").key(key);
        let request_at = |key: &Key| resource(&root, app, key);
        let yielded = app.connections().flat_map(|(key, connection)| connection.fields.into_iter().map(move |field| (field.variable, request_at(key))));
        let variables = repeated(yielded.chain(app.settings.keys().map(|key| (VariableName::from(key), setting(key)))), |name| format!("the variable `{name}` is given more than once"));
        let spelling = |key: &Key| key.as_ref().replace('_', "").to_ascii_lowercase();
        let keys = app.resources.keys().map(|key| (spelling(key), request_at(key))).chain(app.settings.keys().map(|key| (spelling(key), setting(key))));
        let keys = repeated(keys, |key| format!("the key `{key}` names more than one resource or setting after case and underscore conversion"));
        let databases = app.resources.keys().filter_map(|key| app.publishing_database_at(key, || request_at(key)).err());
        let tasks = app.processes.iter().filter(|(_, process)| process.once.is_task()).flat_map(|(name, process)| {
            let at = root.key("processes").key(name).declaration(Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() }));
            let unseeded = match &process.once {
                Once::Seed { database } if !matches!(app.resources.get(database), Some(Request::Postgres(_))) =>
                    Some(at.keys(&["once", "seed", "database"]).refuse(format!("`{}` has no PostgreSQL request `{database}`", app.id))),
                Once::Continuous | Once::Release | Once::Seed { .. } => None,
            };
            let port = process.port.map(|_| at.key("port").refuse("a task listens on no port"));
            let ready = process.keep.ready.as_ref().map(|_| at.keys(&["keep", "ready"]).refuse("a task is ready when it exits"));
            [unseeded, port, ready].into_iter().flatten()
        });
        let requests = app.resources.iter().filter_map(|(key, request)| match request {
            Request::Postgres(Postgres { queries: Some(_), .. }) if !matches!(&app.source, Source::Base(Base::Node(_) | Base::Python(_))) =>
                Some(request_at(key).keys(&["postgres", "queries"]).refuse("named SQL queries require a Node or Python application")),
            Request::Identity(identity) if identity.callback.as_ref().is_some_and(HttpPath::has_query) =>
                Some(request_at(key).keys(&["identity", "callback"]).refuse("a callback path holds no query string")),
            _ => None,
        });
        let unpublished = app
            .settings
            .iter()
            .filter(|(_, value)| matches!((&app.source, value), (Source::Files(_), Setting::Secret {})))
            .map(|(key, _)| setting(key).refuse("a file server only publishes public settings"));
        variables.into_iter().chain(keys).chain(check_build_variables(&root, app)).chain(databases).chain(tasks).chain(requests).chain(unpublished).collect_vec()
    });
    listed(&Site::from(Subject::Backend).key("apps"), apps.iter().map(|app| &app.id)).into_iter().chain(within).chain(sharing(declarations, &Subject::Backend)).chain(folders).collect()
}

fn check_build_variables<'app>(root: &Site, app: &'app App) -> impl Iterator<Item = Refusal> + use<'app> {
    let source = root.key("source");
    let stated = match &app.source {
        Source::Base(base) => Some((base, source)),
        Source::Files(Files { from: Some(base), .. }) => Some((base, source.keys(&["files", "from"]))),
        Source::Files(Files { from: None, .. }) | Source::Image(_) => None,
    };
    stated.into_iter().flat_map(move |(base, source_at)| {
        let env = source_at.key(<&str>::from(base)).key("env");
        base.environment().iter().flat_map(move |(name, setting)| {
            let owned = [SOURCE, SOURCE_DATE_EPOCH].contains(&name.as_ref()).then_some("the engine sets this variable in every build".to_owned());
            let unread = match app.settings.get(setting) {
                None => Some(format!("`{}` has no setting `{setting}`", app.id)),
                Some(Setting::Secret {}) => Some(format!("`{setting}` is a secret, never written into a build")),
                Some(Setting::Plain(_)) => None,
            };
            let at = env.key(name);
            [owned, unread].into_iter().flatten().map(move |reason| at.clone().refuse(reason))
        })
    })
}

pub(crate) fn check_processes<'document>(
    apps: &'document [App],
    environments: &'document [Environment],
    declared: &'document BTreeMap<&'document Id<{ Kind::App }>, Option<&'document App>>,
) -> impl Iterator<Item = Refusal> {
    let links = declarations(apps).flat_map(|(root, app)| {
        app.resources.iter().filter_map(move |(key, request)| match request {
            Request::Process(reference) => Some((app, resource(&root, app, key), reference)),
            _ => None,
        })
    });
    let looped = cycles(links.clone().filter_map(|(source, _, reference)| {
        let target = declared.get(&reference.app).copied().flatten()?;
        target.serving_port(target.process(&reference.process)?)?;
        (source.id != target.id && !matches!(source.source, Source::Files(_)) && declared.get(&source.id).is_some_and(Option::is_some)).then_some((&source.id, &target.id))
    }));
    let looped = declarations(apps).filter(move |(_, app)| looped.contains(&app.id)).map(|(root, _)| root.key("resources").refuse("the app waits on itself through the processes it needs"));
    links
        .flat_map(move |(app, at, reference)| {
            let refused = |reason: String| at.clone().refuse(reason);
            let denied = matches!(app.source, Source::Files(_)).then(|| refused("static files run no process that could reach it".to_owned()));
            let missing = match declared.get(&reference.app) {
                None => Some(format!("`{}` is not declared", reference.app)),
                Some(None) => return denied.into_iter().collect_vec(),
                Some(Some(target)) => match target.process(&reference.process) {
                    None => Some(format!("`{}` has no process `{}`", target.id, reference.process)),
                    Some(process) if target.serving_port(process).is_none() => Some(format!("{reference} listens on no port")),
                    Some(_) => None,
                },
            };
            if let Some(reason) = missing {
                return iter::chain(denied, [refused(reason)]).collect();
            }
            let recursive = match (app.id == reference.app, app.processes().any(|(_, process)| matches!(process.once, Once::Release))) {
                (true, true) => Some("the app's release task runs before the process it needs"),
                (true, false) if app.processes().count() == 1 => Some("the process waits on itself"),
                _ => None,
            };
            let isolated = environments
                .iter()
                .filter(|scope| scope.apps.as_ref().is_some_and(|active| active.contains(&app.id) && !active.contains(&reference.app)))
                .map(|scope| refused(format!("`{}` runs `{}` without `{}`", scope.id, app.id, reference.app)));
            iter::chain(denied, recursive.map(|reason| refused(reason.to_owned()))).chain(isolated).collect()
        })
        .chain(looped)
}

#[must_use]
pub fn check_sharing<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject) -> Vec<Refusal> { sharing(apps.into_iter().map(|app| (Site::from(&app.id), app)), within) }

fn sharing<'app>(apps: impl IntoIterator<Item = (Site, &'app App)>, within: &Subject) -> Vec<Refusal> {
    let stated = apps.into_iter().flat_map(|(root, app)| {
        app.resources.iter().filter_map(move |(key, request)| {
            let (name, sharing) = request.sharing()?;
            Some((name, [(sharing, request.queue_role(), resource(&root, app, key))]))
        })
    });
    grouped::<_, _, Vec<_>>(stated)
        .into_iter()
        .flat_map(|(name, entries)| {
            let refuse = |mut sites: Vec<Site>, reason: String| sites.pop().map(|at| Refusal { related: sites.into(), ..at.refuse(reason) });
            let conflicting = entries
                .first()
                .filter(|(sharing, _, _)| entries.iter().any(|(held, _, _)| held != sharing))
                .and_then(|_| refuse(entries.iter().map(|(_, _, at)| at.clone()).collect(), format!("`{name}` states other options than another app's request of it")));
            let queue = entries.iter().find_map(|(sharing, _, at)| matches!(sharing, Sharing::Queue(_)).then_some(at));
            let receivers = entries.iter().filter(|(_, role, _)| *role == Some(Role::Receiver)).map(|(_, _, at)| at.clone()).collect_vec();
            let receiving = match (queue, receivers.as_slice()) {
                (Some(at), []) => Some(at.clone().refuse(format!("no app of {within} receives the queue `{name}`"))),
                (Some(_), [_, _, ..]) => refuse(receivers, format!("the queue `{name}` has more than one receiving app")),
                (None, _) | (Some(_), [_]) => None,
            };
            conflicting.into_iter().chain(receiving)
        })
        .collect()
}

pub(crate) fn resource(at: &Site, app: &App, key: &Key) -> Site { at.key("resources").key(key).declaration(owner(app, key)) }

fn owner(app: &App, key: &Key) -> Subject { Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() }) }
