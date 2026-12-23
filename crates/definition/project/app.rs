use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Component, PathBuf};

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{MapPreventDuplicates, serde_as};

use crate::app::process::{HttpPath, IMPLIED, Once, Process};
use crate::app::source::{Files, SOURCE, SOURCE_DATE_EPOCH, Source};
use crate::decoding::Text;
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

    pub fn publishing_database(&self, key: &Key) -> Result<Option<&Key>, Refusal> {
        let Some(request) = self.needs.get(key) else { return Ok(None) };
        let (field, selected, required) = match request {
            Request::Queue(Queue::Private { database, .. }) | Request::Receive(Receive { database, .. }) => ("database", database.as_ref(), true),
            Request::Queue(Queue::Named { from, .. }) => ("from", from.as_ref(), true),
            Request::Stream(Stream { from, .. }) => ("from", from.as_ref(), false),
            _ => return Ok(None),
        };
        let at = || need(self, key).key(<&str>::from(RequestTag::from(request))).key(field);
        match selected {
            Some(selected) if matches!(self.needs.get(selected), Some(Request::Postgres(_))) => Ok(Some(selected)),
            Some(selected) => Err(at().refuse(format!("`{}` has no PostgreSQL request `{selected}`", self.id))),
            None => match self.needs.iter().filter(|(_, held)| matches!(held, Request::Postgres(_))).map(|(database, _)| database).at_most_one() {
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

pub(crate) fn check(apps: &[App]) -> Vec<Refusal> {
    let list = Site::from(Subject::Backend).key("apps");
    let folders = apps.iter().filter_map(|app| {
        let folder = app.source.base()?.folder().components().filter(|&part| part != Component::CurDir).collect::<PathBuf>();
        Some((folder, Site::from(&app.id).key("source")))
    });
    let folders = repeated(folders, |folder| format!("folder `{}` is the source of more than one app", folder.display()));
    let within = apps.iter().flat_map(|app| {
        let setting = |key: &Key| Site::from(&app.id).key("settings").key(key);
        let yielded = app.connections().flat_map(|(key, connection)| connection.fields.into_iter().map(move |field| (field.variable, need(app, key))));
        let variables = repeated(yielded.chain(app.settings.keys().map(|key| (VariableName::from(key), setting(key)))), |name| format!("the variable `{name}` is given more than once"));
        let keys = app.needs.keys().map(|key| (key.as_ref().to_ascii_lowercase(), need(app, key))).chain(app.settings.keys().map(|key| (key.as_ref().to_ascii_lowercase(), setting(key))));
        let keys = repeated(keys, |key| format!("the key `{key}` names more than one need or setting, upper and lower case alike"));
        let homed = app.needs.keys().filter_map(|key| app.publishing_database(key).err());
        let tasks = app.processes.iter().filter(|(_, process)| process.once.is_task()).flat_map(|(name, process)| {
            let at = Site::from(Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() }));
            let unseeded = match &process.once {
                Once::Seed { database } if !matches!(app.needs.get(database), Some(Request::Postgres(_))) =>
                    Some(at.keys(&["once", "seed", "database"]).refuse(format!("`{}` has no PostgreSQL request `{database}`", app.id))),
                Once::Continuous | Once::Release | Once::Seed { .. } => None,
            };
            let port = process.port.map(|_| at.key("port").refuse("a task listens on no port"));
            let ready = process.keep.ready.as_ref().map(|_| at.keys(&["keep", "ready"]).refuse("a task is ready when it exits"));
            [unseeded, port, ready].into_iter().flatten()
        });
        let callbacks = app.needs.iter().filter_map(|(key, request)| match request {
            Request::Identity(identity) if identity.callback.as_ref().is_some_and(HttpPath::has_query) =>
                Some(need(app, key).keys(&["identity", "callback"]).refuse("a callback path holds no query string")),
            _ => None,
        });
        variables.into_iter().chain(keys).chain(check_build_variables(app)).chain(homed).chain(tasks).chain(callbacks).collect_vec()
    });
    listed(&list, apps.iter().map(|app| &app.id)).into_iter().chain(within).chain(check_sharing(apps, &Subject::Backend)).chain(folders).collect()
}

fn check_build_variables(app: &App) -> impl Iterator<Item = Refusal> {
    let source = Site::from(&app.id).key("source");
    let stated = match &app.source {
        Source::Base(base) => Some((base, source)),
        Source::Files(Files { from: Some(base), .. }) => Some((base, source.keys(&["files", "from"]))),
        Source::Files(Files { from: None, .. }) | Source::Image(_) => None,
    };
    stated.into_iter().flat_map(move |(base, root)| {
        let env = root.key(<&str>::from(base)).key("env");
        base.environment().iter().flat_map(move |(name, setting)| {
            let owned = [SOURCE, SOURCE_DATE_EPOCH].contains(&name.as_ref()).then_some("the engine sets this variable in every build".to_owned());
            let unread = match app.settings.get(setting) {
                None => Some(format!("`{}` has no setting `{setting}`", app.id)),
                Some(Setting::Secret) => Some(format!("`{setting}` is a secret, never written into a build")),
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
    let links = apps.iter().flat_map(|app| {
        app.needs.iter().filter_map(move |(key, need)| match need {
            Request::Process(reference) => Some((app, key, reference)),
            _ => None,
        })
    });
    let looped = cycles(links.clone().filter_map(|(source, _, reference)| {
        let target = declared.get(&reference.app).copied().flatten()?;
        target.serving_port(target.process(&reference.process)?)?;
        (source.id != target.id && !matches!(source.source, Source::Files(_)) && declared.get(&source.id).is_some_and(Option::is_some)).then_some((&source.id, &target.id))
    }));
    let looped = looped.into_iter().map(|app| Site::from(app).key("needs").refuse("the app waits on itself through the processes it needs"));
    links
        .flat_map(move |(app, key, reference)| {
            let at = need(app, key);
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
pub fn check_sharing<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject) -> Vec<Refusal> {
    let stated = apps.into_iter().flat_map(|app| {
        app.needs.iter().filter_map(move |(key, request)| {
            let (name, sharing) = request.sharing()?;
            Some((name, [(sharing, request.queue_role(), need(app, key))]))
        })
    });
    grouped::<_, _, Vec<_>>(stated)
        .into_iter()
        .filter_map(|(name, entries)| {
            let (sharing, _, first) = entries.first()?;
            let receivers = entries.iter().filter(|(_, role, _)| *role == Some(Role::Receiver)).map(|(_, _, at)| at.clone()).collect_vec();
            let (mut related, reason) = match (entries.iter().any(|(held, _, _)| held != sharing), sharing, receivers.as_slice()) {
                (true, _, _) => (entries.iter().map(|(_, _, at)| at.clone()).collect(), format!("`{name}` states other options than another app's request of it")),
                (false, Sharing::Queue(_), []) => (vec![first.clone()], format!("no app of {within} receives the queue `{name}`")),
                (false, Sharing::Queue(_), [_, _, ..]) => (receivers, format!("the queue `{name}` has more than one receiving app")),
                (false, Sharing::Queue(_) | Sharing::Bucket(_), _) => return None,
            };
            Some(Refusal { at: related.pop()?, reason, related: related.into() })
        })
        .collect()
}

pub(crate) fn need(app: &App, key: &Key) -> Site { Site::from(Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })) }
