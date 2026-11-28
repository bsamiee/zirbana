use core::num::NonZero;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bytesize::ByteSize;
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use serde::{Serialize, Serializer};
use shlex::{QuoteError, Quoter};
use zirbana_document::Target;
use zirbana_resolver::{Hosting, Placed, Placement, Resources, Routed, Run};
use zirbana_types::{Command, ProcessReference, Refusal, Restart, Scope, Secret, Size, Subject};

use crate::docker::guest::Guest;
use crate::docker::{self, Image, Steps};
use crate::supervisor;

// --- [TYPES] ---------------------------------------------------------------------------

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
    Route,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum Runs {
    Once,
    Continuously,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub enum Plan {
    Local(Local),
    Placed { placement: Placement, images: Vec<Image> },
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(local) => fmt::Display::fmt(&rows(local), f),
            Self::Placed { placement, images } => fmt::Display::fmt(&placed(placement, images), f),
        }
    }
}

impl Serialize for Plan {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        match self {
            Self::Local(local) => rows(local).serialize(serializer),
            Self::Placed { placement, images } => placed(placement, images).serialize(serializer),
        }
    }
}

#[derive(Debug)]
pub struct Local<C = Option<Steps>> {
    pub guest: Option<Guest>,
    pub restarted: Vec<String>,
    pub install: Vec<Install>,
    pub containers: C,
    pub daemons: Vec<supervisor::Change>,
}

impl<C> fmt::Display for Local<C>
where for<'local> &'local C: Into<Option<&'local Steps>>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Display::fmt(&rows(self), f) }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Install {
    pub version: String,
    pub differs: bool,
    pub timer: supervisor::Change,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Row<'plan> {
    thing: Thing,
    name: Cow<'plan, str>,
    #[serde(flatten)]
    said: Said<'plan>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
