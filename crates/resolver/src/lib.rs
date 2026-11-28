#![feature(default_field_values, deref_patterns, type_changing_struct_update)]

use core::iter;

use nonempty_collections::NEVec;
use zirbana_catalog::Member;
use zirbana_document::{Container, Daemon, Document};
use zirbana_types::{Os, ProcessReference, Refusal, Restart, Scope, Start, Subject, repeated};

use crate::instances::landed;
use crate::keep::kept;
use crate::shares::requested;

// --- [TYPES] ---------------------------------------------------------------------------

pub type Keep = zirbana_types::Keep<Start, Restart>;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Resources<M = (), P = Member> {
    pub containers: Vec<Container<Keep, M>>,
    pub daemons: Vec<Daemon<Keep, Scope, M>>,
    pub instances: Vec<Instance<P>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn resolved(document: &Document, system: Os) -> Result<Resources, NEVec<Refusal>> {
    let (containers, daemons, held) = kept(&document.local.containers, &document.local.daemons, system, Scope::User, |_| Ok(()));
    let (shares, asked) = requested(&document.apps);
    let (found, served) = landed(shares, &[], &[]);
    let instances = found.map(|((category, member), _, taken)| Instance { category, shares: taken, placed: member }).collect();
    let ported = document
        .apps
        .iter()
        .flat_map(|app| app.processes.iter().filter_map(|(name, process)| Some((process.port?, Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() })))));
    let collided = repeated(ported).into_iter().map(|(port, by)| Refusal::Duplicate { subject: Subject::Port(port), by });
    let refused = iter::chain(held, asked).chain(served).chain(collided).collect();
    NEVec::try_from_vec(refused).map_or(Ok(Resources { containers, daemons, instances }), Err)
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

pub use instances::{Hosting, Instance, Placed};
pub use placement::{Placement, Routed, placed};
pub use processes::Run;
pub use secrets::secrets;
pub use shares::{Home, Share, ShareKind, Work, spelled};
