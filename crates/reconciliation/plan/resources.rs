use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEVec, NonEmptyIterator};
use validated::Validated;
use zirbana_document::application::source::Source;
use zirbana_document::application::{App, Once, Process};
use zirbana_document::catalog::{Member, Routing, interface};
use zirbana_document::category::Served;
use zirbana_document::definition::Document;
use zirbana_document::environment::{Environment, Place};
use zirbana_document::error::{By, Field, Refusal, Subject, repeated};
use zirbana_document::host::Supervisor::Docker;
use zirbana_document::host::{Os, Scope};
use zirbana_document::identity::{Id, Kind, ProcessReference, Thing};
use zirbana_document::local::{Container, Daemon};
use zirbana_document::measure::Size;
use zirbana_document::names::Name;
use zirbana_document::process::{Keep, Probe, Ready, Restart, Start};

use crate::PlanError;
use crate::keep::{kept, supervised};
use crate::placement::{Candidates, landing, overrides};
use crate::services::{Instance, collisions, connection_copies, front, landed, requested};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources<M = (), P = Member> {
    pub containers: Vec<Container<Keep<Start, Restart, NonZero<u16>>, M>>,
    pub daemons: Vec<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope, M>>,
    pub instances: Vec<Instance<P>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resolved(document: &Document, system: Os) -> Result<Resources, NEVec<Refusal>> {
    let doubled = twice(Subject::Backend, Field::Forms, document.forms.iter().map(zirbana_document::provider::Form::serves));
    let (containers, daemons, held) = kept(&document.local.containers, &document.local.daemons, system, Scope::User, &Subject::Local, |_, _| Ok(()));
    let (shares, asked) = requested(&document.apps, &Subject::Local, |app| connection_copies(app.processes().map(|(_, process)| (&process.once, 1))));
    let members = twice(Subject::Local, Field::Members, overrides(&document.local.members).map(|(category, _)| Served::Category(category)));
    let (found, served) = landed(shares, &document.local.members, &[], &Subject::Local);
    let (mut instances, unnamed): (Vec<_>, Vec<_>) = found.map(|((category, member), _, _, taken)| Instance::new(None, category, taken, member)).partition_result();
    let unformed = instances.iter().filter(|instance| zirbana_document::catalog::form(instance.category, instance.placed).is_none()).flat_map(|instance| {
        instance.shares.iter().map(move |share| Refusal::Unhonored {
            subject: Subject::Owner(share.owner.clone()).into(),
            field: Field::Forms,
            by: By::Unformed(instance.placed.into()),
            within: Subject::Local.into(),
        })
    });
    let ported = document
        .apps
        .iter()
        .flat_map(|app| {
            app.processes.iter().filter_map(|(name, process)| {
                let port = process.port.filter(|_| !process.once.is_task())?;
                Some((port, Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() })))
            })
        });
    let ported = repeated(ported).into_iter().map(|(port, by)| Refusal::Duplicate { subject: Subject::Port(port), by });
    let processes = document.apps.iter().flat_map(|app| app.processes().filter_map(|(name, process)| resolve_run(app, name, process, Ok(()), &Subject::Local, Start::Manual).err())).flatten();
    let refused = iter::chain(doubled, members).chain(held).chain(asked).chain(served).chain(unnamed).chain(unformed).chain(ported).chain(processes);
    let fronted = instances
        .iter()
        .any(|instance| matches!(interface(instance.category).routing, Routing::Proxied) && zirbana_document::catalog::form(instance.category, instance.placed).is_some());
    let proxy = fronted.then(|| front(None, core::convert::identity)).transpose();
    let (proxy, unfitted) = proxy.map_or_else(|error| (None, Some(error)), |proxy| (proxy.flatten(), None));
    let refused = refused.chain(unfitted).collect::<Vec<_>>();
    instances.extend(proxy);
    let refused = refused.into_iter().chain(collisions(&instances, &Subject::Local)).collect();
    NEVec::try_from_vec(refused).map_or(Ok(Resources { containers, daemons, instances }), Err)
}

pub(crate) fn twice(subject: Subject, field: Field, served: impl Iterator<Item = Served>) -> impl Iterator<Item = Refusal> {
    let stated = served.sorted_unstable().dedup_with_count();
    stated.filter(|(count, _)| *count > 1).map(move |(_, each)| Refusal::Unhonored { subject: subject.clone().into(), field: field.clone(), by: By::Twice(each), within: Subject::Backend.into() })
}

