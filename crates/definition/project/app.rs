#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a record that takes no option")]

use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Component, PathBuf};

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_untagged::UntaggedEnumVisitor;

use crate::app::process::{IMPLIED, Process, Trigger};
use crate::app::source::{Base, SOURCE, SOURCE_DATE_EPOCH, Source};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, grouped, repeated};
use crate::names::{Key, Name, VariableName};
use crate::project::{Declaration, cycles};
use crate::reference::{Address, Id, Kind, ResourceOptions, Segment};
use crate::resource::connection::Connection;
use crate::resource::postgres::{self, Postgres, Structure};
use crate::resource::queue::{Queue, Receive, Role};
use crate::resource::stream::Stream;
use crate::resource::{Request, Sharing};
use crate::schema::{Annotation, builder, record};

// --- [MODULES] -------------------------------------------------------------------------

pub mod process;
pub mod source;

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Deployable application with a source, processes, resource requests, and settings.", transform = builder(&["id", "source"]))]
pub struct App {
    pub id: Id<{ Kind::App }>,
    #[schemars(description = "Application build input, static files, or prebuilt image.")]
    pub source: Source,
    #[schemars(description = "Resource and process requests keyed by the names the app uses to access them.")]
    pub resources: BTreeMap<Key, Request> = BTreeMap::new(),
    #[schemars(description = "Application settings keyed by name. Plain values can be overridden per environment.")]
    pub settings: BTreeMap<Key, Setting> = BTreeMap::new(),
    #[schemars(description = "Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.")]
    #[schemars(transform = Annotation::Children { kind: "process", implied: IMPLIED.0.as_ref() })]
    pub processes: BTreeMap<Name, Process> = BTreeMap::new(),
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl App {
    #[must_use]
    pub const fn new(id: Id<{ Kind::App }>, source: Source) -> Self { Self { id, source, .. } }

    #[must_use]
    pub fn process(&self, name: &Name) -> Option<&Process> { self.processes.get(name).or_else(|| (self.processes.is_empty() && *name == IMPLIED.0).then_some(&IMPLIED.1)) }

    #[must_use]
    pub const fn serving_port(&self, process: &Process) -> Option<NonZero<u16>> {
        match (process.run.is_task(), process.port) {
            (true, _) => None,
            (false, Some(port)) => Some(port),
            (false, None) => self.source.default_port(),
        }
    }

    pub fn publishing_database(&self, key: &Key) -> Result<Option<&Key>, Refusal> {
        let Some(request) = self.resources.get(key) else { return Ok(None) };
        let (selected, required) = match request {
            Request::Queue(Queue { database, .. }) | Request::Receive(Receive { database, .. }) => (database.as_ref(), true),
            Request::Stream(Stream { database, .. }) => (database.as_ref(), false),
            _ => return Ok(None),
        };
        let at = || self.request_site(key).keys(&[request.into(), "database"]);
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

    pub(crate) fn queues(&self) -> impl Iterator<Item = (&Key, Role, Address)> + Clone {
        self.resources.iter().filter_map(|(key, request)| Some((key, request.queue_role()?, request.address(&self.id, key))))
    }

    pub(crate) fn request_site(&self, key: &Key) -> Site { Site::from(&self.id).key("resources").key(key) }

    #[must_use]
    pub fn address(&self, key: &Key) -> Option<Address> { self.resources.get(key).map(|request| request.address(&self.id, key)) }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = Declaration<'_>> {
        let (address, root) = (Address::from(&self.id), Site::from(&self.id));
        let processes = self.processes.keys().map({
            let (address, at) = (address.clone(), root.key("processes"));
            move |name| Declaration::new(address.child(Segment::Process(name.clone())), at.key(name))
        });
        let requests = self.resources.iter().filter(|(_, request)| !matches!(request, Request::Process(_)));
        let requests = requests.map(|(key, request)| {
            let at = self.request_site(key).key(<&str>::from(request));
            let at = if matches!(request, Request::Receive(_)) { at.key("queue") } else { at };
            Declaration { options: request.options(), ..Declaration::new(request.address(&self.id, key), at) }
        });
        let settings = self.settings.keys().map(move |key| Declaration::new(address.child(Segment::Setting(key.clone())), root.key("settings").key(key)));
        processes.chain(requests).chain(settings)
    }

    pub(crate) fn unreadable(&self, value: &postgres::Setting) -> Option<&'static str> {
        const SAFE: u64 = (1 << 53) - 1;
        matches!(value, postgres::Setting::Integer(number) if self.source.is_javascript() && number.unsigned_abs() > SAFE)
            .then_some("a JavaScript app reads whole numbers from -9007199254740991 to 9007199254740991")
    }

