use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_service_manager::supervision::Scope;

use crate::app::App;
use crate::app::process::{AppProcess, Trigger};
use crate::app::source::Source;
use crate::container::Container;
use crate::daemon::Daemon;
use crate::declaration::Lookup;
use crate::errors::{Refusal, Site};
use crate::file::{MountPath, ProgramFile};
use crate::names::{Key, VariableName};
use crate::overrides::Binding;
use crate::project::Document;
use crate::reference::{Address, Id, Kind, Segment};
use crate::resource::connection::{Connection, Property};
use crate::values::{Content, Expression, Field, Supplier};
use crate::view::View;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INPUTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, strum::EnumTryAs)]
pub enum Destination<'document> {
    #[display("{}", VariableName::from(*_1))]
    Setting(&'document App, &'document Key),
    #[display("{}", VariableName::from(_0.key).suffixed(*_1))]
    Connection(Connection<'document>, Property),
    Variable(&'document str),
    #[display("{_0}")]
    File(&'document str, &'document ProgramFile),
    Argument(&'document VariableName),
    #[display("{_1}")]
    Mount(&'document App, &'document VariableName),
}

impl<'document> Destination<'document> {
    pub const fn is_typed(self) -> bool { matches!(self, Self::Setting(..) | Self::Connection(..)) }

    pub fn subject(self) -> Option<Address> {
        match self {
            Self::Setting(app, key) => Some(Address::from(&app.id).child(Segment::Setting(key.clone()))),
            Self::Connection(connection, _) => Some(connection.address()),
            Self::Variable(_) | Self::File(..) | Self::Argument(_) | Self::Mount(..) => None,
        }
    }

    pub(crate) fn secret_name(self) -> Option<Cow<'document, VariableName>> {
        match self {
            Self::Setting(app, key) => Some(Cow::Owned(app.secret_name(key))),
            Self::Mount(_, id) => Some(Cow::Borrowed(id)),
            Self::Connection(..) | Self::Variable(_) | Self::File(..) | Self::Argument(_) => None,
        }
    }

    pub(crate) const fn publication(self) -> Option<&'static str> {
        match self {
            Self::Argument(_) => Some("everyone who can read the image can read its build arguments, and this value is private. Mount it in `secrets`"),
            Self::Setting(App { source: Source::Files(_), .. }, _) => Some("a file server publishes every setting, so none can be private"),
            Self::Connection(Connection { app: App { source: Source::Files(_), .. }, .. }, _) => Some("a file server publishes this field, so it cannot be private"),
            Self::Setting(..) | Self::Connection(..) | Self::Variable(_) | Self::File(..) | Self::Mount(..) => None,
        }
    }

    pub(crate) fn unreadable(self, number: i64) -> Option<String> {
        const SAFE: u64 = (1 << 53) - 1;
        let Self::Setting(app, _) = self else { return None };
        (app.source.is_javascript() && number.unsigned_abs() > SAFE).then(|| format!("`{}` is a JavaScript app, which reads whole numbers from -{SAFE} to {SAFE}. State another one as text", app.id))
    }

    fn unbuildable(self, document: &Document, Field { output, supplier, .. }: Field<'_>) -> Option<String> {
        let (Self::Argument(_) | Self::Mount(..)) = self else { return None };
        match (supplier, output.field) {
            (Supplier::Route { .. } | Supplier::Granted(_) | Supplier::Machine { .. } | Supplier::Computer, _) | (Supplier::Process { .. } | Supplier::Container(_), Property::PublicUrl) => None,
            (Supplier::Process { .. } | Supplier::Container(_), _) => Some(format!("needs {output}, which programs beside it reach and a build does not. A build can read its `publicUrl`")),
            (Supplier::Connection(connection), _) => document
                .views()
                .all(|view| !matches!(view.binding(connection), Some((_, Binding::Endpoint(_)))))
                .then(|| format!("needs {output}, which its server supplies after images are built. Mount a `secret` that holds what the build needs")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Input<'document, Value = Content<'document>> {
    pub at: Site,
    pub destination: Destination<'document>,
    pub content: Value,
}

impl<'document> Input<'document> {
    pub fn name(&self) -> String { self.destination.to_string() }

    pub(crate) fn read(document: &Document, at: Site, destination: Destination<'document>, content: Content<'document>) -> Result<Self, NEVec<Refusal>> {
        let private = destination.publication().filter(|_| !content.is_public()).map(str::to_owned);
        let unfit = private.or_else(|| destination.unreadable(content.integer()?));
        match unfit.or_else(|| content.fields().find_map(|field| destination.unbuildable(document, field))) {
            Some(reason) => Err(NEVec::new(at.refuse(reason))),
            None => Ok(Self { at, destination, content }),
        }
    }
}

impl<'document> Input<'document, &'document Expression> {
    pub(crate) fn all<Name: AsRef<str>, Path: AsRef<str>>(
        owner: &Site,
        env: &'document BTreeMap<Name, Expression>,
        files: &'document BTreeMap<Path, ProgramFile>,
    ) -> impl Iterator<Item = Self> + use<'document, Name, Path> {
        let (variables, places) = (owner.key("env"), owner.key("files"));
        let variables = env.iter().map(move |(name, content)| Self { at: variables.key(name), destination: Destination::Variable(name.as_ref()), content });
        variables.chain(files.iter().map(move |(path, file)| Self { at: places.key(path), destination: Destination::File(path.as_ref(), file), content: &file.content }))
    }
}

// --- [PROGRAMS]

#[derive(Debug, Clone)]
pub struct Program<'document> {
    pub address: Address,
    pub at: Site,
    pub kind: ProgramKind<'document>,
    pub(crate) after: &'document BTreeSet<Address> = &BTreeSet::new(),
    pub(crate) mounts: &'document BTreeMap<MountPath, Id<{ Kind::Volume }>> = &BTreeMap::new(),
    pub(crate) scope: Option<Scope> = None,
    pub trigger: Trigger = Trigger::Manual,
    pub inputs: Vec<Input<'document>> = Vec::new(),
}

impl<'document> Program<'document> {
    pub const fn is_run(&self) -> bool { matches!(self.kind, ProgramKind::Process(..) | ProgramKind::Container(_) | ProgramKind::Daemon(_)) }
    pub fn fields(&self) -> impl Iterator<Item = Field<'document>> { self.inputs.iter().flat_map(|input| input.content.fields()) }

    pub fn connections(&self) -> impl Iterator<Item = Connection<'document>> {
        self.fields().filter_map(|field| if let Supplier::Connection(connection) = field.supplier { Some(connection) } else { None })
    }

    pub fn secrets(&self) -> impl Iterator<Item = (&VariableName, Address)> {
        self.inputs.iter().flat_map(|input| {
            let reader = input.destination.subject().unwrap_or_else(|| self.address.clone());
            input.content.secrets().map(move |name| (name, reader.clone()))
        })
    }

    pub fn mounts(&self) -> impl Iterator<Item = (Site, &'document Id<{ Kind::Volume }>)> + use<'document> {
        let at = self.at.key("mounts");
        self.mounts.iter().map(move |(path, volume)| (at.key(path), volume))
    }

    pub(crate) fn after(&self, document: &'document Document) -> impl Iterator<Item = (&'document Address, Result<Address, String>)> + use<'document> {
        self.after.iter().map(|stated| (stated, document.awaited(stated)))
    }

    pub(crate) fn waits(&self, view: &View<'document>) -> Vec<Wait> {
        let after = self.after(view.document).filter_map(|(_, earlier)| Some(Wait { earlier: earlier.ok()?, at: Some(self.at.key("after")) }));
        let ProgramKind::Process(AppProcess { app, name, .. }) = self.kind else { return after.collect() };
        let tasks = app.processes().filter(|task| task.run.is_preparation()).take_while(|task| task.name != name);
        let prepared = tasks.map(|task| Wait { earlier: task.address(), at: None });
        after.chain(self.calls(view, app)).chain(prepared).collect()
    }

    fn calls(&self, view: &View<'document>, app: &'document App) -> impl Iterator<Item = Wait> {
        let own = app.connections().filter(move |connection| !matches!(app.source, Source::Files(_)) && view.binding(*connection).is_none());
        let called = own.filter_map(|connection| Some((connection.site(), connection.request.try_as_process_ref()?)));
        let answered = called.filter(move |(_, target)| view.document.apps.find(&target.app).is_some_and(|other| other.served(&target.process).is_ok()));
        let is_alone = app.processes().nth(1).is_none();
        answered.map(|(at, target)| Wait { earlier: Address::from(target), at: Some(at) }).filter(move |wait| is_alone || wait.earlier != self.address)
    }
}

