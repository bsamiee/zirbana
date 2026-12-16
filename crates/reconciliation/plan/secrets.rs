use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use zirbana_document::{
    Bucket, Capacity, Document, Environment, Network, Owner, ROOT_KEY, Refusal, Secret, Setting, Subject, VariableName, Zone, backblaze, cloudflare, digitalocean, literal, machine_key, tailscale,
};

use crate::instances::Hosting;
use crate::placement::Placement;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn secrets(document: &Document, environment: &Environment, placement: &Placement) -> BTreeMap<Secret, Subject> {
    let zone = |Zone::Cloudflare(zone): &Zone| (Secret::Credential(cloudflare::CREDENTIAL), Subject::from(&zone.id));
    let network = document.network.iter().map(|Network::Tailscale| Secret::Credential(tailscale::CREDENTIAL));
    let root = document.environments.iter().any(|held| !held.machines.is_empty()).then(|| Secret::Named(literal!(VariableName, ROOT_KEY)));
    let backend = iter::chain(network, root).map(|secret| (secret, Subject::Backend));
    let running = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
    let settings = document.apps.iter().filter(|app| running.contains(&app.id)).flat_map(|app| {
        app.settings
            .iter()
            .filter(|(_, setting)| matches!(setting, Setting::Secret))
            .map(|(key, _)| (Secret::Named(VariableName::from(key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })))
    });
    let machines = environment.machines.iter().map(|machine| {
        let secret = match &machine.capacity {
            Capacity::Ssh(_) => Secret::Named(machine_key(&machine.id)),
            Capacity::Digitalocean(_) => Secret::Credential(digitalocean::CREDENTIAL),
        };
        (secret, Subject::from(&machine.id))
    });
    let backup = environment.backup.iter().map(|bucket| match bucket {
        Bucket::Backblaze(_) => Secret::Credential(backblaze::CREDENTIAL),
        Bucket::Cloudflare(_) => Secret::Credential(cloudflare::CREDENTIAL),
    });
    let hosted = placement.resources.instances.iter().filter_map(|instance| match &instance.placed.form {
        Hosting::Vendor(vendor) => Some(Secret::Credential(zirbana_document::hosted(*vendor).credential)),
        Hosting::Machine { member: _, on: _ } => None,
    });
    let vendored = iter::chain(backup, hosted).map(|secret| (secret, Subject::from(&environment.id)));
    let routed = environment.routes.iter().filter_map(|route| route.zone.as_ref()).map(zone);
    let read = iter::chain(backend, settings).chain(environment.zone.iter().map(zone)).chain(machines).chain(vendored).chain(routed);
    read.fold(BTreeMap::new(), |mut wanted, (secret, reader)| {
        wanted.entry(secret).or_insert(reader);
        wanted
    })
}

pub fn unheld(wanted: BTreeMap<Secret, Subject>, held: &BTreeSet<String>, within: &Subject) -> Result<(), NEVec<Refusal>> {
    let present = |&name: &&str| held.contains(name);
    let holds = |secret: &Secret| match secret {
        Secret::Named(name) => held.contains(name.as_ref()),
        Secret::Credential(sets) => sets.iter().any(|set| set.iter().all(present)),
    };
    let refused = wanted.into_iter().filter(|(secret, _)| !holds(secret));
    let refused = refused.map(|(secret, reader)| Refusal::Unresolved { subject: reader, names: Subject::Secret(secret), within: Box::new(within.clone()) });
    NEVec::try_from_vec(refused.collect()).map_or(Ok(()), Err)
}
