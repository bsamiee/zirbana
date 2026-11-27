use core::num::NonZero;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use itertools::Itertools as _;
use serde::{Serialize, Serializer};
use zirbana_resolver::{Form, Placed, Placement, Resources, Run};
use zirbana_types::Scope;

use crate::docker::{self, Steps};
use crate::guest::Guest;
use crate::supervisor;

#[derive(Debug)]
#[expect(clippy::large_enum_variant, reason = "A command builds one plan and moves it once, so no collection or copy pays for the larger variant")]
pub enum Plan {
    Local { guest: Option<Guest>, restarted: Vec<String>, install: Install, containers: Option<Steps>, daemons: Vec<supervisor::Change> },
    Placed(Placement),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Install {
    pub version: String,
    pub differs: bool,
    pub timer: supervisor::Change,
}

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

#[derive(Debug, Serialize)]
struct Row<'plan> {
    thing: Thing,
    name: Cow<'plan, str>,
    #[serde(flatten)]
    said: Said<'plan>,
}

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
                let instances = instances.iter().map(|instance| {
                    let Placed { id, form, major: _, r#move: _ } = &instance.placed;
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
                let processes = processes.iter().map(|Run { process, entry: _, memory: _, cpus: _, gpus: _, on, keep: _ }| Row {
                    thing: Thing::Process,
                    name: Cow::Owned(format!("{}.{}", process.app.name, process.process)),
                    said: Said::Spread(on.iter().map(|(machine, replicas)| (machine.name.as_ref(), *replicas)).collect()),
                });
                let mut placed = containers.chain(daemons).chain(instances).chain(processes).collect::<Vec<_>>();
                placed.sort_by(|one, other| (one.thing, &one.name, &one.said).cmp(&(other.thing, &other.name, &other.said)));
                Rows::Placed { placed }
            }
        }
    }
}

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

impl Serialize for Plan {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        self.rows().serialize(serializer)
    }
}