#[expect(clippy::module_name_repetitions, reason = "`Kind` is the kind of an address where readers import both")]
#[derive(Debug, Clone, Copy)]
pub enum ProgramKind<'document> {
    Process(AppProcess<'document>),
    Container(&'document Container),
    Daemon(&'document Daemon),
    Command(&'document App),
    Build(&'document App),
}

impl<'document> ProgramKind<'document> {
    pub(crate) fn assignments(self, at: &Site) -> Vec<Input<'document, &'document Expression>> {
        match self {
            Self::Process(process) => process.app.assignments(Some(process)).collect(),
            Self::Command(app) => app.assignments(None).filter(|assignment| !matches!(assignment.destination, Destination::File(..))).collect(),
            Self::Build(app) => app.build_assignments().collect(),
            Self::Container(Container { env, files, .. }) => Input::all(at, env, files).collect(),
            Self::Daemon(Daemon { env, files, .. }) => Input::all(at, env, files).collect(),
        }
    }
}

pub(crate) struct Wait {
    pub(crate) earlier: Address,
    pub(crate) at: Option<Site>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Document {
    fn awaited(&self, stated: &Address) -> Result<Address, String> {
        let [Segment::App(name)] = stated.segments() else { return Ok(stated.clone()) };
        let app = self.apps.find(name).ok_or_else(|| "is not declared".to_owned())?;
        let only = app.processes().exactly_one().map(AppProcess::address);
        only.map_err(|several| format!("has the processes {}. Name the one to wait for", several.map(|process| format!("`{}`", process.name)).join(", ")))
    }
}
