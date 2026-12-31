use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use serde_with::FromInto;

use crate::app::process::{IMPLIED, Process};
use crate::app::source::Source;
use crate::declaration::{Declaration, Undeclared};
use crate::decoding::entries;
use crate::errors::{Site, Subject};
use crate::file::{FileContent, FilePath, ProgramFile};
use crate::hosting::ServiceKind;
use crate::names::{Folder, Key, Name, VariableName};
use crate::program::{Destination, Input};
use crate::reference::{Address, Id, Kind, ResourceOptions, Segment};
use crate::resource::Request;
use crate::resource::connection::{Capability, Connection};
use crate::resource::postgres::{Postgres, Structure};
use crate::resource::queue::{Queue, Receive};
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
    #[serde(deserialize_with = "entries", skip_serializing_if = "BTreeMap::is_empty")]
    pub env: ProgramEnvironment = BTreeMap::new(),
    #[schemars(description = "Files for every process of this app, by absolute path in its container. State the contents alone, or beside an owner and a mode.")]
    #[schemars(with = "BTreeMap<FilePath, FileContent>")]
    #[serde_as(deserialize_as = "BTreeMap<_, FromInto<FileContent>>")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<FilePath, ProgramFile> = BTreeMap::new(),
    #[schemars(description = "Processes by name. Reference the app for its only process or select one by name. Omit to use the implicit web process.")]
    #[schemars(transform = Annotation::Children { kind: "process", implied: IMPLIED.0.as_ref() })]
    pub processes: BTreeMap<Name, Process> = BTreeMap::new(),
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl App {
    pub(crate) fn assignments<'app>(&'app self, process: Option<(&'app Name, &'app Process)>) -> impl Iterator<Item = Input<'app, &'app Expression>> {
        let own = process.into_iter().flat_map(|(name, process)| Input::all(&Site::from(&self.id).keys(&["processes", name.as_ref()]), &process.env, &process.files));
        own.chain(Input::all(&Site::from(&self.id), &self.env, &self.files)).unique_by(|input| input.destination.to_string())
    }

    pub(crate) fn build_assignments(&self) -> impl Iterator<Item = Input<'_, &Expression>> {
        self.source.build_values(&Site::from(&self.id).key("source")).into_iter().flat_map(move |(at, env, secrets)| {
            let (arguments, mounts) = (at.key("env"), at.key("secrets"));
            let arguments = env.iter().map(move |(name, content)| Input { at: arguments.key(name), destination: Destination::Argument(name), content });
            arguments.chain(secrets.iter().map(move |(id, content)| Input { at: mounts.key(id), destination: Destination::Mount(self, id), content }))
        })
    }

    pub(crate) fn setting<'app>(&'app self, key: &'app Key, content: &'app Expression) -> Input<'app, &'app Expression> {
        Input { at: self.setting_site(key), destination: Destination::Setting(self, key), content }
    }

    pub(crate) fn setting_site(&self, key: &Key) -> Site { Site::from(&self.id).keys(&["settings", key.as_ref()]) }

    pub fn secret_name(&self, key: &Key) -> VariableName { VariableName::scoped(self.id.name(), key) }

    pub fn requests(&self) -> impl Iterator<Item = (&Self, &Key, &Request)> + Clone { self.resources.iter().map(move |(key, request)| (self, key, request)) }

    pub fn copied(&self) -> impl Iterator<Item = Address> { self.requests().filter(|(.., request)| request.is_copied()).map(|(app, key, request)| request.address(&app.id, key)) }

    pub fn requested(&self, part: &Segment) -> Option<(&Key, Connection<'_>)> {
        let (key, _) = self.resources.iter().find(|(key, request)| request.segment(key).as_ref() == Some(part))?;
        Some((key, self.connection(key)?))
    }

    pub fn processes(&self) -> impl Iterator<Item = (&Name, &Process)> {
        let implied = self.processes.is_empty().then(|| (&IMPLIED.0, &IMPLIED.1));
        iter::chain(implied, &self.processes)
    }

    pub fn process(&self, name: &Name) -> Option<&Process> { self.processes().find(|(process, _)| *process == name).map(|(_, process)| process) }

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

    pub fn declared(&self, name: &Name) -> Result<&Process, Undeclared> {
        let undeclared =
            || Undeclared { within: Subject::from(&self.id), kind: Kind::Process, missing: format!("{}:{name}", Kind::Process), declared: self.processes().map(|(name, _)| name.clone()).collect() };
        self.process(name).ok_or_else(undeclared)
    }

    pub(crate) fn served(&self, name: &Name) -> Result<NonZero<u16>, String> { self.serving_port(self.declared(name)?).ok_or_else(|| format!("`{}/process:{name}` listens on no port", self.id)) }

    pub(crate) fn databases(&self) -> impl Iterator<Item = &Key> { self.resources.iter().filter(|(_, request)| matches!(request, Request::Postgres(_))).map(|(key, _)| key) }

    pub(crate) fn message_database(&self, request: &Request) -> Result<Option<&Key>, String> {
        match (request.messages().map(|(_, stated)| stated), self.databases().collect_vec().as_slice()) {
            (Some(Some(stated)), _) => self.databases().find(|key| *key == stated).map(Some).ok_or_else(|| format!("`{}` has no PostgreSQL request `{stated}`", self.id)),
            (Some(None), &[only]) => Ok(Some(only)),
            (Some(None), several @ [_, _, ..]) if !matches!(request, Request::Stream(_)) =>
                Err(format!("the app has more than one database. State {}", several.iter().map(|database| format!("`{database}`")).join(" or "))),
            (Some(None) | None, _) => Ok(None),
        }
    }

    pub fn publishing_database(&self, key: &Key) -> Option<&Key> { self.message_database(self.resources.get(key)?).ok()? }

    pub(crate) fn queues(&self) -> impl Iterator<Item = (&Key, &'static [Capability], Address)> + Clone {
        let queues = self.resources.iter().filter(|(_, request)| ServiceKind::from(*request) == ServiceKind::Queue);
        queues.map(|(key, request)| (key, request.capabilities(), request.address(&self.id, key)))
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
}
