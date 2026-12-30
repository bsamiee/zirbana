use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::source::Source;
use zirbana::backups::Backups;
use zirbana::builds::{Builder, Buildkit, BuildkitTls};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::filesystem::Server;
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::literal;
use zirbana::machine::{Identity, Machine};
use zirbana::names::{Name, VariableName};
use zirbana::program::ProgramKind;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::telemetry::AlertReceiver;
use zirbana::values::View;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{Instance, ServicePlacement};

use super::credentials::{Cloudflare, Login, ROOT_KEY, Secret, cluster_variable, machine_variable};
use super::providers::Place;
use super::{AccountError, Accounts, Secrets};
use crate::application::builders::identity_variables;
use crate::network::ingress::{dns, edge};
use crate::observation::{self, collection};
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
        Self::Deploy(instances.iter().filter_map(|instance| Some((instance.name(), instance.hosting.provider()?))).collect())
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
    let logins = (!matches!(scope, Scope::State | Scope::Prune)).then(|| machine_keys(environment).map(|(machine, key)| (key, Subject::from(&machine.id))).chain(kubeconfigs(environment)));
    let logins = logins.into_iter().flatten();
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

// --- [CONTROLLERS]

pub fn sanitizing<'placement>(
    environment: &Environment,
    servers: impl IntoIterator<Item = (&'placement Name, Option<&'placement HostedService>)>,
    controllers: &BTreeMap<Id<{ Kind::Machine }>, Option<Secrets>>,
) -> Result<(), NEVec<Refusal>> {
    let at = &Site::from(&environment.id).keys(&["backup", "sanitized"]);
    let servers = servers.into_iter().map(|(name, offering)| (Subject::from(Segment::Instance(name.clone())), offering)).collect::<BTreeMap<_, _>>();
    let absent = controllers.is_empty().then(|| {
        let named = |is_hosted: bool| servers.iter().filter(|(_, offering)| offering.is_some() == is_hosted).map(|(name, _)| name).join(" and ");
        let work = [(named(true), "makes the archives", "at a supplier"), (named(false), "loads those", "into a branch")];
        let work = work.into_iter().filter(|(names, ..)| !names.is_empty()).map(|(names, makes, place)| format!("{makes} of {names} {place}")).join(" and ");
        at.clone().refuse(format!(
            "a controller {work}, and {} has none. Enroll one with `zirbana controller install`, which needs a shared `state`, \
            or leave this out and run `backup create {} --sanitized` yourself",
            environment.id,
            environment.id.name()
        ))
    });
    let stores = environment.backup.iter().flat_map(|backups| {
        let branches = backups.branches.as_ref().and_then(hosted).map(|secret| (secret, Subject::from(&environment.id)));
        iter::chain([(Secret::from(&backups.store), Subject::from(&environment.id))], branches)
    });
    let logins = servers.iter().filter_map(|(server, offering)| Some((hosted((*offering)?)?, server.clone()))).chain(stores).collect::<BTreeSet<_>>();
    let known = controllers.iter().filter_map(|(machine, held)| Some((machine, held.as_ref()?)));
    let lacking = known.flat_map(|(machine, held)| {
        let absent = logins.iter().filter(move |(login, _)| !login.is_supplied(|name| held.names.contains_key(name), held.is_ambient()));
        absent.map(move |(login, reader)| {
            let reason = format!(
                "the controller on {machine} makes archives and branches on this schedule and does not get the {login} of {reader}. Put it into the file that `zirbana controller install` takes \
                    with `--credentials`, \
                or into the source that `secrets` names for suppliers"
            );
            Refusal { related: Box::new([Site::from(machine), Site::from(reader.clone())]), ..at.clone().refuse(reason) }
        })
    });
    NEVec::try_from_vec(absent.into_iter().chain(lacking).collect()).map_or(Ok(()), Err)
}

// --- [SUPPLIERS]

fn hosted(offering: &HostedService) -> Option<Secret> { Place::from(offering).secret(offering.terms().credential) }

fn machine_keys(environment: &Environment) -> impl Iterator<Item = (&Machine, Secret)> {
    let logins = environment.hosts().filter(|machine| !matches!(machine.connection.identity, Some(Identity::Agent { .. })));
    logins.map(|machine| (machine, Secret::Named(machine_variable(&machine.id))))
}

fn kubeconfigs(environment: &Environment) -> impl Iterator<Item = (Secret, Subject)> {
    environment.clusters.iter().filter(|cluster| cluster.k3s().is_none()).map(|cluster| (Secret::Named(cluster_variable(&cluster.id)), Subject::from(&cluster.id)))
}

