//! What one `plan` or `apply` does, and the text and the JSON `plan` prints of it.
//!
//! A plan of `local` holds four plans in the order `apply` carries them out: the engine's guest on a Mac, the engine's own copy and the `tend`
//! timer that runs it, the containers on its Docker, and the daemons under its supervisor (decisions 399, 424, 425, and 488). A plan of a named
//! environment holds what the resolver placed and where each thing runs, since no driver reaches a machine before the machine step.

use core::num::NonZero;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use itertools::Itertools as _;
use serde::{Serialize, Serializer};
use zirbana_document::Scope;
use zirbana_resolver::{Form, Placed, Placement, Resources, Run};

use crate::docker::{self, Steps};
use crate::guest::Guest;
use crate::supervisor;

/// One plan of one environment, as `plan` prints it and `apply` carries it out.
#[derive(Debug)]
#[expect(clippy::large_enum_variant, reason = "A command builds one plan and moves it once, so no collection or copy pays for the larger variant")]
pub enum Plan {
    /// `local` on this computer, each plan carried out once the one before it ends: what its guest needs on a Mac alone, with the name of each
    /// container running on its Docker that a planned restart stops (decision 515), what the engine installs of itself, the steps of its
    /// containers, none while their Docker does not answer, as a guest that needs a start, and the changes of its daemons.
    Local { guest: Option<Guest>, restarted: Vec<String>, install: Install, containers: Option<Steps>, daemons: Vec<supervisor::Change> },
    /// A named environment as the resolver placed it.
    Placed(Placement),
}

/// What `apply` of `local` installs of the engine on this computer before its containers and daemons (decision 488).
///
/// Its own copy of `version` is written where the copy on disk holds other bytes than the running engine, then the `tend` timer that runs that
/// copy takes its change.
#[derive(Debug, PartialEq, Eq)]
pub struct Install {
    pub version: String,
    pub differs: bool,
    pub timer: supervisor::Change,
}

/// The install of the engine of `version` under `scope`, from what a driver read of its host: user scope on this computer, and system scope on a
/// machine (decisions 251 and 488).
///
/// It takes whether the copy differs, the timer's name as `tend` gives it, the files `timer` renders, the bytes a driver read at those paths, and
/// whether the timer is loaded, none where no supervisor of its scope runs. The timer is then loaded where it is not, reloaded where it is and a file differs, written alone where a
/// file differs and no supervisor runs to load it, as on a Linux computer with no user manager (open row 195), and left as it is otherwise.
#[must_use]
pub fn installed(version: &str, differs: bool, scope: Scope, name: String, timer: BTreeMap<PathBuf, Vec<u8>>, held: &BTreeMap<PathBuf, Vec<u8>>, loaded: Option<bool>) -> Install {
    let differ = timer.iter().any(|(path, bytes)| held.get(path) != Some(bytes));
    let act = match (loaded, differ) {
        (Some(false), _) => supervisor::Act::Load(timer),
        (Some(true), true) => supervisor::Act::Reload(timer),
        (None, true) => supervisor::Act::Write(timer),
        (Some(true) | None, false) => supervisor::Act::Unchanged,
    };
    Install { version: version.to_owned(), differs, timer: supervisor::Change { name, scope, act, upload: None, ready: None } }
}

/// What a row names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum Thing {
    Engine,
    Timer,
    Image,
    Network,
    Volume,
    Container,
    Daemon,
    Instance,
    Process,
}

/// What a change does to the thing it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum Act {
    Start,
    Restart,
    Unchanged,
    Pull,
    Create,
    Recreate,
    Update,
    Remove,
    Load,
    Reload,
    Write,
}

/// A change of the supervisor's, a daemon's or the timer's, by what it does.
impl From<&supervisor::Act> for Act {
    fn from(value: &supervisor::Act) -> Self {
        match value {
            supervisor::Act::Load(_) => Self::Load,
            supervisor::Act::Reload(_) => Self::Reload,
            supervisor::Act::Write(_) => Self::Write,
            supervisor::Act::Unchanged => Self::Unchanged,
            supervisor::Act::Remove(_) => Self::Remove,
        }
    }
}

