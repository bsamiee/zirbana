use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, PathBuf};

use itertools::Itertools;
use schemars::JsonSchema;
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use serde_untagged::UntaggedEnumVisitor;

use crate::app::process::{IMPLIED, Process, Trigger};
use crate::app::source::{Base, Crate, Source};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, repeated};
use crate::hosting::{ResourceKind, ServiceKind};
use crate::names::{Key, Name, VariableName};
use crate::project::{Declaration, cycles};
use crate::reference::{Address, Id, Kind, ProcessReference, ResourceOptions, Segment};
use crate::resource::Request;
use crate::resource::connection::Connection;
use crate::resource::postgres::{self, Postgres, Structure};
use crate::resource::queue::{Queue, Receive, Role};
use crate::resource::stream::Stream;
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
    pub fn processes(&self) -> impl Iterator<Item = (&Name, &Process)> {
        let implied = self.processes.is_empty().then(|| (&IMPLIED.0, &IMPLIED.1));
        iter::chain(implied, &self.processes)
    }

    #[must_use]
    pub fn process(&self, name: &Name) -> Option<&Process> { self.processes().find_map(|(held, process)| (held == name).then_some(process)) }

    #[must_use]
    pub const fn serving_port(&self, process: &Process) -> Option<NonZero<u16>> {
        match (process.run.is_task(), process.port) {
            (true, _) => None,
            (false, Some(port)) => Some(port),
            (false, None) => self.source.default_port(),
        }
    }

    pub(crate) fn unserved(&self, name: &Name) -> Option<String> {
        match self.process(name).map(|process| self.serving_port(process)) {
            None => Some(format!("`{}` has no process `{name}`", self.id)),
            Some(None) => Some(format!("`{}/process:{name}` listens on no port", self.id)),
            Some(Some(_)) => None,
        }
    }

    fn databases(&self) -> impl Iterator<Item = &Key> { self.resources.iter().filter(|(_, request)| matches!(request, Request::Postgres(_))).map(|(key, _)| key) }

    fn unrequested(&self, database: &Key) -> Option<String> { self.databases().all(|held| held != database).then(|| format!("`{}` has no PostgreSQL request `{database}`", self.id)) }

    #[must_use]
    pub fn publishing_database(&self, key: &Key) -> Option<&Key> {
        match self.resources.get(key)? {
            Request::Queue(Queue { database, .. }) | Request::Receive(Receive { database, .. }) | Request::Stream(Stream { database, .. }) => match database {
                Some(stated) => self.databases().find(|&held| held == stated),
                None => self.databases().at_most_one().ok().flatten(),
            },
            _ => None,
        }
    }

    pub(crate) fn queues(&self) -> impl Iterator<Item = (&Key, Role, Address)> + Clone {
        self.resources.iter().filter_map(|(key, request)| Some((key, request.queue_role()?, request.address(&self.id, key))))
    }

    pub(crate) fn request_site(&self, key: &Key) -> Site { Site::from(&self.id).key("resources").key(key) }

    #[must_use]
    pub fn address(&self, key: &Key) -> Option<Address> { self.resources.get(key).map(|request| request.address(&self.id, key)) }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = Declaration<'_>> {
        let part = move |segment: Segment, list: &str, key: &str| Declaration::new(Address::from(&self.id).child(segment), Site::from(&self.id).keys(&[list, key]));
        let processes = self.processes.keys().map(move |name| part(Segment::Process(name.clone()), "processes", name.as_ref()));
        let settings = self.settings.keys().map(move |key| part(Segment::Setting(key.clone()), "settings", key.as_ref()));
        let requests = self.resources.iter().filter(|(_, request)| !matches!(request, Request::Process(_)));
        let requests = requests.map(|(key, request)| {
            let at = self.request_site(key).key(<&str>::from(request));
            let at = if matches!(request, Request::Receive(_)) { at.key("queue") } else { at };
            Declaration { options: request.options(), ..Declaration::new(request.address(&self.id, key), at) }
        });
        processes.chain(requests).chain(settings)
    }

    pub(crate) fn unreadable(&self, value: &postgres::Setting) -> Option<&'static str> {
        const SAFE: u64 = (1 << 53) - 1;
        matches!(value, postgres::Setting::Integer(number) if self.source.is_javascript() && number.unsigned_abs() > SAFE)
            .then_some("a JavaScript app reads whole numbers from -9007199254740991 to 9007199254740991. State another one as text")
    }

    #[must_use]
    pub fn stated(&self) -> Self {
        let app = self.clone();
        let resources = app.resources.into_iter().map(|(key, request)| (key, request.managed(ResourceOptions { .. })));
        Self { resources: resources.collect(), options: ResourceOptions { .. }, ..app }
    }

    pub fn names(&self) -> impl Iterator<Item = &Name> {
        let former = self.options.aliases.iter().filter_map(|former| if let [Segment::App(name)] = former.segments() { Some(name) } else { None });
        iter::chain([self.id.name()], former)
    }

    pub fn connections(&self) -> impl ExactSizeIterator<Item = (&Key, Connection<'_>)> { self.resources.iter().map(move |(key, request)| (key, Connection::new(key, request, &self.source))) }

    #[must_use]
    pub fn fixture(&self, postgres: &Postgres) -> Postgres { Postgres { structure: self.structure(postgres), queries: None, options: ResourceOptions { .. }, ..postgres.clone() } }

    #[must_use]
    pub fn structure(&self, postgres: &Postgres) -> Option<Structure> {
        let structure = postgres.structure.clone()?;
        let folder = match self.source.folder() {
            Some(root) => root.join(&structure.folder),
            None => structure.folder,
        };
        Some(Structure { folder, ..structure })
    }

    pub fn secrets(&self) -> impl Iterator<Item = &Key> { self.settings.iter().filter(|(_, setting)| matches!(setting, Setting::Secret {})).map(|(key, _)| key) }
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

impl<T> From<T> for Setting
where postgres::Setting: From<T>
{
    fn from(value: T) -> Self { Self::Plain(value.into()) }
}

impl<'de> Deserialize<'de> for Setting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "lowercase")]
        enum Reference {
            Secret(#[serde(deserialize_with = "valueless")] ()),
        }
        UntaggedEnumVisitor::new()
            .expecting("text, a whole number, a boolean or `{ \"secret\": {} }`. Write a fraction as text, such as `\"1.1\"`")
            .string(|text| Ok(Self::Plain(postgres::Setting::Text(text.to_owned()))))
            .i64(|number| Ok(Self::Plain(postgres::Setting::Integer(number))))
            .bool(|flag| Ok(Self::Plain(postgres::Setting::Boolean(flag))))
            .map(|reference| reference.deserialize().map(|Reference::Secret(())| Self::Secret {}))
            .deserialize(deserializer)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(apps: &[App]) -> Vec<Refusal> {
    let own = apps.iter().flat_map(|app| {
        let source = app.source.check(&Site::from(&app.id).key("source"));
        let processes = app.processes.iter().flat_map(move |(name, process)| check_process(app, name, process));
        source.into_iter().chain(check_logins(app)).chain(check_keys(app)).chain(check_requests(app)).chain(processes).chain(check_settings(app))
    });
    own.chain(check_sharing(apps, &Subject::Backend)).chain(check_folders(apps)).collect()
}

fn check_folders(apps: &[App]) -> Vec<Refusal> {
    let sources = apps.iter().filter_map(|app| {
        let folder = app.source.folder()?.components().filter(|&part| part != Component::CurDir).collect::<PathBuf>();
        let binary = if let Some(Base::Rust(Crate { bin, .. })) = app.source.base() { bin.as_ref() } else { None };
        Some(((app.source.base().is_some(), folder), binary, Site::from(&app.id).key("source")))
    });
    let sources = sources.collect_vec();
    let whole = sources.iter().filter(|(_, binary, _)| binary.is_none()).map(|(folder, ..)| folder).collect::<BTreeSet<_>>();
    let claims = sources.iter().map(|(folder, binary, at)| ((folder, binary.filter(|_| !whole.contains(folder))), at.clone()));
    repeated(claims, |((_, folder), _)| {
        format!(
            "another app has its source in `{}` too, and the code generated for one would replace the other's. Give each app a folder, or each Rust app of one crate its own `bin`",
            folder.display()
        )
    })
}

fn check_logins(app: &App) -> Option<Refusal> {
    let login = format!("{}_", app.id.name());
    let is_held = postgres::reserves_login(&login) && app.resources.values().any(|request| ServiceKind::from(request).server() == ServiceKind::Resource(ResourceKind::Postgres));
    is_held.then(|| Site::from(&app.id).key("id").refuse(format!("PostgreSQL reserves logins that begin with `{login}`, as each login of this app does. Choose another name")))
}

fn check_keys(app: &App) -> Vec<Refusal> {
    let spelled = |key: &Key| key.as_ref().replace('_', "").to_ascii_lowercase();
    let is_member = |key: &Key| match &app.source {
        Source::Base(Base::Dotnet(_)) => key.is_dotnet_member(),
        source => source.is_javascript() && key.is_javascript_member(),
    };
    let requests = app.connections().map(|(key, connection)| (key, app.request_site(key), connection.fields.into_iter().map(|field| field.variable).collect_vec()));
    let settings = app.settings.keys().map(|key| (key, Site::from(&app.id).keys(&["settings", key.as_ref()]), vec![VariableName::from(key)]));
    let entries = iter::chain(requests, settings).collect_vec();

    let alike = repeated(entries.iter().map(|(key, at, _)| (spelled(key), at.clone())), |_| "another resource or setting has this key, apart from case and underscores".to_owned());
    let distinct = entries.iter().unique_by(|(key, ..)| spelled(key));
    let variables = distinct.flat_map(|(_, at, variables)| variables.iter().map(move |variable| (variable, at.clone())));
    let variables = repeated(variables, |variable| format!("another resource or setting supplies `{variable}` too. Rename one of the two"));
    let members = entries.iter().filter(|(key, ..)| is_member(key)).map(|(key, at, _)| at.clone().refuse(format!("the generated interface already has a member `{key}`")));
    alike.into_iter().chain(variables).chain(members).collect()
}

fn check_requests(app: &App) -> impl Iterator<Item = Refusal> {
    app.resources.iter().flat_map(move |(key, request)| {
        let at = |fields: &[&str]| app.request_site(key).key(<&str>::from(request)).keys(fields);
        let queried = matches!(request, Request::Postgres(Postgres { queries: Some(_), .. })) && !matches!(app.source, Source::Base(Base::Node(_) | Base::Python(_)));
        let queried = queried.then(|| at(&["queries"]).refuse("named SQL queries need a Node or Python app"));
        let homeless = match request {
            Request::Queue(Queue { database: Some(stated), .. }) | Request::Receive(Receive { database: Some(stated), .. }) | Request::Stream(Stream { database: Some(stated), .. }) =>
                app.unrequested(stated),
            Request::Queue(Queue { database: None, .. }) | Request::Receive(Receive { database: None, .. }) if app.databases().nth(1).is_some() =>
                Some(format!("the app has more than one database. State {}", app.databases().map(|database| format!("`{database}`")).join(" or "))),
            _ => None,
        };
        iter::chain(queried, homeless.map(|reason| at(&["database"]).refuse(reason)))
    })
}

fn check_process(app: &App, name: &Name, process: &Process) -> impl Iterator<Item = Refusal> + use<> {
    let root = Site::from(&app.id).keys(&["processes", name.as_ref()]);
    let (is_task, is_served) = (process.run.is_task(), matches!(app.source, Source::Files(_)));
    let entry = (is_served && process.entry.is_some()).then(|| root.key("entry").refuse("a file server runs its own program"));
    let run = (is_served && is_task).then(|| root.key("run").refuse("a file server has no command to run once. Declare the task in an app with a program"));
    let unseeded = if let Trigger::Seed(database) = &process.run { app.unrequested(database) } else { None };
    let unseeded = unseeded.map(|reason| root.keys(&["run", "seed"]).refuse(reason));
    let port = (is_task && process.port.is_some()).then(|| root.key("port").refuse("a task listens on no port"));
    let limited = (!is_task && process.timeout.is_some()).then(|| root.key("timeout").refuse("only a task ends, and this process runs continuously. State `run`, or drop the limit"));
    let unready = match (&process.keep.ready, is_task) {
        (None, _) => None,
        (Some(_), true) => Some("a task is ready when it exits".to_owned()),
        (Some(ready), false) => ready.unanswered(app.serving_port(process)).map(|reason| format!("the process {reason}")),
    };
    let ready = unready.map(|reason| root.keys(&["keep", "ready"]).refuse(reason));
    [entry, run, unseeded, port, limited, ready].into_iter().flatten()
}

fn check_settings(app: &App) -> impl Iterator<Item = Refusal> {
    app.settings.iter().filter_map(move |(key, setting)| {
        let reason = match setting {
            Setting::Secret {} => matches!(app.source, Source::Files(_)).then_some("a file server publishes every setting, so none can be a secret"),
            Setting::Plain(value) => app.unreadable(value),
        };
        Some(Site::from(&app.id).keys(&["settings", key.as_ref()]).refuse(reason?))
    })
}

pub(crate) fn check_processes(apps: &[App], environments: &[Environment], declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let links = apps.iter().flat_map(|app| app.resources.iter().filter_map(move |(key, request)| if let Request::Process(reference) = request { Some((app, key, reference)) } else { None }));
    let links = links.collect_vec();
    let calls = links.iter().filter_map(|&(app, _, reference)| {
        let target = declared.get(&reference.app).copied().flatten().filter(|target| target.id != app.id && target.unserved(&reference.process).is_none())?;
        let is_waiting = !matches!(app.source, Source::Files(_)) && declared.get(&app.id).is_some_and(Option::is_some);
        is_waiting.then_some((&app.id, &target.id))
    });
    let looped = cycles(calls);
    let looped = apps.iter().filter(|app| looped.contains(&app.id)).map(|app| Site::from(&app.id).key("resources").refuse("the app waits on itself through the processes it needs"));

    let refused = links.iter().flat_map(|&(app, key, reference)| {
        let denied = matches!(app.source, Source::Files(_)).then(|| "static files run no process that could reach it".to_owned());
        let reasons = match declared.get(&reference.app) {
            None => vec![format!("`{}` is not declared", reference.app)],
            Some(None) => Vec::new(),
            Some(Some(target)) => {
                let apart = environments.iter().filter(|environment| environment.runs(&app.id) && !environment.runs(&target.id));
                let apart = apart.map(|environment| format!("`{}` runs `{}` without `{}`", environment.id, app.id, target.id));
                target.unserved(&reference.process).map_or_else(|| iter::chain(premature(app, reference), apart).collect(), |reason| vec![reason])
            }
        };
        iter::chain(denied, reasons).map(move |reason| app.request_site(key).refuse(reason))
    });
    refused.chain(looped).collect()
}

fn premature(app: &App, reference: &ProcessReference) -> Option<String> {
    let release = app.processes().find(|(_, process)| process.run == Trigger::Release);
    match (app.id == reference.app, release) {
        (false, _) => None,
        (true, Some((task, _))) => Some(format!("the release task `{task}` runs before `{reference}` starts, and every process of an app needs what the app requests")),
        (true, None) => (app.processes().count() == 1).then(|| format!("`{reference}` is the only process of its app and would wait on itself")),
    }
}

fn valueless<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    match Value::deserialize(deserializer)? {
        Value::Object(fields) if fields.is_empty() => Ok(()),
        _ => Err(D::Error::custom("the value of a secret belongs in the secret store. Write `secret()`, which states only that the app reads one")),
    }
}