fn suppliers(document: &Document, environment: &Environment, scope: Scope<'_>) -> BTreeSet<(Secret, Subject)> {
    let networks = environment.networks.iter().filter_map(|network| {
        let provider = network.provider.as_ref()?;
        Some((Place::from(provider).secret(provider.credential_scope())?, Subject::from(&network.id)))
    });
    let copies = |backups: &Backups| (Secret::from(&backups.store), Subject::from(&environment.id));
    let deletion = |backups: &Backups| Some((Secret::for_store(&backups.store, Some(&backups.deletion.as_ref()?.credential)), Subject::from(&environment.id)));
    let operated: Vec<_> = match scope {
        Scope::State => return BTreeSet::new(),
        Scope::Access => Vec::new(),
        Scope::Backup => environment.backup.iter().map(copies).collect(),
        Scope::Prune => return environment.backup.iter().filter_map(deletion).collect(),
        Scope::Repair => {
            let relational = ServiceKind::Resource(ResourceKind::Postgres);
            let instances = iter::chain([None], environment.instances.iter().map(Some));
            let offerings = instances.filter_map(|instance| document.service_host(environment, instance.map_or(relational, |instance| instance.service.into()), instance).provider());
            let offerings = offerings.filter(|offering| offering.terms().serves == relational);
            offerings.filter_map(|offering| Some((hosted(offering)?, Subject::from(&environment.id)))).chain(networks).chain(environment.backup.iter().map(copies)).collect()
        }
        Scope::Deploy(offerings) => {
            let services = offerings.into_iter().filter_map(|(name, offering)| Some((hosted(offering)?, Subject::from(Segment::Instance(name.clone())))));
            let rehearsal = environment.monitoring.as_ref().is_some_and(|monitoring| monitoring.rehearsals.is_some());
            let scheduled = environment.backup.iter().filter(|backups| rehearsal || backups.schedule.or(backups.sanitized).is_some() || backups.lock.is_some()).map(copies);
            let retention = environment.backup.iter().filter(|backup| backup.deletion.as_ref().is_some_and(|policy| policy.on.is_some())).filter_map(deletion);
            let mesh = document.mesh(environment).into_iter().filter_map(|mesh| Some((Place::of_mesh(mesh)?.secret(mesh.credential_scope())?, Subject::Backend)));
            let prefixes = document.builders(environment).iter().filter_map(|builder| match builder {
                Builder::Buildkit(Buildkit { tls: Some(BuildkitTls { credential, .. }), .. }) => credential.as_ref(),
                Builder::Buildkit(_) | Builder::Local | Builder::Machine(_) => None,
            });
            let identities = prefixes.flat_map(identity_variables).filter_map(|name| Some(Secret::Named(name.parse().ok()?))).collect::<Vec<_>>();
            let built = document.apps.iter().filter(|app| environment.runs(&app.id) && !matches!(app.source, Source::Image(_)));
            let builders = built.flat_map(|app| identities.iter().map(move |secret| (secret.clone(), Subject::from(&app.id))));
            services.chain(scheduled).chain(retention).chain(mesh).chain(networks).chain(builders).collect()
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
    let filesystems = environment.shared_filesystems.iter().filter_map(|filesystem| {
        let Server::Supplier(scope) = environment.filesystem_server(&filesystem.id)? else { return None };
        Some((Place::of_filesystem(&filesystem.source)?.secret(scope.credential)?, Subject::from(&filesystem.id)))
    });
    let (routes, _) = environment.addressed_routes(&document.apps);
    let zones = environment.served_zones(routes.iter().map(|(_, route)| route)).into_iter().chain(dns::adopted(environment).map(|(_, zone, _)| zone));
    let zones = zones.filter_map(|zone| Some((Place::of_zone(zone)?.secret(zone.credential_scope())?, Subject::from(zone.id()))));
    let tunnels = edge::tunnels(environment).into_iter().map(|(address, (_, tunnel))| (Secret::credential(tunnel.credential.as_ref(), Cloudflare::SETS), Subject::from(address)));
    let external = environment.ingress.as_ref().and_then(|ingress| ingress.certificates.as_ref()?.authority.as_ref()?.external_account.as_ref());
    let external = external.map(|account| (Secret::Named(account.key.clone()), Subject::from(&environment.id)));
    capacities.chain(assets).chain(filesystems).chain(zones).chain(tunnels).chain(operated).chain(external).collect()
}

// --- [APPLICATION]

pub(crate) fn application_names(document: &Document) -> BTreeSet<VariableName> {
    let environments = &document.environments;
    let views = iter::once(None).chain(environments.iter().map(Some)).map(|environment| View { document, environment });
    let received = views.flat_map(View::programs).flat_map(|program| program.secrets().map(|(name, _)| name.clone()).collect::<Vec<_>>());
    let headers = document.telemetry.iter().chain(environments.iter().filter_map(|named| named.telemetry.as_ref())).flat_map(|telemetry| telemetry.headers.values());
    let alerts = environments.iter().flat_map(|named| &named.receivers).flat_map(AlertReceiver::variables);
    received.chain(headers.chain(alerts).cloned()).collect()
}

pub(crate) fn application(document: &Document, environment: Option<&Environment>, building: impl Fn(&Name) -> bool) -> BTreeSet<(Secret, Subject)> {
    let view = View { document, environment };
    let apps = document.apps.iter().filter(|app| view.runs(app));
    let programs = view.programs();
    let read = programs.iter().flat_map(|program| {
        let secrets = program.secrets();
        match program.kind {
            ProgramKind::Process(..) | ProgramKind::Container(_) | ProgramKind::Daemon(_) => secrets.map(|(name, reader)| (Secret::Named(name.clone()), Subject::from(reader))).collect(),
            ProgramKind::Build(app) if building(app.id.name()) => secrets.map(|(name, _)| (Secret::Named(name.clone()), Subject::from(&app.id))).collect(),
            ProgramKind::Build(_) | ProgramKind::Command(_) => Vec::new(),
        }
    });
    let collector = environment.is_some_and(Environment::is_observed).then_some(Subject::Backend);
    let is_shared = environment.is_some_and(|named| collection::stores(named).next().is_some());
    let exporters = apps.filter(|app| !is_shared && !matches!(app.source, Source::Files(_))).map(|app| Subject::from(&app.id));
    let headers = observation::settings(document, environment).into_iter().flat_map(|telemetry| telemetry.headers.values());
    let headers = headers.flat_map(|name| exporters.clone().chain(collector.clone()).map(move |reader| (Secret::Named(name.clone()), reader)));
    let alerts = environment.into_iter().flat_map(|named| named.alert_receivers().flat_map(AlertReceiver::variables).map(move |name| (Secret::Named(name.clone()), Subject::from(&named.id))));
    read.chain(headers).chain(alerts).collect()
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
        .filter(|app| restored(app.id.name()).map_or_else(|| build_registry(&app.source, publishes), |release| release.contents.repository.is_some()))
        .map(|app| Subject::from(&app.id))
        .filter(&concerns)
        .collect::<Vec<_>>();
    let inherited = matches!(document.secret_sources(Some(environment)).suppliers, zirbana::secrets::Source::Environment(_));
    let keys = machine_keys(environment).filter(|(machine, _)| !stored.and_then(|state| state.ssh_keys.get(machine.id.name())).is_some_and(|key| key.accepts(machine)));
    let keys = keys.map(|(machine, credential)| (credential, Subject::from(&machine.id)));
    let declared = document.mesh(environment).map(ToString::to_string);
    let meshes = stored.into_iter().flat_map(Snapshot::mesh_accounts).filter(|(_, mesh)| declared.as_ref() != Some(&mesh.to_string()));
    let meshes = meshes.filter_map(|(id, mesh)| Some((Place::of_mesh(mesh)?.secret(mesh.credential_scope())?, Subject::from(Address::from(Segment::Mesh(id))))));
    let moving = stored.into_iter().flat_map(|state| state.moving_zones(environment));
    let moving = moving.filter_map(|zone| Some((Place::of_zone(zone)?.secret(zone.credential_scope())?, Subject::from(zone.id()))));
    let wanted = |(_, reader): &(Secret, Subject)| concerns(reader);
    let app_wanted = application(document, Some(environment), |name| restored(name).is_none()).into_iter().filter(wanted);
    let reads_app = application(document, Some(environment), |_| true).iter().any(wanted);
    let mut supplier_wanted = suppliers(document, environment, Scope::deploy(instances)).into_iter().chain(keys).chain(kubeconfigs(environment)).chain(meshes).chain(moving).filter(wanted).peekable();
    let app = OptionFuture::from(reads_app.then(|| Secrets::application(document, Some(environment), host)));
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