    #[must_use]
    pub fn stated(&self) -> Self {
        let resources = self.resources.iter().map(|(key, request)| (key.clone(), request.clone().managed(ResourceOptions::default())));
        Self { resources: resources.collect(), options: ResourceOptions::default(), ..self.clone() }
    }

    pub fn names(&self) -> impl Iterator<Item = &Name> {
        let former = self.options.aliases.iter().filter_map(|former| if let [Segment::App(name)] = former.segments() { Some(name) } else { None });
        iter::chain([self.id.name()], former)
    }

    pub fn processes(&self) -> impl Iterator<Item = (&Name, &Process)> {
        let implied = self.processes.is_empty().then(|| (&IMPLIED.0, &IMPLIED.1));
        iter::chain(implied, &self.processes)
    }

    pub fn connections(&self) -> impl ExactSizeIterator<Item = (&Key, Connection<'_>)> { self.resources.iter().map(move |(key, request)| (key, Connection::new(key, request, &self.source))) }

    #[must_use]
    pub fn fixture(&self, postgres: &Postgres) -> Postgres { Postgres { structure: self.structure(postgres), queries: None, options: ResourceOptions { .. }, ..postgres.clone() } }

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
    #[schemars(description = "Value resolved from the environment's secret store.", transform = builder(&[]))]
    #[expect(clippy::empty_enum_variants_with_brackets, reason = "A unit variant serializes to the plain setting value \"secret\".")]
    Secret {},
    #[schemars(description = "Plain default value that an environment can override.")]
    #[serde(untagged)]
    Plain(postgres::Setting),
}

impl<'de> Deserialize<'de> for Setting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase", deny_unknown_fields)]
        #[expect(clippy::empty_enum_variants_with_brackets, reason = "Serde reads a unit variant from its word alone")]
        enum Reference {
            Secret {},
        }
        UntaggedEnumVisitor::new()
            .expecting("text, a whole number, a boolean, or a secret reference")
            .string(|text| Ok(Self::Plain(postgres::Setting::Text(text.to_owned()))))
            .i64(|number| Ok(Self::Plain(postgres::Setting::Integer(number))))
            .bool(|flag| Ok(Self::Plain(postgres::Setting::Boolean(flag))))
            .map(|reference| reference.deserialize().map(|Reference::Secret {}| Self::Secret {}))
            .deserialize(deserializer)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn declarations(apps: &[App]) -> impl Iterator<Item = (Site, &App)> + Clone { apps.iter().map(|app| (Site::from(&app.id), app)) }

pub(crate) fn check(apps: &[App]) -> Vec<Refusal> {
    let folders = declarations(apps).filter_map(|(root, app)| {
        let folder = app.source.base()?.folder().components().filter(|&part| part != Component::CurDir).collect::<PathBuf>();
        Some((folder, root.key("source")))
    });
    let folders = repeated(folders, |folder| format!("folder `{}` is the source of more than one app", folder.display()));
    let within = declarations(apps).flat_map(|(root, app)| {
        let setting = |key: &Key| root.key("settings").key(key);
        let yielded = app.connections().flat_map(|(key, connection)| connection.fields.into_iter().map(move |field| (field.variable, app.request_site(key))));
        let variables = repeated(yielded.chain(app.settings.keys().map(|key| (VariableName::from(key), setting(key)))), |name| format!("the variable `{name}` is given more than once"));
        let stated = || iter::chain(app.resources.keys().map(|key| (key, app.request_site(key))), app.settings.keys().map(|key| (key, setting(key))));
        let keys = repeated(stated().map(|(key, at)| (key.as_ref().replace('_', "").to_ascii_lowercase(), at)), |key| {
            format!("the key `{key}` names more than one resource or setting after case and underscore conversion")
        });
        let is_member = |key: &Key| match &app.source {
            Source::Base(Base::Dotnet(_)) => key.is_dotnet_member(),
            _ => app.source.is_javascript() && key.is_javascript_member(),
        };
        let members = stated().filter(|(key, _)| is_member(key)).map(|(key, at)| at.refuse(format!("the generated interface already has a member `{key}`")));
        let databases = app.resources.keys().filter_map(|key| app.publishing_database(key).err());
        let tasks = app.processes.iter().filter(|(_, process)| process.run.is_task()).flat_map(|(name, process)| {
            let at = root.key("processes").key(name);
            let unseeded = match &process.run {
                Trigger::Seed(database) if !matches!(app.resources.get(database), Some(Request::Postgres(_))) =>
                    Some(at.keys(&["run", "seed"]).refuse(format!("`{}` has no PostgreSQL request `{database}`", app.id))),
                Trigger::Continuous | Trigger::Release | Trigger::Seed(_) => None,
            };
            let port = process.port.map(|_| at.key("port").refuse("a task listens on no port"));
            let ready = process.keep.ready.as_ref().map(|_| at.keys(&["keep", "ready"]).refuse("a task is ready when it exits"));
            [unseeded, port, ready].into_iter().flatten()
        });
        let kept = app.processes.iter().filter(|(_, process)| !process.run.is_task()).filter_map(|(name, process)| {
            let reason = process.keep.ready.as_ref()?.unanswered(app.serving_port(process))?;
            Some(root.key("processes").key(name).keys(&["keep", "ready"]).refuse(format!("the process {reason}")))
        });
        let served = app.processes.iter().filter(|(_, process)| matches!(app.source, Source::Files(_)) && process.entry.is_some());
        let served = served.map(|(name, _)| root.key("processes").key(name).key("entry").refuse("a file server runs its own program"));
        let requests = app.resources.iter().filter_map(|(key, request)| match request {
            Request::Postgres(Postgres { queries: Some(_), .. }) if !matches!(&app.source, Source::Base(Base::Node(_) | Base::Python(_))) =>
                Some(app.request_site(key).keys(&["postgres", "queries"]).refuse("named SQL queries require a Node or Python application")),
            Request::Receive(Receive { queue: Queue { name: None, .. }, .. }) =>
                Some(app.request_site(key).keys(&["receive", "queue"]).refuse("a queue without a name belongs to the app that sends to it")),
            Request::Receive(Receive { queue: Queue { database: Some(_), .. }, .. }) =>
                Some(app.request_site(key).keys(&["receive", "queue", "database"]).refuse("state the receiving app's `database` beside `queue`")),
            _ => None,
        });
        let unpublished = app
            .settings
            .iter()
            .filter(|(_, value)| matches!((&app.source, value), (Source::Files(_), Setting::Secret {})))
            .map(|(key, _)| setting(key).refuse("a file server only publishes public settings"));
        let unsafe_numbers = app.settings.iter().filter_map(|(key, value)| if let Setting::Plain(value) = value { Some(setting(key).refuse(app.unreadable(value)?)) } else { None });
        let owned = app.source.base().into_iter().flat_map(|base| base.package().env.keys()).filter(|name| [SOURCE, SOURCE_DATE_EPOCH].contains(&name.as_ref()));
        let owned = owned.map(|name| root.key("source").refuse(format!("the engine sets `{name}` in every build")));
        variables.into_iter().chain(keys).chain(members).chain(owned).chain(databases).chain(tasks).chain(kept).chain(served).chain(requests).chain(unpublished).chain(unsafe_numbers).collect_vec()
    });
    within.chain(check_sharing(apps, &Subject::Backend)).chain(folders).collect()
}

pub(crate) fn check_processes<'document>(
    apps: &'document [App],
    environments: &'document [Environment],
    declared: &'document BTreeMap<&'document Id<{ Kind::App }>, Option<&'document App>>,
) -> impl Iterator<Item = Refusal> {
    let links = declarations(apps).flat_map(|(_, app)| {
        app.resources.iter().filter_map(move |(key, request)| match request {
            Request::Process(reference) => Some((app, app.request_site(key), reference)),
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
                    Some(process) if target.serving_port(process).is_none() => Some(format!("`{reference}` listens on no port")),
                    Some(_) => None,
                },
            };
            if let Some(reason) = missing {
                return iter::chain(denied, [refused(reason)]).collect();
            }
            let recursive = match (app.id == reference.app, app.processes().any(|(_, process)| process.run == Trigger::Release)) {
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
    let stated = apps
        .into_iter()
        .flat_map(|app| app.resources.iter().filter_map(move |(key, request)| Some((request.address(&app.id, key), [(request.sharing()?, request.queue_role(), app.request_site(key))]))));
    grouped::<_, _, Vec<_>>(stated)
        .into_iter()
        .flat_map(|(address, entries)| {
            let refuse = |mut sites: Vec<Site>, reason: String| sites.pop().map(|at| Refusal { related: sites.into(), ..at.refuse(reason) });
            let conflicting = entries
                .first()
                .filter(|(sharing, _, _)| entries.iter().any(|(held, _, _)| held != sharing))
                .and_then(|_| refuse(entries.iter().map(|(_, _, at)| at.clone()).collect(), format!("`{address}` states other options than another app's request of it")));
            let queue = entries.iter().find_map(|(sharing, _, at)| matches!(sharing, Sharing::Queue(..)).then_some(at));
            let receivers = entries.iter().filter(|(_, role, _)| *role == Some(Role::Receiver)).map(|(_, _, at)| at.clone()).collect_vec();
            let receiving = match (queue, receivers.as_slice()) {
                (Some(at), []) => Some(at.clone().refuse(format!("no app of {within} receives `{address}`"))),
                (Some(_), [_, _, ..]) => refuse(receivers, format!("`{address}` has more than one receiving app")),
                (None, _) | (Some(_), [_]) => None,
            };
            conflicting.into_iter().chain(receiving)
        })
        .collect()
}
