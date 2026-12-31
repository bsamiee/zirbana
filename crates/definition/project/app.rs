use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde_with::FromInto;

use crate::app::process::{IMPLIED, Process, Trigger};
use crate::app::source::{Base, Dockerfile, Source};
use crate::declaration::Declaration;
use crate::decoding::variables;
use crate::errors::{Refusal, Site, repeated};
use crate::file::{ContentOrFile, FilePath, ProgramFile};
use crate::hosting::{ResourceKind, ServiceKind};
use crate::names::{Folder, Key, Name, VariableName};
use crate::program::{Assignment, Destination};
use crate::reference::{Address, Id, Kind, ResourceOptions, Segment};
use crate::resource::Request;
use crate::resource::connection::Connection;
use crate::resource::postgres::{self, Postgres, Structure};
use crate::resource::queue::{Queue, Receive, Role};
use crate::resource::stream::Stream;
use crate::schema::{Annotation, builder, record};
use crate::values::{Expression, ProgramEnvironment};

// --- [MODULES] -------------------------------------------------------------------------

pub mod api;
pub mod process;
pub mod source;

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Deployable application with a source, processes, resource requests, and settings.", transform = builder(&["id", "source"]))]
pub struct App {
    pub id: Id<{ Kind::App }>,
    #[schemars(description = "Application build input, static files, or prebuilt image.")]
    pub source: Source,
    #[schemars(description = "Resource and process requests keyed by the names the app uses to access them.", transform = Annotation::Rows("resource"))]
    pub resources: BTreeMap<Key, Request> = BTreeMap::new(),
    #[schemars(description = "Values the app reads by key, each with the type of its value. An environment can override them.", transform = Annotation::Rows("setting"))]
    pub settings: BTreeMap<Key, Expression> = BTreeMap::new(),
    #[schemars(description = "Environment variables for every process of this app.")]
    #[serde(deserialize_with = "variables", skip_serializing_if = "BTreeMap::is_empty")]
    pub env: ProgramEnvironment = BTreeMap::new(),
    #[schemars(description = "Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode.")]
    #[schemars(with = "BTreeMap<FilePath, ContentOrFile>")]
    #[serde_as(deserialize_as = "BTreeMap<_, FromInto<ContentOrFile>>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<FilePath, ProgramFile> = BTreeMap::new(),
    #[schemars(description = "Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.")]
    #[schemars(transform = Annotation::Children { kind: "process", implied: IMPLIED.0.as_ref() })]
    pub processes: BTreeMap<Name, Process> = BTreeMap::new(),
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl App {
    pub(crate) fn assignments<'app>(&'app self, process: Option<(&'app Name, &'app Process)>) -> impl Iterator<Item = Assignment<'app>> {
        let own = process.into_iter().flat_map(|(name, process)| Assignment::all(&Site::from(&self.id).keys(&["processes", name.as_ref()]), &process.env, &process.files));
        let is_replaced = move |assignment: &Assignment<'_>| {
            process.is_some_and(|(_, process)| match assignment.destination {
                Destination::Variable(name) => process.env.contains_key(name),
                Destination::File(path, _) => process.files.contains_key(path),
                Destination::Setting(..) | Destination::Connection(..) | Destination::Argument(_) | Destination::Mount(..) => false,
            })
        };
        Assignment::all(&Site::from(&self.id), &self.env, &self.files).filter(move |assignment| !is_replaced(assignment)).chain(own)
    }

    pub(crate) fn build_assignments(&self) -> impl Iterator<Item = Assignment<'_>> {
        self.source.build_values(&Site::from(&self.id).key("source")).into_iter().flat_map(move |(at, env, secrets)| {
            let (arguments, mounts) = (at.key("env"), at.key("secrets"));
            let arguments = env.iter().map(move |(name, value)| Assignment { at: arguments.key(name), destination: Destination::Argument(name), value });
            arguments.chain(secrets.iter().map(move |(id, value)| Assignment { at: mounts.key(id), destination: Destination::Mount(self, id), value }))
        })
    }

    pub(crate) fn setting<'app>(&'app self, key: &'app Key, value: &'app Expression) -> Assignment<'app> {
        Assignment { at: self.setting_site(key), destination: Destination::Setting(self, key), value }
    }

    pub(crate) fn setting_site(&self, key: &Key) -> Site { Site::from(&self.id).keys(&["settings", key.as_ref()]) }

    pub fn secret_name(&self, key: &Key) -> VariableName { VariableName::scoped(self.id.name(), key) }

    pub(crate) fn requested(&self, part: &Segment) -> Option<(&Key, Connection<'_>)> {
        let key = match part {
            Segment::Database(key) | Segment::Cache(key) | Segment::Kv(key) | Segment::Stream(key) | Segment::Identity(key) => key.as_ref(),
            Segment::Bucket(label) | Segment::Queue(label) => label.as_ref(),
            _ => return None,
        };
        let (key, request) = self.resources.get_key_value(key).filter(|(key, request)| request.segment(key).as_ref() == Some(part))?;
        Some((key, Connection::new(key, request, self.source.client())))
    }

    pub fn processes(&self) -> impl Iterator<Item = (&Name, &Process)> {
        let implied = self.processes.is_empty().then(|| (&IMPLIED.0, &IMPLIED.1));
        iter::chain(implied, &self.processes)
    }

    pub fn process(&self, name: &Name) -> Option<&Process> {
        match &self.processes {
            processes if processes.is_empty() && &IMPLIED.0 == name => Some(&IMPLIED.1),
            processes => processes.get(name),
        }
    }

    pub const fn serving_port(&self, process: &Process) -> Option<NonZero<u16>> {
        match (process.run.is_task(), process.port) {
            (true, _) => None,
            (false, Some(port)) => Some(port),
            (false, None) => self.source.default_port(),
        }
    }

    pub(crate) fn listening(&self) -> impl Iterator<Item = Address> {
        let served = self.processes().filter(move |(_, process)| self.serving_port(process).is_some());
        served.map(move |(name, _)| Address::from(&self.id).child(Segment::Process(name.clone())))
    }

    pub(crate) fn declared(&self, name: &Name) -> Result<&Process, String> { self.process(name).ok_or_else(|| format!("`{}` has no process `{name}`", self.id)) }

    pub(crate) fn served(&self, name: &Name) -> Result<NonZero<u16>, String> { self.serving_port(self.declared(name)?).ok_or_else(|| format!("`{}/process:{name}` listens on no port", self.id)) }

    fn databases(&self) -> impl Iterator<Item = &Key> { self.resources.iter().filter(|(_, request)| matches!(request, Request::Postgres(_))).map(|(key, _)| key) }

    fn database(&self, key: &Key) -> Result<&Key, String> {
        self.resources.get_key_value(key).filter(|(_, request)| matches!(request, Request::Postgres(_))).map(|(name, _)| name).ok_or_else(|| format!("`{}` has no PostgreSQL request `{key}`", self.id))
    }

    fn message_database(&self, request: &Request) -> Result<Option<&Key>, String> {
        match request {
            Request::Queue(Queue { database: Some(key), .. }) | Request::Receive(Receive { database: Some(key), .. }) | Request::Stream(Stream { database: Some(key), .. }) =>
                self.database(key).map(Some),
            Request::Queue(_) | Request::Receive(_) | Request::Stream(_) => match self.databases().at_most_one() {
                Ok(only) => Ok(only),
                Err(_) if matches!(request, Request::Stream(_)) => Ok(None),
                Err(several) => Err(format!("the app has more than one database. State {}", several.map(|database| format!("`{database}`")).join(" or "))),
            },
            Request::Postgres(_) | Request::Bucket(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_) => Ok(None),
        }
    }

    pub fn publishing_database(&self, key: &Key) -> Option<&Key> { self.message_database(self.resources.get(key)?).ok().flatten() }

    pub(crate) fn queues(&self) -> impl Iterator<Item = (&Key, Role, Address)> + Clone {
        self.resources.iter().filter_map(|(key, request)| Some((key, request.queue_role()?, request.address(&self.id, key))))
    }

    pub(crate) fn request_site(&self, key: &Key) -> Site { Site::from(&self.id).key("resources").key(key) }

    pub fn address(&self, key: &Key) -> Option<Address> { self.resources.get(key).map(|request| request.address(&self.id, key)) }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = Declaration<'_>> {
        let part = move |segment: Segment, list: &str, key: &str| Declaration::new(Address::from(&self.id).child(segment), Site::from(&self.id).keys(&[list, key]));
        let processes = self.processes().map(move |(name, _)| part(Segment::Process(name.clone()), "processes", name.as_ref()));
        let settings = self.settings.keys().map(move |key| Declaration::new(Address::from(&self.id).child(Segment::Setting(key.clone())), self.setting_site(key)));
        let requests = self.resources.iter().filter(|(_, request)| !matches!(request, Request::Process(_)));
        let requests = requests.map(|(key, request)| {
            let at = self.request_site(key).key(<&str>::from(request));
            let at = if matches!(request, Request::Receive(_)) { at.key("queue") } else { at };
            let declaration = Declaration::new(request.address(&self.id, key), at);
            Declaration { options: request.options().unwrap_or(declaration.options), ..declaration }
        });
        processes.chain(requests).chain(settings)
    }

    pub fn stated(&self) -> Self {
        let app = self.clone();
        let resources = app.resources.into_iter().map(|(key, request)| (key, request.managed(ResourceOptions { .. })));
        Self { resources: resources.collect(), options: ResourceOptions { .. }, ..app }
    }

    pub fn names(&self) -> impl Iterator<Item = &Name> {
        let former = self.options.aliases.iter().filter_map(|former| if let [Segment::App(name)] = former.segments() { Some(name) } else { None });
        iter::chain([self.id.name()], former)
    }

    pub fn connections(&self) -> impl ExactSizeIterator<Item = (&Key, Connection<'_>)> { self.resources.iter().map(move |(key, request)| (key, Connection::new(key, request, self.source.client()))) }

    pub fn connection(&self, key: &Key) -> Option<Connection<'_>> { Some(Connection::new(key, self.resources.get(key)?, self.source.client())) }

    pub fn fixture(&self, request: &Request) -> Request {
        let stored = || self.message_database(request).ok().flatten().cloned();
        match request.clone().managed(ResourceOptions { .. }) {
            Request::Postgres(postgres) => Postgres { structure: self.structure(&postgres), queries: None, copies: None, ..postgres }.into(),
            Request::Queue(queue) => Queue { database: stored(), ..queue }.into(),
            Request::Receive(receive) => Receive { database: stored(), ..receive }.into(),
            Request::Stream(stream) => Stream { database: stored(), ..stream }.into(),
            request @ (Request::Bucket(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_)) => request,
        }
    }

    pub fn structure(&self, postgres: &Postgres) -> Option<Structure> {
        let structure = postgres.structure.clone()?;
        Some(Structure { folder: self.folder(&structure.folder), ..structure })
    }

    pub fn sanitizer(&self, postgres: &Postgres) -> Option<Folder> { Some(self.folder(postgres.copies.as_ref()?.sanitize.as_ref()?)) }

    fn folder(&self, inner: &Folder) -> Folder { self.source.folder().map_or_else(|| inner.clone(), |root| root.join(inner)) }

    // --- [RULES]

    pub(crate) fn check(&self, at: &Site) -> Vec<Refusal> {
        let source = self.source.check(&at.key("source"));
        let processes = self.processes.iter().flat_map(|(name, process)| self.check_process(name, process));
        source.into_iter().chain(self.check_logins(at)).chain(self.check_keys()).chain(self.check_requests()).chain(processes).chain(self.check_files()).collect()
    }

    fn check_logins(&self, at: &Site) -> Option<Refusal> {
        let login = format!("{}_", self.id.name());
        let is_held = postgres::reserves_login(&login) && self.resources.values().any(|request| ServiceKind::from(request).server() == ServiceKind::Resource(ResourceKind::Postgres));
        is_held.then(|| at.key("id").refuse(format!("PostgreSQL reserves logins that begin with `{login}`, as each login of this app does. Choose another name")))
    }

    fn check_keys(&self) -> Vec<Refusal> {
        let spelled = |key: &Key| key.as_ref().replace('_', "").to_ascii_lowercase();
        let is_member = |key: &Key| match &self.source {
            Source::Base(Base::Dotnet(_)) => key.is_dotnet_member(),
            source => source.is_javascript() && key.is_javascript_member(),
        };
        let requests = self.connections().map(|(key, connection)| (key, self.request_site(key), connection.fields.into_iter().map(|field| field.variable).collect_vec()));
        let settings = self.settings.keys().map(|key| (key, self.setting_site(key), vec![VariableName::from(key)]));
        let entries = iter::chain(requests, settings).collect_vec();

        let alike = repeated(entries.iter().map(|(key, at, _)| (spelled(key), at.clone())), |_| "another resource or setting has this key, apart from case and underscores".to_owned());
        let distinct = entries.iter().unique_by(|(key, ..)| spelled(key));
        let variables = distinct.flat_map(|(_, at, variables)| variables.iter().map(move |variable| (variable, at.clone())));
        let variables = repeated(variables, |variable| format!("another resource or setting supplies `{variable}` too. Rename one of the two"));
        let members = entries.iter().filter(|(key, ..)| is_member(key)).map(|(key, at, _)| at.clone().refuse(format!("the generated interface already has a member `{key}`")));
        alike.into_iter().chain(variables).chain(members).collect()
    }

    fn check_requests(&self) -> impl Iterator<Item = Refusal> {
        self.resources.iter().flat_map(move |(key, request)| {
            let (at, database) = (self.request_site(key).key(<&str>::from(request)), request.try_as_postgres_ref());
            let is_unread = database.is_some_and(|database| database.queries.is_some()) && !matches!(self.source, Source::Base(_));
            let unread = is_unread.then(|| "named SQL queries need a Node, Python, .NET or Rust app".to_owned());
            let own = database.map_or_default(|database| database.check(&at));
            own.into_iter().chain(at.faults([(&["queries"], unread), (&["database"], self.message_database(request).err())]))
        })
    }

    fn check_process(&self, name: &Name, process: &Process) -> impl Iterator<Item = Refusal> + use<> {
        let Process { entry, port, run, timeout, inputs, develop, keep, .. } = process;
        let (is_task, is_served) = (run.is_task(), matches!(self.source, Source::Files(_)));
        let refused = |is_refused: bool, reason: &str| is_refused.then(|| reason.to_owned());
        let unseeded = if let Trigger::Seed(database) = run { self.database(database).err() } else { None };
        let at = Site::from(&self.id).keys(&["processes", name.as_ref()]);
        at.faults([
            (&["entry"], refused(is_served && entry.is_some(), "a file server runs its own program")),
            (&["run"], refused(is_served && is_task, "a file server has no command to run once. Declare the task in an app with a program")),
            (&["run", "seed"], unseeded),
            (&["inputs"], refused(!inputs.is_empty() && *run != Trigger::Release, "only a release task runs again when its inputs change")),
            (&["develop"], refused(develop.is_some() && is_task, "a task runs once and needs no development server")),
            (
                &["develop"],
                refused(
                    develop.is_some() && matches!(self.source, Source::Files(_) | Source::Image(_)),
                    "neither a file server nor an existing image has a program to replace with a development server",
                ),
            ),
            (
                &["develop"],
                refused(
                    develop.is_some() && matches!(self.source, Source::Dockerfile(Dockerfile { develop: None, .. })),
                    "a Dockerfile keeps its source in the image. State in `develop.sync` where edits go",
                ),
            ),
        ])
        .chain(api::check(self, process, &at))
        .chain(keep.faults(&at, is_task, port.or_else(|| self.serving_port(process)), *timeout))
    }

    fn check_files(&self) -> Vec<Refusal> {
        let is_served = matches!(self.source, Source::Files(_));
        let refused = self.processes().flat_map(|process| {
            let unread = self.assignments(Some(process)).filter(|assignment| is_served && matches!(assignment.destination, Destination::File(..)));
            let unread = unread.map(|assignment| assignment.at.refuse("a file server runs no program that could read it")).collect_vec();
            iter::chain(unread, crate::file::check(self.assignments(Some(process)), &process.1.mounts))
        });
        refused.unique().collect()
    }
}