/// What a row says of its thing: the change a plan of `local` makes, or where a placed thing runs, on its machine, as a process's replicas on
/// each of its machines (decision 527), or at a vendor.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
enum Said<'plan> {
    #[display("{_0}")]
    Change(Act),
    #[display("on {_0}")]
    On(&'plan str),
    #[serde(rename = "on")]
    #[display("on {}", _0.iter().format_with(", ", |(machine, replicas), line| line(&format_args!("{machine} ({replicas})"))))]
    Spread(BTreeMap<&'plan str, NonZero<usize>>),
    #[display("at {_0}")]
    At(String),
}

/// One row as `plan` prints it: `<thing> <name>: <said>`, and as JSON an object of `thing`, `name`, and `change`, `on`, or `at`.
#[derive(Debug, Serialize)]
struct Row<'plan> {
    thing: Thing,
    name: Cow<'plan, str>,
    #[serde(flatten)]
    said: Said<'plan>,
}

/// The rows of a plan: of `local`, what its guest needs with each container its restart stops, the engine's copy and its timer, each change of
/// its containers in the order of their steps, and each change of its daemons; of a named environment, each container, daemon, instance, and
/// process it runs.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Rows<'plan> {
    Local { guest: Option<Act>, restarted: Vec<Row<'plan>>, engine: [Row<'plan>; 2], containers: Option<Vec<Row<'plan>>>, daemons: Vec<Row<'plan>> },
    Placed { placed: Vec<Row<'plan>> },
}

