//! What a named environment wants of the account's secret store.
//!
//! Each value its plan reads, by name, with the first thing that reads it (decisions 192 and 351, and `SHAPE.md` sections 03.1 and 03.6).

use std::collections::BTreeMap;

use heck::AsShoutySnakeCase;
use zirbana_document::{Account, App, Bucket, Capacity, Document, Environment, Network, Repository, Setting, Zone, variable};
use zirbana_providers::{backblaze, cloudflare, digitalocean, github, tailscale};
use zirbana_types::{Owner, Secret, Subject};

use crate::{Form, Placement};

/// Each secret of the account's store a named environment reads, with the first thing that reads it, in the order a refusal names them.
///
/// It wants each `secret()` setting of each app with a process there, as the variable that setting reaches its code by (decision 351); the key
/// of each machine it owns, `ZIRBANA_MACHINE_<NAME>_KEY`, and the root key of stored state, `ZIRBANA_ROOT_KEY`, where the account names a store
/// (gap 04.2 03 of `research/phase-07-plan.md`); and the credential of each vendor whose value the account or the environment holds, or whose
/// form an instance takes there (decision 192), a store on R2 wanting Cloudflare's API token, the one set its S3 key derives from. The
/// account's slots come before the environment's, so a zone names Cloudflare's credential before a backup on R2 does.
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
    let account = document.account.iter().flat_map(|Account { repository, zones, network, secrets: _, store }| {
        let repository = repository.iter().map(|Repository::Github(_)| (Secret::Credential(github::CREDENTIAL), Subject::Account));
        let zones = zones.iter().map(|Zone::Cloudflare(zone)| (Secret::Credential(cloudflare::CREDENTIAL), Subject::from(&zone.id)));
        let network = network.iter().map(|Network::Tailscale| (Secret::Credential(tailscale::CREDENTIAL), Subject::Account));
        let store = store.iter().flat_map(|store| {
            let credential = match store {
                Bucket::Backblaze(_) => Secret::Credential(backblaze::CREDENTIAL),
                Bucket::Cloudflare(_) => Secret::Named(cloudflare::TOKEN.into()),
            };
            [(Secret::Named("ZIRBANA_ROOT_KEY".into()), Subject::Account), (credential, Subject::Account)]
        });
        repository.chain(zones).chain(network).chain(store)
    });
    let machines = environment.machines.iter().map(|machine| match &machine.capacity {
        Capacity::Ssh(_) => (Secret::Named(format!("ZIRBANA_MACHINE_{}_KEY", AsShoutySnakeCase(machine.id.name.as_ref()))), Subject::from(&machine.id)),
        Capacity::Digitalocean(_) => (Secret::Credential(digitalocean::CREDENTIAL), Subject::from(&machine.id)),
    });
    let forms = placement.resources.instances.iter().filter_map(|instance| match instance.placed.form {
        Form::Vendor(zirbana_types::Form::Backblaze) => Some(backblaze::CREDENTIAL),
        Form::Vendor(zirbana_types::Form::Cloudflare) => Some(cloudflare::CREDENTIAL),
        Form::Machine { member: _, on: _, keep: _ } => None,
    });
    let vendored = environment.backup.iter().map(bucket).chain(forms).map(|credential| (Secret::Credential(credential), Subject::from(&environment.id)));
    settings.chain(account).chain(machines).chain(vendored).fold(BTreeMap::new(), |mut wanted, (secret, reader)| {
        wanted.entry(secret).or_insert(reader);
        wanted
    })
}
