use core::iter;
use std::collections::BTreeMap;

use itertools::Itertools;
use serde_with::FromInto;

use crate::app::process::{AppProcess, IMPLIED, Process};
use crate::app::source::Source;
use crate::declaration::{Declaration, Undeclared};
use crate::decoding::entries;
use crate::errors::Site;
use crate::file::{FileContent, FilePath, ProgramFile};
use crate::names::{Folder, Key, Name, VariableName};
use crate::program::{Destination, Input};
use crate::reference::{Address, Id, Kind, ResourceOptions, Segment};
use crate::resource::Request;
use crate::resource::connection::Connection;
use crate::resource::postgres::{Postgres, Structure};
use crate::schema::{Annotation, builder, record};
use crate::values::Expression;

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
    pub env: BTreeMap<VariableName, Expression> = BTreeMap::new(),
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
    pub fn secret_name(&self, key: &Key) -> VariableName { VariableName::scoped(self.id.name(), key) }
    pub fn address(&self, key: &Key) -> Option<Address> { self.connection(key).map(Connection::address) }
    pub fn copied(&self) -> impl Iterator<Item = Address> { self.connections().filter(|connection| connection.request.is_copied()).map(Connection::address) }

    pub fn connections(&self) -> impl ExactSizeIterator<Item = Connection<'_>> + Clone { self.resources.iter().map(move |(key, request)| Connection { app: self, key, request }) }
    pub fn connection(&self, key: &Key) -> Option<Connection<'_>> { self.resources.get_key_value(key).map(|(key, request)| Connection { app: self, key, request }) }
    pub fn requested(&self, part: &Segment) -> Option<Connection<'_>> { self.connections().find(|connection| connection.request.segment(connection.key).as_ref() == Some(part)) }

    pub fn structure(&self, postgres: &Postgres) -> Option<Structure> {
        let structure = postgres.structure.clone()?;
        Some(Structure { folder: self.folder(&structure.folder), ..structure })
    }

    pub fn sanitizer(&self, postgres: &Postgres) -> Option<Folder> { Some(self.folder(postgres.copies.as_ref()?.sanitize.as_ref()?)) }

    pub fn processes(&self) -> impl Iterator<Item = AppProcess<'_>> {
        let implied = self.processes.is_empty().then(|| (&IMPLIED.0, &IMPLIED.1));
        iter::chain(implied, &self.processes).map(move |(name, process)| AppProcess { app: self, name, process })
    }

    pub fn process(&self, name: &Name) -> Option<AppProcess<'_>> { self.processes().find(|process| process.name == name) }

    pub fn declared(&self, name: &Name) -> Result<AppProcess<'_>, Undeclared> {
        let undeclared = || Undeclared {
            within: Address::from(&self.id),
            kind: Kind::Process,
            missing: format!("{}:{name}", Kind::Process),
            declared: self.processes().map(|process| process.name.clone()).collect(),
        };
        self.process(name).ok_or_else(undeclared)
    }

    pub fn stated(&self) -> Self {
        let app = self.clone();
        let resources = app.resources.into_iter().map(|(key, request)| (key, request.managed(ResourceOptions { .. })));
        Self { resources: resources.collect(), options: ResourceOptions { .. }, ..app }
    }

    pub(crate) fn assignments<'app>(&'app self, own: Option<AppProcess<'app>>) -> impl Iterator<Item = Input<'app, &'app Expression>> {
        let own = own.into_iter().flat_map(|own| Input::all(&own.site(), &own.process.env, &own.process.files));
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

    pub(crate) fn served(&self, name: &Name) -> Result<AppProcess<'_>, String> {
        let process = self.declared(name)?;
        process.serving_port().map(|_| process).ok_or_else(|| format!("`{}` listens on no port", process.address()))
    }

    pub(crate) fn listening(&self) -> impl Iterator<Item = Address> { self.processes().filter(|process| process.serving_port().is_some()).map(AppProcess::address) }

    pub(crate) fn declarations(&self) -> impl Iterator<Item = Declaration<'_>> {
        let processes = self.processes().map(|process| Declaration::new(process.address(), process.site()));
        let settings = self.settings.keys().map(move |key| Declaration::new(Address::from(&self.id).child(Segment::Setting(key.clone())), self.setting_site(key)));
        let requests = self.connections().filter(|connection| !matches!(connection.request, Request::Process(_)));
        let requests = requests.map(|connection| {
            let at = connection.site().key(<&str>::from(connection.request));
            let at = if matches!(connection.request, Request::Receive(_)) { at.key("queue") } else { at };
            let declaration = Declaration::new(connection.address(), at);
            Declaration { options: connection.request.options().unwrap_or(declaration.options), ..declaration }
        });
        processes.chain(requests).chain(settings)
    }

    fn folder(&self, inner: &Folder) -> Folder { self.source.folder().map_or_else(|| inner.clone(), |root| root.join(inner)) }
}
