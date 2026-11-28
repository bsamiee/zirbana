use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use zirbana_document::{Bucket, Capacity, Document, Environment, Network, ROOT_KEY, Setting, Zone, machine_key, variable};
use zirbana_providers::{backblaze, cloudflare, digitalocean, tailscale};
use zirbana_types::{Form, Owner, Secret, Subject};

use crate::instances::Hosting;
use crate::placement::Placement;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn secrets(document: &Document, environment: &Environment, placement: &Placement) -> BTreeMap<Secret, Subject> {
    let credential = |vendor: &Form| match vendor {
        Form::CloudflareR2 => Some(Secret::Credential(cloudflare::CREDENTIAL)),
        Form::DopplerProject => None,
    };
    let zone = |Zone::Cloudflare(zone): &Zone| (Secret::Credential(cloudflare::CREDENTIAL), Subject::from(&zone.id));
    let with_machines = document.environments.iter().any(|held| !held.machines.is_empty());
    let network = document.network.iter().map(|Network::Tailscale| Secret::Credential(tailscale::CREDENTIAL));
    let state = document.forms.iter().filter_map(credential).chain(iter::once(Secret::Named(ROOT_KEY.into()))).filter(|_| with_machines);
    let backend = iter::chain(network, state).map(|secret| (secret, Subject::Backend));
    let running = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
    let settings = document.apps.iter().filter(|app| running.contains(&app.id)).flat_map(|app| {
        app.settings
            .iter()
            .filter(|(_, setting)| matches!(setting, Setting::Secret))
            .map(|(key, _)| (Secret::Named(variable(key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })))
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
        Hosting::Vendor(vendor) => credential(vendor),
        Hosting::Machine { member: _, on: _, keep: _ } => None,
    });
    let vendored = iter::chain(backup, hosted).map(|secret| (secret, Subject::from(&environment.id)));
    let routed = environment.routes.iter().filter_map(|route| route.zone.as_ref()).map(zone);
    let read = iter::chain(backend, settings).chain(environment.zone.iter().map(zone)).chain(machines).chain(vendored).chain(routed);
    read.fold(BTreeMap::new(), |mut wanted, (secret, reader)| {
        wanted.entry(secret).or_insert(reader);
        wanted
    })
}
