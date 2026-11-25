//! What one `plan` or `apply` does, and the text and the JSON `plan` prints of it.
//!
//! A plan of `local` holds three plans in the order `apply` carries them out: the engine's guest on a Mac, the containers on its Docker, and the
//! daemons under its supervisor (decisions 399, 424, and 425). A plan of a named environment holds what the resolver placed and where each thing
//! runs, since no driver reaches a machine before the machine step.

use core::{fmt, iter};
use std::borrow::Cow;

use itertools::Itertools as _;
use serde::{Serialize, Serializer};
use zirbana_resolver::{Form, Placed, Placement, Resources, Run};

use crate::colima::Guest;
use crate::docker::{self, Steps};
use crate::supervisor;

/// One plan of one environment, as `plan` prints it and `apply` carries it out.
#[derive(Debug)]
pub enum Plan {
    /// `local` on this computer, each plan carried out once the one before it ends: what its Colima guest needs on a Mac alone, the steps of its
    /// containers, none while their Docker does not answer, as a guest that needs a start or a replacement, and the changes of its daemons.
    Local { guest: Option<Guest>, containers: Option<Steps>, daemons: Vec<supervisor::Change> },
    /// A named environment as the resolver placed it.
    Placed(Placement),
}

/// What a row names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum Thing {
    Image,
    Network,
    Container,
    Daemon,
    Instance,
    Process,
}

/// What a change does to the thing it names.
#[derive(Debug, Clone, Copy, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum Act {
    Start,
    Restart,
    Replace,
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

/// What a row says of its thing: the change a plan of `local` makes, or where a placed thing runs, on machines or at a vendor.
#[derive(Debug, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
enum Said<'plan> {
    #[display("{_0}")]
    Change(Act),
    #[display("on {}", _0.iter().format(", "))]
    On(Vec<&'plan str>),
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

/// The rows of a plan: of `local`, what its guest needs, each change of its containers in the order of their steps, and each change of its
/// daemons; of a named environment, each container, daemon, instance, and process it runs.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Rows<'plan> {
    Local { guest: Option<Act>, containers: Option<Vec<Row<'plan>>>, daemons: Vec<Row<'plan>> },
    Placed { placed: Vec<Row<'plan>> },
}

impl Plan {
    fn rows<'plan>(&'plan self) -> Rows<'plan> {
        let row = |thing, name: &'plan str, said| Row { thing, name: Cow::Borrowed(name), said };
        match self {
            Self::Local { guest, containers, daemons } => {
                let guest = guest.map(|guest| match guest {
                    Guest::Start => Act::Start,
                    Guest::Unchanged => Act::Unchanged,
                    Guest::Restart => Act::Restart,
                    Guest::Replace => Act::Replace,
                });
                let containers = containers.as_ref().map(|Steps { prepared, wanted, cleared }| {
                    let changed = |change: &'plan docker::Change| match change {
                        docker::Change::Pull { image, digest: _ } => (Thing::Image, image.as_str(), Act::Pull),
                        docker::Change::CreateNetwork(network) => (Thing::Network, network.name.as_str(), Act::Create),
                        docker::Change::RemoveNetwork { name } => (Thing::Network, name.as_str(), Act::Remove),
                        docker::Change::Create(made) => (Thing::Container, made.name.as_str(), Act::Create),
                        docker::Change::Recreate(made) => (Thing::Container, made.name.as_str(), Act::Recreate),
                        docker::Change::Update { name, body: _ } => (Thing::Container, name.as_str(), Act::Update),
                        docker::Change::Unchanged { name } => (Thing::Container, name.as_str(), Act::Unchanged),
                        docker::Change::Remove { name } => (Thing::Container, name.as_str(), Act::Remove),
                    };
                    iter::chain(prepared, wanted).chain(cleared).map(changed).map(|(thing, name, act)| row(thing, name, Said::Change(act))).collect()
                });
                let daemons = daemons.iter().map(|supervisor::Change { name, scope: _, act }| {
                    let act = match act {
                        supervisor::Act::Load(_) => Act::Load,
                        supervisor::Act::Reload(_) => Act::Reload,
                        supervisor::Act::Write(_) => Act::Write,
                        supervisor::Act::Unchanged => Act::Unchanged,
                        supervisor::Act::Remove(_) => Act::Remove,
                    };
                    row(Thing::Daemon, name, Said::Change(act))
                });
                Rows::Local { guest, containers, daemons: daemons.collect() }
            }
            Self::Placed(Placement { resources: Resources { containers, daemons, instances }, processes, routes: _ }) => {
                let containers = containers.iter().map(|container| row(Thing::Container, container.id.name.as_ref(), Said::On(vec![container.on.name.as_ref()])));
                let daemons = daemons.iter().map(|daemon| row(Thing::Daemon, daemon.id.name.as_ref(), Said::On(vec![daemon.on.name.as_ref()])));
                // A writer's instance is named by its identity, and a derived one by its category.
                let instances = instances.iter().map(|instance| {
                    let Placed { id, form } = &instance.placed;
                    let name = id.as_ref().map_or_else(|| Cow::Owned(instance.category.to_string()), |id| Cow::Borrowed(id.name.as_ref()));
                    let said = match form {
                        Form::Machine { member: _, on, keep: _ } => Said::On(vec![on.name.as_ref()]),
                        Form::Vendor(vendor) => Said::At(vendor.to_string()),
                    };
                    Row { thing: Thing::Instance, name, said }
                });
                let processes = processes.iter().map(|Run { process, on, keep: _ }| Row {
                    thing: Thing::Process,
                    name: Cow::Owned(format!("{}.{}", process.app.name, process.process)),
                    said: Said::On(on.iter().map(|machine| machine.name.as_ref()).collect()),
                });
                // No order of the resolver's is stated, so the rows take the order of their things, then of their names.
                let mut placed = containers.chain(daemons).chain(instances).chain(processes).collect::<Vec<_>>();
                placed.sort_by(|one, other| (one.thing, &one.name).cmp(&(other.thing, &other.name)));
                Rows::Placed { placed }
            }
        }
    }
}

/// One line per row, `<thing> <name>: <said>`: of `local`, `guest: <change>` first, and a line in place of the containers while their Docker does
/// not answer.
impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let line = |out: &mut fmt::Formatter<'_>, Row { thing, name, said }: &Row<'_>| writeln!(out, "{thing} {name}: {said}");
        match self.rows() {
            Rows::Local { guest, containers, daemons } => {
                if let Some(change) = guest {
                    writeln!(f, "guest: {change}")?;
                }
                if containers.is_none() {
                    writeln!(f, "containers: planned once Docker answers")?;
                }
                containers.iter().flatten().chain(&daemons).try_for_each(|row| line(f, row))
            }
            Rows::Placed { placed } => placed.iter().try_for_each(|row| line(f, row)),
        }
    }
}

/// The same rows as JSON: of `local`, an object of `guest`, `containers`, and `daemons`, `null` for a guest of no Mac and for containers no plan
/// reached; of a named environment, an object of `placed`.
impl Serialize for Plan {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        self.rows().serialize(serializer)
    }
}