#[must_use]
pub fn check_sharing<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject) -> Vec<Refusal> {
    let shared = apps.into_iter().flat_map(|app| {
        let requests = app.resources.iter().filter(|(_, request)| request.sharing().is_some());
        requests.map(move |(key, request)| (request.address(&app.id, key), app, key, request))
    });
    let shared = shared.collect_vec();
    let first = shared.iter().rev().map(|(address, app, key, request)| (address, (app, key, request))).collect::<BTreeMap<_, _>>();
    let differing = shared.iter().filter_map(|(address, app, key, request)| {
        let (earlier, held, _) = first.get(address).filter(|(.., stated)| stated.sharing() != request.sharing())?;
        let refusal = app.request_site(key).refuse(format!("`{}` states other options for `{address}`, which is one object. State the same options in both", earlier.id));
        Some(Refusal { related: Box::new([earlier.request_site(held)]), ..refusal })
    });

    let received = shared.iter().filter(|(.., request)| request.queue_role() == Some(Role::Receiver)).map(|(address, app, key, _)| (address, app.request_site(key)));
    let receivers = received.clone().map(|(address, _)| address).collect::<BTreeSet<_>>();
    let contested = repeated(received, |address| format!("another request already receives `{address}`, and a queue has one receiver"));
    let sent = shared.iter().filter(|(address, .., request)| request.queue_role() == Some(Role::Sender) && !receivers.contains(address)).unique_by(|&(address, ..)| address);
    let unreceived = sent.map(|(address, app, key, _)| app.request_site(key).refuse(format!("no app of {within} receives `{address}`")));
    differing.chain(contested).chain(unreceived).collect()
}
