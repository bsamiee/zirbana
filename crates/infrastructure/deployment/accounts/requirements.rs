use core::iter;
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
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana::telemetry::AlertReceiver;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{Instance, ServicePlacement, hosted_service};

use super::credentials::{CLOUDFLARE, ROOT_KEY, Secret, app_secret, machine_variable};
use super::{AccountError, Accounts, Secrets};
use crate::ingress::{dns, edge};
use crate::observation::{self, collection};
use crate::plan::Planner;
use crate::state::Snapshot;
use crate::values;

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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{refusal}")]
pub struct Missing {
    pub refusal: Refusal,
    pub credential: Option<Secret>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn required(document: &Document, environment: &Environment, scope: Scope<'_>) -> BTreeSet<(Secret, Subject)> {
    let application = matches!(scope, Scope::Deploy(_)).then(|| application(document, Some(environment), |_| true));
    let logins = (!matches!(scope, Scope::State | Scope::Prune)).then(|| machine_keys(environment));
    let logins = logins.into_iter().flatten().map(|(machine, key)| (key, Subject::from(&machine.id)));
    suppliers(document, environment, scope).into_iter().chain(logins).chain(application.into_iter().flatten()).chain(backing(document)).collect()
}

fn backing(document: &Document) -> impl Iterator<Item = (Secret, Subject)> {
    document.state.iter().flat_map(|store| [Secret::Named(literal!(VariableName, ROOT_KEY)), Secret::from(store)]).map(|secret| (secret, Subject::Backend))
}

pub fn unheld(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, allow_ambient: bool) -> Result<(), NEVec<Refusal>> {
    let refused = missing(wanted, held, allow_ambient).map(|missing| missing.refusal);
    NEVec::try_from_vec(refused.collect()).map_or(Ok(()), Err)
}

fn missing(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, allow_ambient: bool) -> impl Iterator<Item = Missing> {
    let absent = wanted.into_iter().filter(move |(secret, _)| !secret.is_supplied(&held, allow_ambient));
    absent.map(|(secret, reader)| Missing { refusal: unset(&secret, reader), credential: Some(secret) })
}

pub(crate) fn unset(secret: &Secret, reader: Subject) -> Refusal { Site::from(reader).refuse(format!("needs {secret}, which is not set")) }

// --- [SUPPLIERS]

fn machine_keys(environment: &Environment) -> impl Iterator<Item = (&Machine, Secret)> {
    let logins = environment.machines.iter().filter(|machine| machine.reach() != Reach::Priced && !matches!(machine.connection.identity, Some(Identity::Agent { .. })));
    logins.map(|machine| (machine, Secret::Named(machine_variable(&machine.id))))
}

fn suppliers(document: &Document, environment: &Environment, scope: Scope<'_>) -> BTreeSet<(Secret, Subject)> {
    let networks = environment.networks.iter().filter_map(|network| Some((Secret::from(network.provider.as_ref()?), Subject::from(&network.id))));
    let copies = |backups: &Backups| (Secret::from(&backups.store), Subject::from(&environment.id));
    let deletion = |backups: &Backups| Some((Secret::for_store(&backups.store, Some(&backups.deletion.as_ref()?.credential)), Subject::from(&environment.id)));
    let operated: Vec<_> = match scope {
        Scope::State => return BTreeSet::new(),
        Scope::Access => Vec::new(),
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
    let declared = environment.machines.iter().map(|machine| (&machine.id, &machine.capacity));
    let capacities = declared.chain(environment.retire_machines.iter().map(|retired| (&retired.machine, &retired.capacity)));
    let capacities = capacities.filter_map(|(machine, capacity)| Some((Secret::of_capacity(capacity, None)?, Subject::from(machine))));
    let assets = environment.assets().filter_map(|asset| {
        let source = asset.dependency().filter(|_| asset.machine().is_none());
        let placed = source.map_or(Some(asset), |address| environment.assets().find(|candidate| candidate.address() == address))?;
        let on = placed.machine()?;
        let machine = environment.machines.iter().find(|machine| machine.id == *on)?;
        Some((Secret::of_capacity(&machine.capacity, placed.credential_scope())?, Subject::from(asset.address())))
    });
    let (routes, _) = environment.addressed_routes(&document.apps);
    let zones = environment.served_zones(routes.iter().map(|(_, route)| route)).into_iter().chain(dns::adopted(environment).map(|(_, zone, _)| zone));
    let zones = zones.filter_map(|zone| Some((Secret::of_zone(zone)?, Subject::from(zone.id()))));
    let tunnels = edge::tunnels(environment).into_iter().map(|(address, (_, tunnel))| (Secret::credential(tunnel.credential.as_ref(), CLOUDFLARE), Subject::from(address)));
    capacities.chain(assets).chain(zones).chain(tunnels).chain(operated).collect()
}

// --- [APPLICATION]

pub(crate) fn application_names(document: &Document) -> BTreeSet<VariableName> {
    let apps = document.apps.iter().flat_map(|app| {
        let owner = Address::from(&app.id);
        let settings = app.secrets().map(move |(key, name)| app_secret(&app.id, key, name));
        let variables = app.env.values().chain(app.processes.values().flat_map(|process| process.env.values()));
        let runtime = variables.flat_map(move |value| values::secret_names(document, &owner, value));
        settings.chain(runtime).chain(app.source.build_secrets().iter().cloned())
    });
    let environments = &document.environments;
    let services = iter::once(None).chain(environments.iter().map(Some)).flat_map(|named| values::services(document, named));
    let runtime = services.flat_map(|(owner, _, value)| values::secret_names(document, &owner, value));
    let headers = document.telemetry.iter().chain(environments.iter().filter_map(|named| named.telemetry.as_ref())).flat_map(|telemetry| telemetry.headers.values());
    let alerts = environments.iter().flat_map(|named| &named.receivers).flat_map(AlertReceiver::variables);
    apps.chain(runtime).chain(headers.chain(alerts).cloned()).collect()
}

pub(crate) fn application(document: &Document, environment: Option<&Environment>, building: impl Fn(&Name) -> bool) -> BTreeSet<(Secret, Subject)> {
    let apps = document.apps.iter().filter(|app| environment.is_none_or(|named| named.runs(&app.id)));
    let builds = apps.clone().filter(|app| building(app.id.name()));
    let builds = builds.flat_map(|app| app.source.build_secrets().iter().map(move |name| (Secret::Named(name.clone()), Subject::from(&app.id))));
    let collector = environment.is_some_and(collection::requested).then_some(Subject::Backend);
    let store = environment.and_then(|named| named.collection.as_ref()?.store.as_ref());
    let exporters = apps.filter(|app| store.is_none() && !matches!(app.source, Source::Files(_))).map(|app| Subject::from(&app.id));
    let headers = observation::settings(document, environment).into_iter().flat_map(|telemetry| telemetry.headers.values());
    let headers = headers.flat_map(|name| exporters.clone().chain(collector.clone()).map(move |reader| (Secret::Named(name.clone()), reader)));
    let alerts = environment.into_iter().flat_map(|named| named.alert_receivers().flat_map(AlertReceiver::variables).map(move |name| (Secret::Named(name.clone()), Subject::from(&named.id))));
    values::required(document, environment).chain(builds).chain(headers).chain(alerts).collect()
}

pub(crate) fn build_registry(source: &Source, publishes: bool) -> bool {
    match source {
        Source::Image(_) => false,
        Source::Dockerfile(_) => true,
        Source::Base(_) | Source::Files(_) => publishes || source.base().is_some_and(|base| base.package().images.is_some()),
    }
}

// --- [DEPLOYMENT]

pub(crate) async fn deployment(planner: &Planner<'_>, candidates: &Intent, stored: Option<&Snapshot>, concerns: impl Fn(&Subject) -> bool) -> (Secrets, Option<Accounts>, Vec<Missing>) {
    let (document, environment, host) = (planner.operator.document, planner.named, planner.operator.host);
    let instances = &candidates.resources.instances;
    let publishes = document.registry(environment).is_some();
    let restored = |name: &Name| planner.restored?.get(name);
    let registries = document
        .apps
        .iter()
        .filter(|app| environment.runs(&app.id))
        .filter(|app| restored(app.id.name()).map_or_else(|| build_registry(&app.source, publishes), |(contents, _)| contents.repository.is_some()))
        .map(|app| Subject::from(&app.id))
        .filter(&concerns)
        .collect::<Vec<_>>();
    let inherited = matches!(document.secret_sources(Some(environment)).suppliers, zirbana::secrets::Source::Environment(_));
    let keys = machine_keys(environment).filter(|(machine, _)| !stored.and_then(|state| state.ssh_keys.get(machine.id.name())).is_some_and(|key| key.accepts(machine)));
    let keys = keys.map(|(machine, credential)| (credential, Subject::from(&machine.id)));
    let wanted = |(_, reader): &(Secret, Subject)| concerns(reader);
    let mut app_wanted = application(document, Some(environment), |name| restored(name).is_none()).into_iter().filter(wanted).peekable();
    let mut supplier_wanted = suppliers(document, environment, Scope::deploy(instances)).into_iter().chain(keys).filter(wanted).peekable();
    let app = OptionFuture::from(app_wanted.peek().map(|_| Secrets::application(document, Some(environment), host)));
    let supplier = OptionFuture::from((!registries.is_empty() || inherited || supplier_wanted.peek().is_some()).then(|| Secrets::suppliers(document, Some(environment), host)));
    let (app, supplier) = tokio::join!(app, supplier);
    let (app, app_missing) = diagnosed(app, app_wanted, Vec::new());
    let (supplier, supplier_missing) = diagnosed(supplier, supplier_wanted, registries);
    (app.unwrap_or_default(), supplier.map(|held| held.accounts()), app_missing.into_iter().chain(supplier_missing).collect())
}

fn diagnosed(loaded: Option<Result<Secrets, AccountError>>, wanted: impl Iterator<Item = (Secret, Subject)>, registries: Vec<Subject>) -> (Option<Secrets>, Vec<Missing>) {
    match loaded {
        None => (None, Vec::new()),
        Some(Ok(held)) => {
            let absent = missing(wanted, |name| held.names.contains_key(name), held.is_ambient()).collect();
            (Some(held), absent)
        }
        Some(Err(error)) => {
            let reason = Report::new(error).to_string();
            let registry = registries.into_iter().map(|reader| Missing { refusal: Site::from(reader).refuse(format!("registry credentials could not be read. {reason}")), credential: None });
            let unread = wanted.map(|(secret, reader)| Missing { refusal: Site::from(reader).refuse(format!("{secret} could not be read. {reason}")), credential: Some(secret) });
            (None, registry.chain(unread).collect())
        }
    }
}
