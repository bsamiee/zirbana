use core::iter;
use std::collections::BTreeSet;

use nonempty_collections::NEVec;
use zirbana_document::literal;
use zirbana_document::application::{ROOT_KEY, Setting, app_secret, machine_key};
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::error::{Refusal, Subject};
use zirbana_document::identity::{Kind, Owner};
use zirbana_document::machine::Capacity;
use zirbana_document::secret::Secret;

use crate::instances::Hosting;
use crate::placement::Placement;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn access_secrets(document: &Document, environment: &Environment) -> BTreeSet<(Secret, Subject)> {
    let capacity = |capacity: &Capacity| capacity.credential().map(|sets| Secret::credential(capacity.credential_scope(), sets));
    let machines = environment.machines.iter().flat_map(|machine| {
        let login = machine.uses_ssh().then(|| Secret::Named(machine_key(&machine.id)));
        iter::chain(capacity(&machine.capacity), login).map(move |secret| (secret, Subject::from(&machine.id)))
    });
    let retired = environment.retire_machines.iter().filter_map(|retired| Some((capacity(&retired.capacity)?, Subject::from(&retired.machine))));
    let assets = environment.machine_assets.assets().filter_map(|asset| {
        let credential = asset.credential_scope()?;
        let scope = asset.scope()?;
        let machine = environment.machines.iter().find(|machine| machine.id == *scope)?;
        Some((Secret::credential(Some(credential), machine.capacity.credential()?), Subject::MachineAsset(asset.key())))
    });
    let state = document.state.as_ref().map(|_| (Secret::Named(literal!(VariableName, ROOT_KEY)), Subject::Backend));
    let zones = environment.zone.iter().chain(environment.routes.iter().filter_map(|route| route.zone.as_ref()));
    let zones = zones.filter_map(|zone| Some((Secret::credential(zone.credential_scope(), zone.credential()?), Subject::from(zone.id()))));
    machines.chain(retired).chain(assets).chain(state).chain(zones).collect()
}

#[must_use]
pub fn secrets<Machines, Processes>(document: &Document, environment: &Environment, placement: &Placement<Machines, Processes>) -> BTreeSet<(Secret, Subject)> {
    let overlay = document.network.iter().map(|network| (Secret::credential(network.credential_scope(), network.credential()), Subject::Backend));
    let networks = environment.networks.iter().filter_map(|network| {
        let provider = network.provider.as_ref()?;
        Some((Secret::credential(provider.credential_scope(), provider.credential()), Subject::from(&environment.id)))
    });
    let running = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
    let settings = document.apps.iter().filter(|app| running.contains(&app.id)).flat_map(|app| {
        app.settings
            .iter()
            .filter(|(_, setting)| matches!(setting, Setting::Secret))
            .map(|(key, _)| (Secret::Named(app_secret(&app.id, key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })))
    });
    let backup = environment.backup.iter().map(|bucket| (Secret::credential(bucket.credential_scope(), bucket.credential()), Subject::from(&environment.id)));
    let hosted = placement.resources.instances.iter().filter_map(|instance| match &instance.placed.form {
        Hosting::Vendor(vendor) => Some((Secret::credential(vendor.credential_scope(), vendor.credential()), Subject::Thing { kind: Kind::Instance, name: instance.name().clone() })),
        Hosting::Machine { member: _, on: _ } => None,
    });
    access_secrets(document, environment).into_iter().chain(overlay).chain(networks).chain(settings).chain(backup).chain(hosted).collect()
}

pub fn unheld(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, within: &Subject) -> Result<(), NEVec<Refusal>> {
    let refused = wanted.into_iter().filter(|(secret, _)| !secret.satisfied_by(&held));
    let refused = refused.map(|(secret, reader)| Refusal::Unresolved { subject: reader, names: Subject::Secret(secret), within: Box::new(within.clone()) });
    NEVec::try_from_vec(refused.collect()).map_or(Ok(()), Err)
}
