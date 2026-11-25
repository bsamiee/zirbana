//! What a named environment wants of the backend's secret store.
//!
//! Each value its plan reads, by name, with the first thing that reads it (decisions 192 and 351, and `SHAPE.md` sections 03.1 and 03.6).

use core::iter;
use std::collections::BTreeMap;

use heck::AsShoutySnakeCase;
use zirbana_document::{App, Bucket, Capacity, Document, Environment, Network, Setting, Zone, variable};
use zirbana_providers::{backblaze, cloudflare, digitalocean, tailscale};
use zirbana_types::{Form as Vendor, Owner, Secret, Subject};

use crate::{Form, Placement};

/// Each secret of the backend's store a named environment reads, with the first thing that reads it, in the order a refusal names them.
///
/// It wants each `secret()` setting of each app with a process there, as the variable that setting reaches its code by (decision 351); the
/// credential of the backend's tailnet, and of each zone its environment or a route of it answers under; where it holds machines, the root key of
/// stored state, `ZIRBANA_ROOT_KEY`, and the credential of the backend's object storage form, which holds that state (decision 620, gap 04.2 03 of
/// `research/phase-07-plan.md`), a store on R2 wanting Cloudflare's API token, the one set its S3 key derives from; the key of each machine it owns,
/// `ZIRBANA_MACHINE_<NAME>_KEY`; and the credential of each vendor whose value the environment holds, or whose form an instance takes there
/// (decision 192). The backend's come before the environment's, so a zone names Cloudflare's credential before a backup on R2 does.
#[must_use]
pub fn secrets(document: &Document, environment: &Environment, placement: &Placement) -> BTreeMap<Secret, Subject> {
    let bucket = |bucket: &Bucket| match bucket {
        Bucket::Backblaze(_) => backblaze::CREDENTIAL,
        Bucket::Cloudflare(_) => cloudflare::CREDENTIAL,
    };
    let running = |app: &&App| placement.processes.iter().any(|run| run.process.app == app.id);
    let settings = document.apps.iter().filter(running).flat_map(|app| {
        app.settings
            .iter()
            .filter(|(_, setting)| matches!(setting, Setting::Secret))
            .map(|(key, _)| (Secret::Named(variable(key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })))
    });
    let network = document.network.iter().map(|Network::Tailscale| (Secret::Credential(tailscale::CREDENTIAL), Subject::Backend));
    let zones = iter::chain(&environment.zone, environment.routes.iter().filter_map(|route| route.zone.as_ref()));
    let zones = zones.map(|Zone::Cloudflare(zone)| (Secret::Credential(cloudflare::CREDENTIAL), Subject::from(&zone.id)));
    let credentials = document.forms.iter().filter(|_| !environment.machines.is_empty()).filter_map(|form| match form {
        Vendor::Backblaze => Some(Secret::Credential(backblaze::CREDENTIAL)),
        Vendor::Cloudflare => Some(Secret::Named(cloudflare::TOKEN.into())),
        Vendor::Doppler => None,
    });
    let root = (!environment.machines.is_empty()).then(|| Secret::Named("ZIRBANA_ROOT_KEY".into()));
    let state = iter::chain(root, credentials).map(|secret| (secret, Subject::Backend));
    let backend = network.chain(zones).chain(state);
    let machines = environment.machines.iter().map(|machine| match &machine.capacity {
        Capacity::Ssh(_) => (Secret::Named(format!("ZIRBANA_MACHINE_{}_KEY", AsShoutySnakeCase(machine.id.name.as_ref()))), Subject::from(&machine.id)),
        Capacity::Digitalocean(_) => (Secret::Credential(digitalocean::CREDENTIAL), Subject::from(&machine.id)),
    });
    let forms = placement.resources.instances.iter().filter_map(|instance| match instance.placed.form {
        Form::Vendor(Vendor::Backblaze) => Some(backblaze::CREDENTIAL),
        Form::Vendor(Vendor::Cloudflare) => Some(cloudflare::CREDENTIAL),
        Form::Vendor(Vendor::Doppler) | Form::Machine { member: _, on: _, keep: _ } => None,
    });
    let vendored = environment.backup.iter().map(bucket).chain(forms).map(|credential| (Secret::Credential(credential), Subject::from(&environment.id)));
    settings.chain(backend).chain(machines).chain(vendored).fold(BTreeMap::new(), |mut wanted, (secret, reader)| {
        wanted.entry(secret).or_insert(reader);
        wanted
    })
}
