//! `local` resolved on this computer.

use core::iter;
use std::collections::BTreeSet;

use nonempty_collections::{NEBTreeSet, NEVec};
use zirbana_document::{Document, Scope};
use zirbana_types::Supervisor::{Launchd, Systemd};
use zirbana_types::{ProcessReference, Refusal, Subject, grouped};

use crate::Resources;
use crate::parts::{Instance, landed, requested};
use crate::rules::kept;

/// Operating system of this computer, which decides the supervisor of its daemons.
#[derive(Debug, Clone, Copy)]
pub enum Os {
    Macos,
    Linux,
}

/// Resolves `local` on this computer, each field left out at its default and each request of an app a share of a derived instance.
///
/// Every refusal is joined: a value a supervisor cannot honor, an extension no instance can install, a name past its limit, and two processes that
/// state one port, since `exec` runs each on this computer, where one port holds one listener (decision 255).
pub fn resolved(document: &Document, system: Os) -> Result<Resources, NEVec<Refusal>> {
    let supervisor = match system {
        Os::Macos => Launchd,
        Os::Linux => Systemd,
    };
    let (containers, daemons) = document.local.as_ref().map_or((&[][..], &[][..]), |local| (&local.containers, &local.daemons));
    // A daemon of `local` runs under its user's supervisor unless it states the system's (DESIGN 08.3), and every thing on this computer.
    let (containers, daemons, mut refused) = kept(containers, daemons, supervisor, Scope::User, |on| Ok(on.cloned()));
    let (shares, requested) = requested(&document.apps);
    let instances = landed(shares, &[], &[], &[]).0.map(|((category, member), _, shares)| Instance { category, shares, placed: member }).collect();
    let ported = document
        .apps
        .iter()
        .flat_map(|app| app.processes.iter().filter_map(|(name, process)| Some((process.port?, Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() })))));
    let collided = grouped::<_, _, BTreeSet<_>>(ported.map(|(port, process)| (port, [process]))).into_iter();
    let collided = collided.filter_map(|(port, by)| NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1).map(|by| Refusal::Duplicate { subject: Subject::Port(port), by }));
    refused.extend(iter::chain(requested, collided));
    NEVec::try_from_vec(refused).map_or(Ok(Resources { containers, daemons, instances }), Err)
}
