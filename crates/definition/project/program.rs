use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use validated::Validated;
use zirbana_service_manager::supervision::Scope;

use crate::app::App;
use crate::app::process::Process;
use crate::app::source::Source;
use crate::container::{Container, Run};
use crate::daemon::Daemon;
use crate::errors::{Refusal, Site, circular};
use crate::file::ProgramFile;
use crate::names::{Key, Name, VariableName};
use crate::overrides::Binding;
use crate::project::Document;
use crate::reference::{Address, Id, Kind, Segment};
use crate::resource::connection::Property;
use crate::values::{Content, Evaluation, Expression, Field, Supplier};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INPUTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Destination<'document> {
    #[display("{}", VariableName::from(*_1))]
    Setting(&'document App, &'document Key),
    #[display("{}", VariableName::from(*_1).suffixed(*_2))]
    Connection(&'document App, &'document Key, Property),
    Variable(&'document str),
    #[display("{_0}")]
    File(&'document str, &'document ProgramFile),
    Argument(&'document VariableName),
    #[display("{_1}")]
    Mount(&'document App, &'document VariableName),
}

impl<'document> Destination<'document> {
    #[must_use]
    pub fn subject(self) -> Option<Address> {
        match self {
            Self::Setting(app, key) => Some(Address::from(&app.id).child(Segment::Setting(key.clone()))),
            Self::Connection(app, key, _) => app.address(key),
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
            Self::Connection(App { source: Source::Files(_), .. }, ..) => Some("a file server publishes this field, so it cannot be private"),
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
            (Supplier::Route(_) | Supplier::Granted(_) | Supplier::Machine(_), _) | (Supplier::Process(_) | Supplier::Container(_), Property::PublicUrl) => None,
            (Supplier::Process(_) | Supplier::Container(_), _) => Some(format!("needs {output}, which programs beside it reach and a build does not. A build can read its `publicUrl`")),
            (Supplier::Connection { app, key, .. }, _) =>
                (!document.binds_endpoint(app, key)).then(|| format!("needs {output}, which its server supplies after images are built. Mount a `secret` that holds what the build needs")),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Assignment<'document> {
    pub(crate) at: Site,
    pub(crate) destination: Destination<'document>,
    pub(crate) value: &'document Expression,
}

impl<'document> Assignment<'document> {
    pub(crate) fn all<Name: AsRef<str>, Path: AsRef<str>>(
        owner: &Site,
        env: &'document BTreeMap<Name, Expression>,
        files: &'document BTreeMap<Path, ProgramFile>,
    ) -> impl Iterator<Item = Self> + use<'document, Name, Path> {
        let (variables, places) = (owner.key("env"), owner.key("files"));
        let variables = env.iter().map(move |(name, value)| Self { at: variables.key(name), destination: Destination::Variable(name.as_ref()), value });
        variables.chain(files.iter().map(move |(path, file)| Self { at: places.key(path), destination: Destination::File(path.as_ref(), file), value: &file.content }))
    }
}

#[derive(Debug, Clone)]
pub struct Input<'document> {
    pub at: Site,
    pub destination: Destination<'document>,
    pub content: Content<'document>,
}

impl<'document> Input<'document> {
    pub(crate) fn read(document: &Document, at: Option<Site>, destination: Destination<'document>, content: Validated<Content<'document>, Refusal>) -> Validated<Self, Refusal> {
        match content {
            Validated::Good(content) => {
                let at = at.unwrap_or_else(|| content.at.clone());
                let private = destination.publication().filter(|_| !content.is_public()).map(str::to_owned);
                let unfit = private.or_else(|| destination.unreadable(content.integer()?));
                match unfit.or_else(|| content.fields().find_map(|field| destination.unbuildable(document, field))) {
                    Some(reason) => Validated::fail(at.refuse(reason)),
                    None => Validated::Good(Self { at, destination, content }),
                }
            }
            Validated::Fail(refusals) => Validated::Fail(refusals),
        }
    }

    #[must_use]
    pub fn name(&self) -> String { self.destination.to_string() }
}

// --- [PROGRAMS]

#[derive(Debug, Clone)]
pub struct Program<'document> {
    pub address: Address,
    pub at: Site,
    pub kind: ProgramKind<'document>,
    pub inputs: Vec<Input<'document>>,
}