enum Said<'plan> {
    #[display("{_0}")]
    Change(Act),
    #[display("on {_0}")]
    On(&'plan str),
    #[display("at {_0}")]
    At(String),
    #[display("to {_0}")]
    To(Cow<'plan, str>),
    #[serde(untagged)]
    #[display("{_0}")]
    Copies(Copies<'plan>),
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Copies<'plan> {
    on: BTreeMap<&'plan str, NonZero<usize>>,
    entry: Option<&'plan Command>,
    runs: Runs,
    memory: Option<NonZero<u64>>,
    cpus: Option<NonZero<u16>>,
    gpus: Option<NonZero<u16>>,
}

impl fmt::Display for Copies<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { on, entry, runs, memory, cpus, gpus } = self;
        write!(f, "on {}", on.iter().format_with(", ", |(machine, copies), line| line(&format_args!("{machine} ({copies})"))))?;
        match entry {
            Some(words) => {
                #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error_source, reason = "A quoter that allows NUL joins every word, so its one failure never reaches `fmt`"))]
                let line = Quoter::new().allow_nul(true).join(words.iter().map(String::as_str)).map_err(|_: QuoteError| fmt::Error)?;
                write!(f, ", running `{line}` {runs}")?;
            }
            None => write!(f, ", running its base's entry {runs}")?,
        }
        let needs = [memory.map(|bytes| format!("memory {}", ByteSize(bytes.get()))), cpus.map(|count| format!("cpus {count}")), gpus.map(|count| format!("gpus {count}"))];
        let needs = needs.into_iter().flatten().collect::<Vec<_>>();
        match &needs {
            [] => Ok(()),
            [_, ..] => write!(f, ", with {}", needs.iter().format(", ")),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Rows<'plan> {
    Local { guest: Option<Act>, restarted: Vec<Row<'plan>>, engine: Vec<Row<'plan>>, containers: Option<Vec<Row<'plan>>>, daemons: Vec<Row<'plan>> },
    Placed { placed: Vec<Row<'plan>>, routes: Vec<Row<'plan>> },
}

impl fmt::Display for Rows<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let line = |out: &mut fmt::Formatter<'_>, Row { thing, name, said }: &Row<'_>| writeln!(out, "{thing} {name}: {said}");
        match self {
            Self::Local { guest, restarted, engine, containers, daemons } => {
                if let Some(change) = guest {
                    writeln!(f, "guest: {change}")?;
                }
                iter::chain(restarted, engine).try_for_each(|row| line(f, row))?;
                match containers {
                    Some(stepped) => stepped.iter().try_for_each(|row| line(f, row))?,
                    None => writeln!(f, "containers: planned once Docker answers")?,
                }
                daemons.iter().try_for_each(|row| line(f, row))
            }
            Self::Placed { placed, routes } => iter::chain(placed, routes).try_for_each(|row| line(f, row)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

pub fn unheld(wanted: BTreeMap<Secret, Subject>, held: &BTreeSet<String>, within: &Subject) -> Result<(), NEVec<Refusal>> {
    let holds = |secret: &Secret| match secret {
        Secret::Named(name) => held.contains(name),
        Secret::Credential(sets) => sets.iter().any(|set| set.iter().all(|name| held.contains(*name))),
    };
    let refused = wanted.into_iter().filter(|(secret, _)| !holds(secret));
    let refused = refused.map(|(secret, reader)| Refusal::Unresolved { subject: reader, names: Subject::Secret(secret), within: Box::new(within.clone()) });
    NEVec::try_from_vec(refused.collect()).map_or(Ok(()), Err)
}

fn rows<'local, C>(local: &'local Local<C>) -> Rows<'local>
where for<'any> &'any C: Into<Option<&'any Steps>> {
    let Local { guest, restarted, install, containers, daemons } = local;
    let row = |thing, name: &'local str, said| Row { thing, name: Cow::Borrowed(name), said };
    let engine = install.iter().flat_map(|Install { version, differs, timer }| {
        let copied = if *differs { Act::Write } else { Act::Unchanged };
        let copy = Row { thing: Thing::Engine, name: Cow::Owned(format!("{version} {}", timer.scope)), said: Said::Change(copied) };
        [copy, row(Thing::Timer, &timer.name, Said::Change((&timer.act).into()))]
    });
    let engine = engine.collect();
    let guest = guest.as_ref().map(|guest| match guest {
        Guest::Made { running: _, edits: Some(_) } => Act::Restart,
        Guest::Made { running: true, edits: None } => Act::Unchanged,
        Guest::Make | Guest::Made { running: false, edits: None } => Act::Start,
    });
    let restarted = restarted.iter().map(|name| row(Thing::Container, name, Said::Change(Act::Restart))).collect();
    let changed = |change: &'local docker::Change| {
        let (thing, name, act) = match change {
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
        Row { thing, name, said: Said::Change(act) }
    };
    let stepped: Option<&'local Steps> = containers.into();
    let planned = stepped.map(|Steps { prepared, waves, cleared }| iter::chain(prepared, waves.iter().flatten()).chain(cleared).map(changed).collect());
    let daemons = daemons.iter().map(|supervisor::Change { name, scope: _, act, upload: _, ready: _ }| row(Thing::Daemon, name, Said::Change(act.into()))).collect();
    Rows::Local { guest, restarted, engine, containers: planned, daemons }
}

fn placed<'plan>(placement: &'plan Placement, images: &'plan [Image]) -> Rows<'plan> {
    let Placement { resources: Resources { containers, daemons, instances }, processes, routes } = placement;
    let dotted = |ProcessReference { app, process }: &ProcessReference| format!("{}.{process}", app.name);
    let containers = containers.iter().map(|container| (Thing::Container, Cow::Borrowed(container.id.name.as_ref()), Said::On(container.on.name.as_ref())));
    let daemons = daemons.iter().map(|daemon| (Thing::Daemon, Cow::Borrowed(daemon.id.name.as_ref()), Said::On(daemon.on.name.as_ref())));
    let instances = instances.iter().map(|instance| {
        let Placed { id, form, major: _, r#move: _ } = &instance.placed;
        let name = match (id, form) {
            (Some(id), Hosting::Machine { member: _, on: _, keep: _ } | Hosting::Vendor(_)) => Cow::Borrowed(id.name.as_ref()),
            (None, Hosting::Machine { member, on: _, keep: _ }) => Cow::Owned(zirbana_catalog::instance(instance.category, *member)),
            (None, Hosting::Vendor(_)) => Cow::Owned(instance.category.to_string()),
        };
        let said = match form {
            Hosting::Machine { member: _, on, keep: _ } => Said::On(on.name.as_ref()),
            Hosting::Vendor(vendor) => Said::At(vendor.to_string()),
        };
        (Thing::Instance, name, said)
    });
    let processes = processes.iter().map(|Run { process, entry, memory, cpus, gpus, on, keep }| {
        let runs = match keep.restart {
            Restart::Never => Runs::Once,
            Restart::OnFailure | Restart::Always => Runs::Continuously,
        };
        let on = on.iter().map(|(machine, copies)| (machine.name.as_ref(), *copies)).collect();
        let copies = Copies { on, entry: entry.as_ref(), runs, memory: memory.map(|Size(bytes)| bytes), cpus: *cpus, gpus: *gpus };
        (Thing::Process, Cow::Owned(dotted(process)), Said::Copies(copies))
    });
    let routes = routes.iter().map(|Routed { zone, subdomain, route }| {
        let prefix = subdomain.iter().format_with("", |labels, write| write(&format_args!("{labels}.")));
        let address = format!("{prefix}{}{}", zone.domain, route.path.iter().format_with("", |path, write| write(&path.as_ref())));
        let to = match &route.target {
            Target::Process(process) => Cow::Owned(dotted(process)),
            Target::Container(container) => Cow::Owned(container.to_string()),
            Target::Identity => Cow::Borrowed("identity"),
        };
        Row { thing: Thing::Route, name: Cow::Owned(address), said: Said::To(to) }
    });
    let images = images.iter().map(|image| (Thing::Image, Cow::Owned(image.routes.iter().format(", ").to_string()), Said::At(image.digest.clone())));
    let placed = images.chain(containers).chain(daemons).chain(instances).chain(processes).map(|(thing, name, said)| Row { thing, name, said });
    Rows::Placed { placed: placed.sorted_unstable().collect(), routes: routes.sorted_unstable().collect() }
}