impl Plan {
    fn rows<'plan>(&'plan self) -> Rows<'plan> {
        let row = |thing, name: &'plan str, said| Row { thing, name: Cow::Borrowed(name), said };
        match self {
            Self::Local { guest, restarted, install: Install { version, differs, timer }, containers, daemons } => {
                let copied = if *differs { Act::Write } else { Act::Unchanged };
                let engine = [row(Thing::Engine, version, Said::Change(copied)), row(Thing::Timer, &timer.name, Said::Change((&timer.act).into()))];
                let guest = guest.as_ref().map(|guest| match guest {
                    Guest::Made { running: _, edits: Some(_) } => Act::Restart,
                    Guest::Made { running: true, edits: None } => Act::Unchanged,
                    Guest::Make | Guest::Made { running: false, edits: None } => Act::Start,
                });
                let restarted = restarted.iter().map(|name| row(Thing::Container, name, Said::Change(Act::Restart))).collect();
                let containers = containers.as_ref().map(|Steps { prepared, wanted, pooled, cleared }| {
                    // A pull is named by its routes in the order the driver tries them (decision 482).
                    let changed = |change: &'plan docker::Change| match change {
                        docker::Change::Pull(image) => (Thing::Image, Cow::Owned(image.routes.iter().format(", ").to_string()), Act::Pull),
                        docker::Change::CreateNetwork(network) => (Thing::Network, Cow::Borrowed(network.name.as_str()), Act::Create),
                        docker::Change::RemoveNetwork { name } => (Thing::Network, Cow::Borrowed(name.as_str()), Act::Remove),
                        docker::Change::CreateVolume { name, body: _ } => (Thing::Volume, Cow::Borrowed(name.as_str()), Act::Create),
                        docker::Change::Create(made) => (Thing::Container, Cow::Borrowed(made.name.as_str()), Act::Create),
                        docker::Change::Recreate(made) => (Thing::Container, Cow::Borrowed(made.name.as_str()), Act::Recreate),
                        docker::Change::Update { name, body: _ } => (Thing::Container, Cow::Borrowed(name.as_str()), Act::Update),
                        docker::Change::Unchanged { name } => (Thing::Container, Cow::Borrowed(name.as_str()), Act::Unchanged),
                        docker::Change::Remove { name } => (Thing::Container, Cow::Borrowed(name.as_str()), Act::Remove),
                    };
                    iter::chain(prepared, wanted).chain(pooled).chain(cleared).map(changed).map(|(thing, name, act)| Row { thing, name, said: Said::Change(act) }).collect()
                });
                let daemons = daemons.iter().map(|supervisor::Change { name, scope: _, act, upload: _, ready: _ }| row(Thing::Daemon, name, Said::Change(act.into())));
                Rows::Local { guest, restarted, engine, containers, daemons: daemons.collect() }
            }
            Self::Placed(Placement { resources: Resources { containers, daemons, instances }, processes, routes: _ }) => {
                let containers = containers.iter().map(|container| row(Thing::Container, container.id.name.as_ref(), Said::On(container.on.name.as_ref())));
                let daemons = daemons.iter().map(|daemon| row(Thing::Daemon, daemon.id.name.as_ref(), Said::On(daemon.on.name.as_ref())));
                // A writer's instance is named by its identity, a derived one on a machine by its member (decision 270), and a vendor's service,
                // which serves its category in place of a member (decision 169), by that category.
                let instances = instances.iter().map(|instance| {
                    let Placed { id, form } = &instance.placed;
                    let name = match (id, form) {
                        (Some(id), Form::Machine { member: _, on: _, keep: _ } | Form::Vendor(_)) => Cow::Borrowed(id.name.as_ref()),
                        (None, Form::Machine { member, on: _, keep: _ }) => Cow::Owned(zirbana_catalog::instance(instance.category, *member)),
                        (None, Form::Vendor(_)) => Cow::Owned(instance.category.to_string()),
                    };
                    let said = match form {
                        Form::Machine { member: _, on, keep: _ } => Said::On(on.name.as_ref()),
                        Form::Vendor(vendor) => Said::At(vendor.to_string()),
                    };
                    Row { thing: Thing::Instance, name, said }
                });
                let processes = processes.iter().map(|Run { process, on, keep: _ }| Row {
                    thing: Thing::Process,
                    name: Cow::Owned(format!("{}.{}", process.app.name, process.process)),
                    said: Said::Spread(on.iter().map(|(machine, replicas)| (machine.name.as_ref(), *replicas)).collect()),
                });
                // No order of the resolver's is stated, so the rows take the order of their things, then of their names, then of where each runs, as
                // the reverse proxy of each of two machines.
                let mut placed = containers.chain(daemons).chain(instances).chain(processes).collect::<Vec<_>>();
                placed.sort_by(|one, other| (one.thing, &one.name, &one.said).cmp(&(other.thing, &other.name, &other.said)));
                Rows::Placed { placed }
            }
        }
    }
}

/// One line per row, `<thing> <name>: <said>`: of `local`, `guest: <change>` first with a row of each container its restart stops, then the
/// engine's two rows, and a line in place of the containers while their Docker does not answer.
impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let line = |out: &mut fmt::Formatter<'_>, Row { thing, name, said }: &Row<'_>| writeln!(out, "{thing} {name}: {said}");
        match self.rows() {
            Rows::Local { guest, restarted, engine, containers, daemons } => {
                if let Some(change) = guest {
                    writeln!(f, "guest: {change}")?;
                }
                iter::chain(&restarted, &engine).try_for_each(|row| line(f, row))?;
                if containers.is_none() {
                    writeln!(f, "containers: planned once Docker answers")?;
                }
                containers.iter().flatten().chain(&daemons).try_for_each(|row| line(f, row))
            }
            Rows::Placed { placed } => placed.iter().try_for_each(|row| line(f, row)),
        }
    }
}

/// The same rows as JSON: of `local`, an object of `guest`, `restarted`, `engine`, `containers`, and `daemons`, `null` for a guest of no Mac and
/// for containers no plan reached; of a named environment, an object of `placed`.
impl Serialize for Plan {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        self.rows().serialize(serializer)
    }
}