#[expect(clippy::module_name_repetitions, reason = "`Kind` is the kind of an address where readers import both")]
#[derive(Debug, Clone, Copy)]
pub enum ProgramKind<'document> {
    Process(&'document App, &'document Name, &'document Process),
    Container(&'document Container),
    Daemon(&'document Daemon),
    Command(&'document App),
    Build(&'document App),
}

struct Wait {
    earlier: Address,
    at: Option<Site>,
}

impl<'document> Program<'document> {
    // --- [INPUTS]

    pub fn fields(&self) -> impl Iterator<Item = Field<'document>> { self.inputs.iter().flat_map(|input| input.content.fields()) }

    pub fn connections(&self) -> impl Iterator<Item = (&'document App, &'document Key)> {
        self.fields().filter_map(|field| if let Supplier::Connection { app, key, .. } = field.supplier { Some((app, key)) } else { None })
    }

    pub fn secrets(&self) -> impl Iterator<Item = (&VariableName, Address)> {
        self.inputs.iter().flat_map(|input| {
            let reader = input.destination.subject().unwrap_or_else(|| self.address.clone());
            input.content.secrets().map(move |name| (name, reader.clone()))
        })
    }

    #[must_use]
    pub fn setting(&self, key: &Key) -> Option<&Content<'document>> {
        self.inputs.iter().find(|input| matches!(input.destination, Destination::Setting(_, setting) if setting == key)).map(|input| &input.content)
    }

    #[must_use]
    pub const fn is_run(&self) -> bool { matches!(self.kind, ProgramKind::Process(..) | ProgramKind::Container(_) | ProgramKind::Daemon(_)) }

    pub fn mounts(&self) -> impl Iterator<Item = (Site, &'document Id<{ Kind::Volume }>)> + use<'document> {
        let mounts = match self.kind {
            ProgramKind::Process(_, _, Process { mounts, .. }) | ProgramKind::Container(Container { mounts, .. }) => Some(mounts),
            ProgramKind::Daemon(_) | ProgramKind::Command(_) | ProgramKind::Build(_) => None,
        };
        let at = self.at.key("mounts");
        mounts.into_iter().flatten().map(move |(path, volume)| (at.key(path), volume))
    }

    // --- [ORDER]

    fn after(&self, document: &'document Document) -> impl Iterator<Item = (&'document Address, Result<Address, String>)> + use<'document> {
        let after = match self.kind {
            ProgramKind::Process(_, _, Process { after, .. }) | ProgramKind::Container(Container { after, .. }) | ProgramKind::Daemon(Daemon { after, .. }) => Some(after),
            ProgramKind::Command(_) | ProgramKind::Build(_) => None,
        };
        after.into_iter().flatten().map(|stated| (stated, document.awaited(stated)))
    }

    fn is_deferred(&self) -> bool {
        match self.kind {
            ProgramKind::Process(_, _, process) => process.run.is_deferred(),
            ProgramKind::Container(container) => container.run == Run::Manual,
            ProgramKind::Daemon(daemon) => daemon.schedule.is_some(),
            ProgramKind::Command(_) | ProgramKind::Build(_) => true,
        }
    }

    fn scope(&self) -> Option<Scope> { if let ProgramKind::Daemon(daemon) = self.kind { Some(daemon.scope_at(&self.at)) } else { None } }

    fn waits(&self, evaluation: &Evaluation<'document>) -> Vec<Wait> {
        let after = self.after(evaluation.view.document).filter_map(|(_, earlier)| Some(Wait { earlier: earlier.ok()?, at: Some(self.at.key("after")) }));
        let ProgramKind::Process(app, name, _) = self.kind else { return after.collect() };
        let tasks = app.processes().filter(|(_, process)| process.run.is_task() && !process.run.is_deferred()).map(|(task, _)| task);
        let prepared = tasks.take_while(|task| *task != name).map(|task| Wait { earlier: Address::from(&app.id).child(Segment::Process(task.clone())), at: None });
        after.chain(self.calls(evaluation, app)).chain(prepared).collect()
    }

    fn calls(&self, evaluation: &Evaluation<'document>, app: &'document App) -> impl Iterator<Item = Wait> {
        let requests = match app.source {
            Source::Files(_) => None,
            Source::Base(_) | Source::Dockerfile(_) | Source::Image(_) => Some(&app.resources),
        };
        let own = requests.into_iter().flatten().filter(move |(key, _)| evaluation.view.binding(app, key).is_none());
        let called = own.filter_map(|(key, request)| Some((key, request.try_as_process_ref()?)));
        let answered = called.filter(move |(_, target)| evaluation.view.document.app(target.app.name()).is_some_and(|other| other.served(&target.process).is_ok()));
        let is_alone = app.processes().nth(1).is_none();
        answered.map(move |(key, target)| Wait { earlier: Address::from(target), at: Some(app.request_site(key)) }).filter(move |wait| is_alone || wait.earlier != self.address)
    }
}

impl Document {
    fn binds_endpoint(&self, app: &App, key: &Key) -> bool {
        let mut overrides = iter::chain(&self.local.overrides, self.environments.iter().flat_map(|environment| &environment.overrides));
        overrides.any(|row| row.app == app.id && matches!(row.resources.get(key), Some(Binding::Endpoint(_))))
    }

    fn awaited(&self, stated: &Address) -> Result<Address, String> {
        let [Segment::App(name)] = stated.segments() else { return Ok(stated.clone()) };
        let app = self.app(name).ok_or_else(|| "is not declared".to_owned())?;
        let only = app.processes().exactly_one().map(|(process, _)| stated.child(Segment::Process(process.clone())));
        only.map_err(|several| format!("has the processes {}. Name the one to wait for", several.map(|(process, _)| format!("`{process}`")).join(", ")))
    }
}

impl Evaluation<'_> {
    pub(crate) fn waits(&self) -> Vec<(Address, Address)> {
        let running = self.running().map(|program| &program.address).collect::<BTreeSet<_>>();
        let waits = self.running().flat_map(|program| program.waits(self).into_iter().map(move |Wait { earlier, .. }| (program.address.clone(), earlier)));
        waits.filter(|(_, earlier)| running.contains(earlier)).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check<'view, 'document: 'view>(evaluations: impl Iterator<Item = &'view Evaluation<'document>> + Clone) -> Vec<Refusal> {
    let declared = evaluations.clone().flat_map(Evaluation::running).map(|program| &program.address).collect::<BTreeSet<_>>();
    evaluations.flat_map(|evaluation| check_order(evaluation, &declared)).collect()
}

fn check_order(evaluation: &Evaluation<'_>, declared: &BTreeSet<&Address>) -> Vec<Refusal> {
    let running = evaluation.running().map(|program| (&program.address, program)).collect::<BTreeMap<_, _>>();
    let waits = evaluation.running().flat_map(|program| program.waits(evaluation).into_iter().map(move |Wait { earlier, at }| (program.address.clone(), earlier, at))).collect_vec();
    evaluation.running().flat_map(|program| unready(evaluation, program, &running, declared)).chain(circular(&waits, "waits for")).collect()
}

fn unready(evaluation: &Evaluation<'_>, program: &Program<'_>, running: &BTreeMap<&Address, &Program<'_>>, declared: &BTreeSet<&Address>) -> Vec<Refusal> {
    let refused = program.after(evaluation.view.document).filter_map(|(stated, earlier)| {
        let reason = match earlier.map(|earlier| (running.get(&earlier), declared.contains(&earlier))) {
            Err(reason) => reason,
            Ok((None, false)) => "is not declared".to_owned(),
            Ok((None, true)) if matches!(program.kind, ProgramKind::Process(..)) => return None,
            Ok((None, true)) => format!("{} does not run. Declare it there too, or leave it out of `after`", evaluation.site.subject),
            Ok((Some(other), _)) if other.is_deferred() => "runs on a schedule or on request and is never ready".to_owned(),
            Ok((Some(other), _)) => {
                let (scope, separate) = program.scope().zip(other.scope()).filter(|(scope, separate)| scope != separate)?;
                format!("runs in the `{separate}` scope. The service manager of the `{scope}` scope does not wait for that one, so state one `scope` for both")
            }
        };
        Some(program.at.key("after").refuse(format!("`{}` starts after `{stated}`, which {reason}", program.address)))
    });
    refused.collect()
}
