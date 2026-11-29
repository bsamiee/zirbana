#![feature(default_field_values, deref_patterns, type_changing_struct_update)]

use core::iter;
use core::num::NonZero;

use nonempty_collections::NEVec;
use zirbana_catalog::{Member, Reach, interface};
use zirbana_document::{Container, Daemon, Document};
use zirbana_types::{By, Category, Field, Os, ProcessReference, Refusal, Restart, Scope, Served, Start, Subject, grouped, repeated};

use crate::instances::landed;
use crate::keep::kept;
use crate::shares::requested;

// --- [TYPES] ---------------------------------------------------------------------------

pub type Keep = zirbana_types::Keep<Start, Restart, NonZero<u16>>;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Resources<M = (), P = Member> {
    pub containers: Vec<Container<Keep, M>>,
    pub daemons: Vec<Daemon<Keep, Scope, M>>,
    pub instances: Vec<Instance<P>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resolved(document: &Document, system: Os) -> Result<Resources, NEVec<Refusal>> {
    let doubled = twice(Subject::Backend, Field::Forms, document.forms.iter().map(|form| zirbana_providers::serves(*form)));
    let (containers, daemons, held) = kept(&document.local.containers, &document.local.daemons, system, Scope::User, &Subject::Local, |_, _| Ok(()));
    let (shares, asked) = requested(&document.apps, &Subject::Local, |app| zirbana_document::processes(app).count());
    let (found, served) = landed(shares, &[], &[], &Subject::Local);
    let instances = found.map(|((category, member), _, taken)| Instance { category, shares: taken, placed: member }).collect::<Vec<_>>();
    let unformed = instances.iter().filter(|instance| zirbana_catalog::form(instance.category, instance.placed).is_none()).flat_map(|instance| {
        let by = By::Unformed(instance.placed.into());
        instance.shares.iter().map(move |share| Refusal::Unhonored { subject: Subject::Owner(share.owner.clone()).into(), field: Field::Forms, by, within: Subject::Local.into() })
    });
    let ported = document
        .apps
        .iter()
        .flat_map(|app| app.processes.iter().filter_map(|(name, process)| Some((process.port?, Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() })))));
    let collided = repeated(ported).into_iter().map(|(port, by)| Refusal::Duplicate { subject: Subject::Port(port), by });
    let refused = iter::chain(doubled, held).chain(asked).chain(served).chain(unformed).chain(collided).collect();
    let fronted = instances.iter().any(|instance| matches!(interface(instance.category).reach, Reach::Proxied));
    let (category, member) = interface(Category::ReverseProxy).instance;
    let proxy = fronted.then(|| Instance { category, shares: Vec::new(), placed: member });
    NEVec::try_from_vec(refused).map_or(Ok(Resources { containers, daemons, instances: iter::chain(instances, proxy).collect() }), Err)
}

pub(crate) fn twice(subject: Subject, field: Field, served: impl Iterator<Item = Served>) -> impl Iterator<Item = Refusal> {
    let stated = grouped::<_, _, Vec<_>>(served.map(|each| (each, [()])));
    stated.into_iter().filter(|(_, held)| held.len() > 1).map(move |(each, _)| Refusal::Unhonored {
        subject: subject.clone().into(),
        field: field.clone(),
        by: By::Twice(each),
        within: Subject::Backend.into(),
    })
}

pub(crate) fn split<T, R>(things: impl Iterator<Item = (Option<T>, Vec<R>)>) -> (Vec<T>, Vec<R>) {
    things.fold((Vec::new(), Vec::new()), |(mut kept, mut refused), (thing, refusals)| {
        kept.extend(thing);
        refused.extend(refusals);
        (kept, refused)
    })
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod instances;
mod keep;
mod placement;
mod processes;
mod secrets;
mod shares;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use instances::{Hosting, Instance, Placed, form};
pub use placement::{Placement, Routed, placed};
pub use processes::Run;
pub use secrets::secrets;
pub use shares::{Home, Share, ShareKind, Work, spelled};