// --- [WORKLOADS] -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run<Assignment = NEBTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>> {
    pub process: ProcessReference,
    pub entry: Option<NEVec<String>>,
    pub port: Option<NonZero<u16>>,
    pub published: Option<NonZero<u16>>,
    pub memory: Option<Size>,
    pub cpus: Option<NonZero<u16>>,
    pub gpus: Option<NonZero<u16>>,
    pub once: Once,
    pub on: Assignment,
    pub keep: Keep<Start, Restart, NonZero<u16>>,
}

impl<Assignment> Run<Assignment> {
    pub fn command(&self, source: &Source) -> Result<Option<NEVec<String>>, PlanError> {
        match (source, &self.entry) {
            (_, Some(entry)) => Ok(Some(entry.clone())),
            (Source::Files(_) | Source::Image(_), None) => Ok(None),
            (Source::Base(base), None) => base.default_entry().map(Some).ok_or_else(|| PlanError::Entry(self.process.clone())),
        }
    }
}

impl Run<()> {
    pub fn local(app: &App, name: &Name, process: &Process) -> Result<Self, PlanError> { resolve_run(app, name, process, Ok(()), &Subject::Local, Start::Manual).map_err(PlanError::Refused) }
}

fn resolve_run<A>(app: &App, name: &Name, process: &Process, on: Result<A, Refusal>, within: &Subject, start: Start) -> Result<Run<A>, NEVec<Refusal>> {
    let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
    let task = process.once.is_task();
    let port = app.serving_port(process);
    let (start, restart) = if task { (Start::Manual, Restart::Never) } else { (start, Restart::Always) };
    let ready = (!task)
        .then(|| {
            process.keep.ready.clone().or_else(|| {
                let target = app.source.default_port().and(port)?;
                Some(Ready::Probe { probe: Probe::Tcp(target), within: Ready::within() })
            })
        })
        .flatten();
    let keep = supervised(Docker, Keep { start, restart, ready, stop: process.keep.stop, .. }, port);
    let entry = (matches!(app.source, Source::Files(_)) && process.entry.is_some()).then_some((Field::Entry, By::FileServer));
    let ported = (task && process.port.is_some()).then_some((Field::Port, By::Task));
    let readiness = (task && process.keep.ready.is_some()).then_some((Field::Ready, By::Task));
    let refuse = |(field, by)| refusal(&reference, within, field, by);
    let refused = [entry, ported, readiness].into_iter().flatten().map(|fault| Err(refuse(fault))).collect::<Validated<Vec<()>, _>>();
    keep.map_err(|faults| faults.into_nonempty_iter().map(refuse).collect())
        .map3(refused, Validated::from(on), |keep, _, on| Run {
            process: reference,
            entry: process.entry.clone(),
            port,
            published: (!task).then_some(process.port).flatten(),
            memory: process.memory,
            cpus: process.cpus,
            gpus: process.gpus,
            once: process.once.clone(),
            on,
            keep,
        })
        .ok()
}

fn refusal(reference: &ProcessReference, within: &Subject, field: Field, by: By) -> Refusal {
    Refusal::Unhonored { subject: Subject::Process(reference.clone()).into(), field, by, within: within.clone().into() }
}

pub(crate) fn processes(environment: &Environment, placements: &BTreeMap<&Thing, Vec<&Place>>, here: &[&App]) -> (Vec<Run<Candidates>>, Vec<Refusal>) {
    let within = Subject::from(&environment.id);
    let (runs, faults): (Vec<_>, Vec<_>) =
        here.iter()
            .flat_map(|app| app.processes().map(move |(name, process)| (*app, name, process)))
            .map(|(app, name, process)| {
                let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
                let demand = landing(environment, placements.get(&Thing::Process(reference.clone())).and_then(|rows| rows.first().copied()), |field, by| refusal(&reference, &within, field, by))
                    .and_then(|on| match (process.once.is_task(), on.count()) {
                        (true, 2..) => Err(refusal(&reference, &within, Field::Replicas, By::Copies)),
                        _ => Ok(on),
                    });
                resolve_run(app, name, process, demand, &within, Start::Boot)
            })
            .partition_result();
    (runs, faults.into_iter().flatten().collect())
}
