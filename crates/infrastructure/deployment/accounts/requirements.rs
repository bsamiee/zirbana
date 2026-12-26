use std::collections::BTreeSet;
use std::error::Report;

use futures::future::OptionFuture;
use nonempty_collections::NEVec;
use zirbana::app::source::Source;
use zirbana::environment::{Backups, Environment};
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::literal;
use zirbana::machine::{Identity, Machine, Reach};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::Segment;
use zirbana::telemetry::AlertReceiver;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{Instance, ServicePlacement, hosted_service};

use super::credentials::{CLOUDFLARE, ROOT_KEY, Secret, machine_variable};
use super::{AccountError, Accounts, Secrets};
use crate::ingress::{dns, edge};
use crate::plan::Planner;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Scope<'placement> {
    State,
    Access,
    Repair,
    Backup,
    Prune,
    Deploy(Vec<(&'placement Name, &'placement HostedService)>),
}

impl<'placement> Scope<'placement> {
    #[must_use]
    pub fn deploy(instances: &'placement [Instance<impl ServicePlacement>]) -> Self {
        Self::Deploy(instances.iter().filter_map(|instance| Some((instance.name(), instance.placed.provider()?))).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn required(document: &Document, environment: &Environment, scope: Scope<'_>) -> BTreeSet<(Secret, Subject)> {
    let application = matches!(scope, Scope::Deploy(_)).then(|| application(document, environment, |_| true));
    let logins = (!matches!(scope, Scope::State | Scope::Prune)).then(|| machine_keys(environment));
    let logins = logins.into_iter().flatten().map(|(machine, key)| (key, Subject::from(&machine.id)));
    suppliers(document, environment, scope).into_iter().chain(logins).chain(application.into_iter().flatten()).chain(backing(document)).collect()
}

fn machine_keys(environment: &Environment) -> impl Iterator<Item = (&Machine, Secret)> {
    let logins = environment.machines.iter().filter(|machine| machine.reach() != Reach::Priced && !matches!(machine.connection.identity, Some(Identity::Agent { .. })));
    logins.map(|machine| (machine, Secret::Named(machine_variable(&machine.id))))
}

fn suppliers(document: &Document, environment: &Environment, scope: Scope<'_>) -> BTreeSet<(Secret, Subject)> {
    if matches!(scope, Scope::State) {
        return BTreeSet::new();
    }
    let declared = environment.machines.iter().map(|machine| (&machine.id, &machine.capacity));
    let capacities = declared.chain(environment.retire_machines.iter().map(|retired| (&retired.machine, &retired.capacity)));
    let capacities = capacities.filter_map(|(machine, capacity)| Some((Secret::of_capacity(capacity, None)?, Subject::from(machine))));
    let assets = environment.assets().filter_map(|asset| {
        let located = if asset.machine().is_some() { asset } else { environment.assets().find(|source| Some(source.address()) == asset.dependency())? };
        let machine = environment.machines.iter().find(|machine| Some(&machine.id) == located.machine())?;
        Some((Secret::of_capacity(&machine.capacity, located.credential_scope())?, Subject::from(asset.address())))
    });
    let (routes, _) = environment.addressed_routes(&document.apps);
    let zones = environment.served_zones(routes.iter().map(|(_, route)| route)).into_iter().chain(dns::adopted(environment).map(|(_, zone, _)| zone));
    let zones = zones.filter_map(|zone| Some((Secret::of_zone(zone)?, Subject::from(zone.id()))));
    let tunnels = edge::tunnels(environment).into_values().map(|(zone, tunnel)| (Secret::credential(tunnel.credential.as_ref(), CLOUDFLARE), Subject::from(zone.id())));
    let networks = environment.networks.iter().filter_map(|network| Some((Secret::from(network.provider.as_ref()?), Subject::from(&network.id))));
    let copies = |backups: &Backups| (Secret::from(&backups.store), Subject::from(&environment.id));
    let deletion = |backups: &Backups| Some((Secret::for_store(&backups.store, Some(&backups.deletion.as_ref()?.credential)), Subject::from(&environment.id)));
    let operated: Vec<_> = match scope {
        Scope::State | Scope::Access => Vec::new(),
        Scope::Backup => environment.backup.iter().map(copies).collect(),
        Scope::Prune => return environment.backup.iter().filter_map(deletion).collect(),
        Scope::Repair => {
            let relational = ServiceKind::Resource(ResourceKind::Postgres);
            let stated = environment.instances.iter().filter_map(|instance| instance.hosted.as_ref()).filter(|offering| offering.terms().serves == relational);
            let offerings = hosted_service(document, environment, relational).into_iter().chain(stated);
            offerings.map(|offering| (Secret::from(offering), Subject::from(&environment.id))).chain(networks).chain(environment.backup.iter().map(copies)).collect()
        }
        Scope::Deploy(offerings) => {
            let services = offerings.into_iter().map(|(name, offering)| (Secret::from(offering), Subject::from(Segment::Instance(name.clone()))));
            let rehearsal = environment.monitoring.as_ref().is_some_and(|monitoring| monitoring.rehearsals.is_some());
            let scheduled = environment.backup.iter().filter(|backups| rehearsal || backups.schedule.is_some() || backups.lock.is_some()).map(copies);
            let retention = environment.backup.iter().filter(|backup| backup.deletion.as_ref().is_some_and(|policy| policy.on.is_some())).filter_map(deletion);
            let mesh = document.network.iter().map(|mesh| (Secret::from(mesh), Subject::Backend));
            services.chain(scheduled).chain(retention).chain(mesh).chain(networks).collect()
        }
    };
    capacities.chain(assets).chain(zones).chain(tunnels).chain(operated).collect()
}

fn application(document: &Document, environment: &Environment, building: impl Fn(&Name) -> bool) -> BTreeSet<(Secret, Subject)> {
    let apps = document.apps.iter().filter(|app| environment.runs(&app.id) && building(app.id.name()));
    let builds = apps.flat_map(|app| app.source.build_secrets().iter().map(move |name| (Secret::Named(name.clone()), Subject::from(&app.id))));
    let headers = crate::observation::settings(document, Some(environment)).into_iter().flat_map(|telemetry| telemetry.headers.values());
    let headers = headers.map(|held| (Secret::Named(held.clone()), Subject::Backend));
    let alerts = environment.alert_receivers().flat_map(AlertReceiver::variables).map(|held| (Secret::Named(held.clone()), Subject::from(&environment.id)));
    crate::values::required(document, Some(environment)).chain(builds).chain(headers).chain(alerts).collect()
}

fn backing(document: &Document) -> impl Iterator<Item = (Secret, Subject)> {
    document.state.iter().flat_map(|store| [Secret::Named(literal!(VariableName, ROOT_KEY)), Secret::from(store)]).map(|secret| (secret, Subject::Backend))
}

pub fn unheld(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, allow_ambient: bool) -> Result<(), NEVec<Refusal>> {
    let refused = wanted.into_iter().filter(|(secret, _)| !secret.is_supplied(&held, allow_ambient));
    NEVec::try_from_vec(refused.map(|(secret, reader)| unset(&secret, reader)).collect()).map_or(Ok(()), Err)
}

pub(crate) async fn deployment(planner: &Planner<'_>, candidates: &Intent, stored: Option<&Snapshot>, concerns: impl Fn(&Subject) -> bool) -> (Secrets, Accounts, Vec<Refusal>) {
    let (document, environment, host) = (planner.operator.document, planner.named, planner.operator.host);
    let instances = &candidates.resources.instances;
    let publishes = document.registry(environment).is_some();
    let restored = |name: &Name| planner.restored?.get(name);
    let build_registry = document.apps.iter().filter(|app| environment.runs(&app.id) && concerns(&Subject::from(&app.id))).any(|app| match restored(app.id.name()) {
        Some((contents, _)) => contents.repository.is_some(),
        None => match &app.source {
            Source::Image(_) => false,
            Source::Dockerfile(_) => true,
            source @ (Source::Base(_) | Source::Files(_)) => publishes || source.base().is_some_and(|base| base.package().images.is_some()),
        },
    });
    let inherited = matches!(document.secret_sources(Some(environment)).suppliers, zirbana::secrets::Source::Environment(_));
    let keys = machine_keys(environment).filter(|(machine, _)| !stored.and_then(|state| state.ssh_keys.get(machine.id.name())).is_some_and(|key| key.accepts(machine)));
    let keys = keys.map(|(machine, credential)| (credential, Subject::from(&machine.id)));
    let wanted = |(_, reader): &(Secret, Subject)| concerns(reader);
    let app_wanted = application(document, environment, |name| restored(name).is_none()).into_iter().filter(wanted).collect::<Vec<_>>();
    let supplier_wanted = suppliers(document, environment, Scope::deploy(instances)).into_iter().chain(keys).filter(wanted).collect::<Vec<_>>();
    let app = OptionFuture::from((!app_wanted.is_empty()).then(|| Secrets::application(document, Some(environment), host)));
    let supplier = OptionFuture::from((build_registry || inherited || !supplier_wanted.is_empty()).then(|| Secrets::suppliers(document, Some(environment), host)));
    let (app, supplier) = tokio::join!(app, supplier);
    let (app, app_missing) = diagnosed(app.transpose(), app_wanted);
    let (supplier, supplier_missing) = diagnosed(supplier.transpose(), supplier_wanted);
    (app, supplier.accounts(), app_missing.into_iter().chain(supplier_missing).collect())
}

fn diagnosed(loaded: Result<Option<Secrets>, AccountError>, wanted: Vec<(Secret, Subject)>) -> (Secrets, Vec<Refusal>) {
    match loaded {
        Ok(held) => {
            let held = held.unwrap_or_default();
            let missing = unheld(wanted, |name| held.names.contains_key(name), held.is_ambient()).err().into_iter().flatten().collect();
            (held, missing)
        }
        Err(error) => {
            let reason = Report::new(error).to_string();
            let registry = wanted.is_empty().then(|| Site::from(Subject::Backend).key("registries").refuse(reason.clone()));
            let unread = wanted.into_iter().map(|(secret, reader)| Site::from(reader).refuse(format!("{secret} could not be read. {reason}")));
            (Secrets::default(), registry.into_iter().chain(unread).collect())
        }
    }
}

pub(crate) fn unset(secret: &Secret, reader: Subject) -> Refusal { Site::from(reader).refuse(format!("needs {secret}, which is not set")) }
