use core::iter;

use nonempty_collections::NEVec;
use zirbana_document::{Document, Scope};
use zirbana_types::Supervisor::{Launchd, Systemd};
use zirbana_types::{Os, ProcessReference, Refusal, Subject, repeated};

use crate::Resources;
use crate::parts::{Instance, landed, requested};
use crate::rules::kept;

pub fn resolved(document: &Document, system: Os) -> Result<Resources, NEVec<Refusal>> {
    let supervisor = match system {
        Os::Macos => Launchd,
        Os::Linux => Systemd,
    };
    let (containers, daemons) = document.local.as_ref().map_or((&[][..], &[][..]), |local| (&local.containers, &local.daemons));
    let (containers, daemons, mut refused) = kept(containers, daemons, supervisor, Scope::User, |_| Ok(()));
    let (shares, requested) = requested(&document.apps);
    let instances = landed(shares, &[], &[]).0.map(|((category, member), _, shares)| Instance { category, shares, placed: member }).collect();
    let ported = document
        .apps
        .iter()
        .flat_map(|app| app.processes.iter().filter_map(|(name, process)| Some((process.port?, Subject::Process(ProcessReference { app: app.id.clone(), process: name.clone() })))));
    let collided = repeated(ported).into_iter().map(|(port, by)| Refusal::Duplicate { subject: Subject::Port(port), by });
    refused.extend(iter::chain(requested, collided));
    NEVec::try_from_vec(refused).map_or(Ok(Resources { containers, daemons, instances }), Err)
}
