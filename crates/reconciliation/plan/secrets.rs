use core::iter;
use std::collections::BTreeSet;

use nonempty_collections::NEVec;
use zirbana_document::{Document, Environment, Kind, Owner, ROOT_KEY, Refusal, Secret, Setting, Subject, Zone, app_secret, literal, machine_key};

use crate::instances::Hosting;
use crate::placement::Placement;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn secrets(document: &Document, environment: &Environment, placement: &Placement) -> BTreeSet<(Secret, Subject)> {
    let zone = |zone: &Zone| Some((Secret::Credential(zone.credential()?), Subject::from(zone.id())));
    let network = document.network.iter().map(|network| Secret::Credential(network.credential()));
    let root = document.state.is_some().then(|| Secret::Named(literal!(VariableName, ROOT_KEY)));
    let backend = iter::chain(network, root).map(|secret| (secret, Subject::Backend));
    let running = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
    let settings = document.apps.iter().filter(|app| running.contains(&app.id)).flat_map(|app| {
        app.settings
            .iter()
            .filter(|(_, setting)| matches!(setting, Setting::Secret))
            .map(|(key, _)| (Secret::Named(app_secret(&app.id, key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })))
    });
    let machines = environment.machines.iter().flat_map(|machine| {
        let capacity = machine.capacity.credential().map(Secret::Credential);
        let login = machine.uses_ssh().then(|| Secret::Named(machine_key(&machine.id)));
        iter::chain(capacity, login).map(|secret| (secret, Subject::from(&machine.id)))
    });
    let backup = environment.backup.iter().map(|bucket| (Secret::Credential(bucket.credential()), Subject::from(&environment.id)));
    let hosted = placement.resources.instances.iter().filter_map(|instance| match &instance.placed.form {
        Hosting::Vendor(vendor) => Some((Secret::Credential(zirbana_document::hosted(vendor).credential), Subject::Thing { kind: Kind::Instance, name: instance.name().clone() })),
        Hosting::Machine { member: _, on: _ } => None,
    });
    let routed = environment.routes.iter().filter_map(|route| route.zone.as_ref().and_then(zone));
    let read = iter::chain(backend, settings).chain(environment.zone.iter().filter_map(zone)).chain(machines).chain(backup).chain(hosted).chain(routed);
    read.collect()
}

pub fn unheld(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, within: &Subject) -> Result<(), NEVec<Refusal>> {
    let holds = |secret: &Secret| match secret {
        Secret::Named(name) => held(name.as_ref()),
        Secret::Credential(sets) => sets.iter().any(|set| set.iter().copied().all(&held)),
    };
    let refused = wanted.into_iter().filter(|(secret, _)| !holds(secret));
    let refused = refused.map(|(secret, reader)| Refusal::Unresolved { subject: reader, names: Subject::Secret(secret), within: Box::new(within.clone()) });
    NEVec::try_from_vec(refused.collect()).map_or(Ok(()), Err)
}
