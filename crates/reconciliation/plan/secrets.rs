use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use zirbana_document::application::{App, ROOT_KEY, Setting, app_secret, machine_key};
use zirbana_document::category::{Category, Served};
use zirbana_document::definition::Document;
use zirbana_document::dns::Zone;
use zirbana_document::environment::{Environment, On, Visibility};
use zirbana_document::error::{Refusal, Subject};
use zirbana_document::identity::{Kind, Owner};
use zirbana_document::literal;
use zirbana_document::machine::Capacity;
use zirbana_document::names::Name;
use zirbana_document::provider::{Form, cloudflare};
use zirbana_document::secret::Secret;

use crate::placement::Placement;
use crate::services::{Hosting, form};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Scope<'placement> {
    Access,
    Repair,
    Backup,
    Deploy(Vec<(&'placement Name, &'placement Form)>),
}

impl<'placement> Scope<'placement> {
    #[must_use]
    pub fn deploy<Machines, Processes>(placement: &'placement Placement<Machines, Processes>) -> Self {
        Self::Deploy(
            placement
                .resources
                .instances
                .iter()
                .filter_map(|instance| match &instance.placed.form {
                    Hosting::Vendor(form) => Some((instance.name(), form)),
                    Hosting::Machine { .. } => None,
                })
                .collect(),
        )
    }
}

#[must_use]
pub fn required(document: &Document, environment: &Environment, scope: Scope<'_>) -> BTreeSet<(Secret, Subject)> {
    let capacity = |capacity: &Capacity| capacity.credential().map(|sets| Secret::credential(capacity.credential_scope(), sets));
    let machines = environment.machines.iter().flat_map(|machine| {
        let login = machine.uses_ssh().then(|| Secret::Named(machine_key(&machine.id)));
        iter::chain(capacity(&machine.capacity), login).map(move |secret| (secret, Subject::from(&machine.id)))
    });
    let retired = environment.retire_machines.iter().filter_map(|retired| Some((capacity(&retired.capacity)?, Subject::from(&retired.machine))));
    let declarations = environment.machine_assets.assets().map(|asset| (asset.key(), asset)).collect::<BTreeMap<_, _>>();
    let machines_by_id = environment.machines.iter().map(|machine| (&machine.id, &machine.capacity)).collect::<BTreeMap<_, _>>();
    let assets = declarations.iter().filter_map(|(key, &asset)| {
        let mut visited = BTreeSet::new();
        let scoped = iter::successors(Some(asset), |asset| {
            let dependency = asset.dependency()?;
            (asset.scope().is_none() && visited.insert(dependency.clone())).then(|| declarations.get(&dependency).copied()).flatten()
        })
        .find(|asset| asset.scope().is_some())?;
        let machine = *machines_by_id.get(scoped.scope()?)?;
        let credential = scoped.credential_scope().or(machine.credential_scope());
        Some((Secret::credential(credential, machine.credential()?), Subject::MachineAsset(key.clone())))
    });
    let state = document
        .state
        .iter()
        .flat_map(|bucket| [(Secret::Named(literal!(VariableName, ROOT_KEY)), Subject::Backend), (Secret::credential(bucket.credential_scope(), bucket.credential()), Subject::Backend)]);
    let zones = environment.zone.iter().chain(environment.routes.iter().filter_map(|route| route.zone.as_ref()));
    let zones = zones.filter_map(|zone| Some((Secret::credential(zone.credential_scope(), zone.credential()?), Subject::from(zone.id()))));
    let edges = environment.routes.iter().filter_map(|route| match (route.visibility, route.edge.as_ref(), route.zone.as_ref().or(environment.zone.as_ref())) {
        (Visibility::Public, Some(cloudflare::Edge::Tunnel(tunnel)), Some(Zone::Cloudflare(zone))) => {
            Some((Secret::credential(tunnel.credential.as_ref().or(zone.credential.as_ref()), cloudflare::CREDENTIAL), Subject::from(&zone.id)))
        }
        _ => None,
    });
    let backup = matches!(scope, Scope::Backup | Scope::Deploy(_));
    let storage = environment.backup.iter().filter(|_| backup).map(|bucket| (Secret::credential(bucket.credential_scope(), bucket.credential()), Subject::from(&environment.id)));
    let mut wanted = machines.chain(retired).chain(assets).chain(state).chain(zones).chain(edges).chain(storage).collect::<BTreeSet<_>>();
    let vendor = |provider: &Form| Secret::credential(provider.credential_scope(), provider.credential());
    match scope {
        Scope::Access | Scope::Backup => return wanted,
        Scope::Repair => {
            let relational = Served::Category(Category::RelationalDatabase);
            let overrides = environment.place.iter().filter_map(|place| match &place.on {
                Some(On::Form(provider)) if provider.serves() == relational => Some(provider),
                _ => None,
            });
            wanted.extend(form(document, environment, relational).into_iter().chain(overrides).map(|provider| (vendor(provider), Subject::from(&environment.id))));
        }
        Scope::Deploy(forms) => {
            wanted.extend(document.apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|apps| apps.contains(&app.id))).flat_map(app_secrets));
            wanted.extend(forms.into_iter().map(|(name, provider)| (vendor(provider), Subject::Thing { kind: Kind::Instance, name: name.clone() })));
        }
    }
    let overlay = document.network.iter().map(|network| (Secret::credential(network.credential_scope(), network.credential()), Subject::Backend));
    let networks = environment.networks.iter().filter_map(|network| {
        let provider = network.provider.as_ref()?;
        Some((Secret::credential(provider.credential_scope(), provider.credential()), Subject::Network(network.name.clone())))
    });
    wanted.extend(overlay.chain(networks));
    wanted
}

fn app_secrets(app: &App) -> impl Iterator<Item = (Secret, Subject)> {
    app.exposed_settings()
        .filter(|(_, setting)| matches!(setting, Setting::Secret))
        .map(|(key, _)| (Secret::Named(app_secret(&app.id, key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })))
}

#[must_use]
pub fn input_variables(wanted: &BTreeSet<(Secret, Subject)>) -> BTreeSet<Cow<'_, str>> { wanted.iter().flat_map(|(secret, _)| secret.variables().chain(secret.ancillary_variables())).collect() }

pub fn unheld(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, allow_ambient: bool, within: &Subject) -> Result<(), NEVec<Refusal>> {
    let refused = wanted.into_iter().filter(|(secret, _)| !(secret.satisfied_by(&held) || allow_ambient && secret.ambient_capable() && !secret.variables().any(|key| held(&key))));
    let refused = refused.map(|(secret, reader)| Refusal::Unresolved { subject: reader, names: Subject::Secret(secret), within: Box::new(within.clone()) });
    NEVec::try_from_vec(refused.collect()).map_or(Ok(()), Err)
}
