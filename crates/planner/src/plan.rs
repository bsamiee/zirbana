use core::num::NonZero;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use bytesize::ByteSize;
use itertools::Itertools as _;
use serde::{Serialize, Serializer};
use shlex::{QuoteError, Quoter};
use zirbana_docker::{Guest, Steps};
use zirbana_document::{Command, ProcessReference, Restart, Size, Start, Target};
use zirbana_image::Image;
use zirbana_plan::{EngineHome, Hosting, Placed, Placement, Resources, Routed, Run};

use crate::supervisor::{self, State};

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
            supervisor::Act::Reload { files: _, within: _ } => Self::Reload,
            supervisor::Act::Write(_) => Self::Write,
            supervisor::Act::Unchanged => Self::Unchanged,
            supervisor::Act::Remove { paths: _, within: _ } => Self::Remove,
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
    pub acquisitions: Vec<Image>,
    pub containers: C,
    pub daemons: Vec<Vec<supervisor::Change>>,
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
pub fn installed(home: EngineHome<'_>, differs: bool, files: BTreeMap<PathBuf, supervisor::File>, held: &BTreeMap<PathBuf, Vec<u8>>, state: Option<State>) -> Install {
    let start = match home {
        EngineHome::User(_) => Start::Login,
        EngineHome::System => Start::Boot,
    };
    let act = supervisor::decided(start, state, false, files, held);
    let timer = supervisor::Change { name: supervisor::tend(home), scope: home.scope(), act, upload: None, ready: None };
    Install { version: env!("CARGO_PKG_VERSION").to_owned(), differs, timer }
}

fn rows<'local, C>(local: &'local Local<C>) -> Rows<'local>
where for<'any> &'any C: Into<Option<&'any Steps>> {
    let Local { guest, restarted, install, acquisitions, containers, daemons } = local;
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
    let changed = |change: &'local zirbana_docker::Change| {
        let (thing, name, act) = match change {
            zirbana_docker::Change::CreateNetwork(network) => (Thing::Network, Cow::Borrowed(network.name.as_str()), Act::Create),
            zirbana_docker::Change::RemoveNetwork { name } => (Thing::Network, Cow::Borrowed(name.as_str()), Act::Remove),
            zirbana_docker::Change::CreateVolume { name, body: _ } => (Thing::Volume, Cow::Borrowed(name.as_str()), Act::Create),
            zirbana_docker::Change::Create(made) => (Thing::Container, Cow::Borrowed(made.name.as_str()), Act::Create),
            zirbana_docker::Change::Recreate(made) => (Thing::Container, Cow::Borrowed(made.name.as_str()), Act::Recreate),
            zirbana_docker::Change::Update { name, body: _ } => (Thing::Container, Cow::Borrowed(name.as_str()), Act::Update),
            zirbana_docker::Change::Unchanged { name } => (Thing::Container, Cow::Borrowed(name.as_str()), Act::Unchanged),
            zirbana_docker::Change::Remove { name } => (Thing::Container, Cow::Borrowed(name.as_str()), Act::Remove),
        };
        Row { thing, name, said: Said::Change(act) }
    };
    let stepped: Option<&'local Steps> = containers.into();
    let acquired = acquisitions.iter().map(|image| Row { thing: Thing::Image, name: Cow::Owned(image.routes.iter().format(", ").to_string()), said: Said::Change(Act::Pull) });
    let planned = stepped.map(|Steps { prepared, waves, cleared }| acquired.chain(iter::chain(prepared, waves.iter().flatten()).chain(cleared).map(changed)).collect());
    let daemons = daemons.iter().flatten().map(|supervisor::Change { name, scope: _, act, upload: _, ready: _ }| row(Thing::Daemon, name, Said::Change(act.into()))).collect();
    Rows::Local { guest, restarted, engine, containers: planned, daemons }
}

fn placed<'plan>(placement: &'plan Placement, images: &'plan [Image]) -> Rows<'plan> {
    let Placement { resources: Resources { containers, daemons, instances }, processes, routes } = placement;
    let dotted = |ProcessReference { app, process }: &ProcessReference| format!("{}.{process}", app.name());
    let containers = containers.iter().map(|container| (Thing::Container, Cow::Borrowed(container.id.name().as_ref()), Said::On(container.on.name().as_ref())));
    let daemons = daemons.iter().map(|daemon| (Thing::Daemon, Cow::Borrowed(daemon.id.name().as_ref()), Said::On(daemon.on.name().as_ref())));
    let instances = instances.iter().map(|instance| {
        let Placed { id, form, major: _, r#move: _ } = &instance.placed;
        let name = match id {
            Some(id) => Cow::Borrowed(id.name().as_ref()),
            None => Cow::Owned(zirbana_document::instance(instance.category).to_string()),
        };
        let said = match form {
            Hosting::Machine { member: _, on } => Said::On(on.name().as_ref()),
            Hosting::Vendor(vendor) => Said::At(vendor.to_string()),
        };
        (Thing::Instance, name, said)
    });
    let processes = processes.iter().map(|Run { process, entry, memory, cpus, gpus, on, keep }| {
        let runs = match keep.restart {
            Restart::Never => Runs::Once,
            Restart::OnFailure | Restart::Always => Runs::Continuously,
        };
        let on = on.iter().map(|(machine, copies)| (machine.name().as_ref(), *copies)).collect();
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
    let images = images.iter().map(|image| (Thing::Image, Cow::Owned(image.routes.iter().format(", ").to_string()), Said::At(image.digest.to_string())));
    let placed = images.chain(containers).chain(daemons).chain(instances).chain(processes).map(|(thing, name, said)| Row { thing, name, said });
    Rows::Placed { placed: placed.sorted_unstable().collect(), routes: routes.sorted_unstable().collect() }
}
