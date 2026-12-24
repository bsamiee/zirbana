use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::hosting::{HostedService, PlacementTarget, ServiceKind};
use zirbana::literal;
use zirbana::machine::Identity;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::DnsZone;
use zirbana::reference::{Kind, Owner};
use zirbana::route::{Edge, Visibility};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, hosted_service};

use crate::accounts::credentials::{CLOUDFLARE, ROOT_KEY, Secret, app_variable, machine_variable};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Scope<'placement> {
    Access,
    Repair,
    Backup,
    Deploy(Vec<(&'placement Name, &'placement HostedService)>),
}

impl<'placement> Scope<'placement> {
    #[must_use]
    pub fn deploy<Machines, Processes>(placement: &'placement Placement<Machines, Processes>) -> Self {
        Self::Deploy(
            placement
                .resources
                .instances
                .iter()
                .filter_map(|instance| match &instance.placed.hosting {
                    Hosting::Provider(offering) => Some((instance.name(), offering)),
                    Hosting::Machine { .. } => None,
                })
                .collect(),
        )
    }
}

#[must_use]
pub fn required(document: &Document, environment: &Environment, scope: Scope<'_>) -> BTreeSet<(Secret, Subject)> {
    let machines = environment.machines.iter().flat_map(|machine| {
        let login = (machine.uses_ssh() && !matches!(machine.connection.identity, Some(Identity::Agent { .. }))).then(|| Secret::Named(machine_variable(&machine.id)));
        iter::chain(Secret::of_capacity(&machine.capacity, None), login).map(move |secret| (secret, Subject::from(&machine.id)))
    });
    let retired = environment.retire_machines.iter().filter_map(|retired| Some((Secret::of_capacity(&retired.capacity, None)?, Subject::from(&retired.machine))));
    let declarations = environment.machine_assets.0.iter().map(|asset| (asset.key(), asset)).collect::<BTreeMap<_, _>>();
    let machines_by_id = environment.machines.iter().map(|machine| (&machine.id, &machine.capacity)).collect::<BTreeMap<_, _>>();
    let assets = declarations.iter().filter_map(|(key, &asset)| {
        let mut visited = BTreeSet::new();
        let scoped = iter::successors(Some(asset), |asset| {
            let dependency = asset.dependency()?;
            (asset.scope().is_none() && visited.insert(dependency.clone())).then(|| declarations.get(&dependency).copied()).flatten()
        })
        .find(|asset| asset.scope().is_some())?;
        let machine = *machines_by_id.get(scoped.scope()?)?;
        Some((Secret::of_capacity(machine, scoped.credential_scope())?, Subject::MachineAsset(key.clone())))
    });
    let state = document.state.iter().flat_map(|bucket| [(Secret::Named(literal!(VariableName, ROOT_KEY)), Subject::Backend), (Secret::from(bucket), Subject::Backend)]);
    let zones = environment.zone.iter().chain(environment.routes.iter().filter_map(|route| route.zone.as_ref()));
    let zones = zones.filter_map(|zone| Some((Secret::of_zone(zone)?, Subject::Zone(zone.id().clone()))));
    let edges = environment.routes.iter().filter_map(|route| match (route.visibility, route.edge.as_ref(), route.zone.as_ref().or(environment.zone.as_ref())) {
        (Visibility::Public, Some(Edge::Tunnel(tunnel)), Some(DnsZone::Cloudflare(zone))) => Some((Secret::credential(tunnel.credential.as_ref(), CLOUDFLARE), Subject::Zone(zone.id.clone()))),
        _ => None,
    });
    let backup = matches!(scope, Scope::Backup | Scope::Deploy(_));
    let storage = environment.backup.iter().filter(|_| backup).map(|bucket| (Secret::from(bucket), Subject::from(&environment.id)));
    let mut wanted = machines.chain(retired).chain(assets).chain(state).chain(zones).chain(edges).chain(storage).collect::<BTreeSet<_>>();
    match scope {
        Scope::Access | Scope::Backup => return wanted,
        Scope::Repair => {
            let relational = ServiceKind::RelationalDatabase;
            let overrides = environment.place.iter().filter_map(|place| match &place.on {
                Some(PlacementTarget::Hosted(provider)) if provider.serves() == relational => Some(provider),
                _ => None,
            });
            wanted.extend(hosted_service(document, environment, relational).into_iter().chain(overrides).map(|provider| (Secret::from(provider), Subject::from(&environment.id))));
        }
        Scope::Deploy(offerings) => {
            wanted.extend(document.apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|apps| apps.contains(&app.id))).flat_map(app_secrets));
            wanted.extend(offerings.into_iter().map(|(name, provider)| (Secret::from(provider), Subject::Named { kind: Kind::Instance, name: name.clone() })));
        }
    }
    let overlay = document.network.iter().map(|network| (Secret::from(network), Subject::Backend));
    let networks = environment.networks.iter().filter_map(|network| {
        let provider = network.provider.as_ref()?;
        Some((Secret::from(provider), Subject::Network(network.name.clone())))
    });
    wanted.extend(overlay.chain(networks));
    wanted
}

fn app_secrets(app: &App) -> impl Iterator<Item = (Secret, Subject)> {
    app.exposed_settings()
        .filter(|(_, setting)| matches!(setting, Setting::Secret {}))
        .map(|(key, _)| (Secret::Named(app_variable(&app.id, key)), Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() })))
}

#[must_use]
pub fn input_variables(wanted: &BTreeSet<(Secret, Subject)>) -> BTreeSet<Cow<'_, str>> { wanted.iter().flat_map(|(secret, _)| secret.variables().chain(secret.ancillary_variables())).collect() }

pub fn unheld(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, allow_ambient: bool) -> Result<(), NEVec<Refusal>> {
    let refused = wanted.into_iter().filter(|(secret, _)| !(secret.satisfied_by(&held) || allow_ambient && secret.ambient_capable() && !secret.variables().any(|key| held(&key))));
    NEVec::try_from_vec(refused.map(|(secret, reader)| unset(&secret, reader)).collect()).map_or(Ok(()), Err)
}

pub(crate) fn unset(secret: &Secret, reader: Subject) -> Refusal { Site::from(reader).refuse(format!("needs {secret}, which is not set")) }
