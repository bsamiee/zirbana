use std::collections::BTreeSet;

use futures::{FutureExt, future::OptionFuture};
use itertools::{Itertools, chain};
use zirbana::View;
use zirbana::app::source::Source;
use zirbana::builds::{Builder, Buildkit};
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::HostedService;
use zirbana::machine::{Identity, Machine};
use zirbana::names::{Name, VariableName};
use zirbana::network::Provider;
use zirbana::program::ProgramKind;
use zirbana::project::Document;
use zirbana::provider::{ProviderAccount, ProviderScope};
use zirbana::reference::{Address, Origin, Segment};
use zirbana::telemetry::AlertReceiver;
use zirbana_placement::placement::Intent;
use zirbana_placement::selection::Selection;
use zirbana_placement::services::ServicePlacement;

use crate::accounts::credentials::{Secret, cluster_variable, identity_variables, machine_variable};
use crate::accounts::{MissingCredential, Secrets};
use crate::application::image::build_registry;
use crate::network::ingress::{dns, edge};
use crate::plan::Planner;
use crate::state::Snapshot;
use crate::{Cause, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{refusal}")]
pub struct Missing {
    pub refusal: Refusal,
    pub credential: Result<Secret, String>,
}

impl Missing {
    pub(super) fn explains(&self, subject: &Address, cause: &Cause) -> bool {
        let is_cause = match &self.credential {
            Ok(credential) => cause.find().is_some_and(|MissingCredential(absent)| absent == credential),
            Err(unread) => cause.reason().to_string().ends_with(unread),
        };
        is_cause && self.refusal.at.subject.contains(subject)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Planner<'_> {
    pub(super) async fn secrets(&self, intent: &Intent, selection: &Selection, stored: Option<&Snapshot>) -> (Secrets, Vec<Missing>) {
        let (environment, view) = (self.environment, &self.view);
        let released = |name: &Name| self.intended.releases.get(name);
        let is_read = |(_, reader): &(Option<Secret>, Address)| *reader.root() == Segment::Backend || self.is_about(selection, &intent.routes, |_| true, reader);
        let wanted = |secrets: BTreeSet<(Secret, Address)>| secrets.into_iter().map(|(secret, reader)| (Some(secret), reader)).filter(is_read).collect_vec();

        let hosted = intent.resources.instances.iter().filter_map(|instance| Some((instance.name(), instance.hosting.provider()?)));
        let signs_in = |machine: &Machine| !stored.and_then(|state| state.ssh_keys.get(machine.id.name())).is_some_and(|key| key.accepts(machine));
        let declared = view.mesh().map(ToString::to_string);
        let meshes = stored.into_iter().flat_map(Snapshot::mesh_accounts).filter(|(_, mesh)| declared.as_ref() != Some(&mesh.to_string()));
        let meshes = meshes.filter_map(|(id, mesh)| Some((Secret::of(mesh.provider_scope()?)?, Address::from(Segment::Mesh(id)))));
        let moving = stored.into_iter().flat_map(|state| state.moving_zones(environment));
        let moving = moving.filter_map(|zone| Some((Secret::of(zone.provider_scope()?)?, Address::from(zone.id()))));
        let retiring = environment.retire_machines.iter().filter_map(|retired| {
            let machine = Address::from(&retired.machine);
            Some((Secret::of(stored?.recorded_capacity(&machine)?.provider_scope()?)?, machine))
        });
        let publishes = view.repository().is_some();
        let pulling = view.apps().filter(|app| released(app.id.name()).map_or_else(|| build_registry(&app.source, publishes), |release| release.contents.repository.is_some()));
        let pulling = pulling.map(|app| (None, Address::from(&app.id))).filter(is_read);
        let logins = pulling.chain(wanted(chain!(suppliers(view, hosted, signs_in), meshes, moving, retiring).collect())).collect_vec();

        let reads_app = !wanted(application(view, |_| true)).is_empty();
        let app = Secrets::application_if(view, self.run, self.host, reads_app);
        let supplier = OptionFuture::from((!logins.is_empty()).then(|| Secrets::read(self.secret_sources().suppliers, &self.run.reads, self.host)));
        let supplier = supplier.map(|read| read.unwrap_or_else(|| Ok(Secrets::default())));
        let ((app, missing), (_, unsupplied)) = tokio::join!(diagnosed(app, wanted(application(view, |name| released(name).is_none()))), diagnosed(supplier, logins));
        (app, missing.into_iter().chain(unsupplied).collect())
    }
}

async fn diagnosed(reading: impl Future<Output = Result<Secrets, DeploymentError>>, required: Vec<(Option<Secret>, Address)>) -> (Secrets, Vec<Missing>) {
    match reading.await {
        Ok(held) => {
            let required = required.into_iter().filter_map(|(secret, reader)| Some((secret?, reader)));
            let absent = missing(required, &held).collect();
            (held, absent)
        }
        Err(error) => {
            let unread = required.into_iter().map(|(secret, reader)| {
                let login = secret.map_or_else(|| "registry credentials".to_owned(), |secret| secret.to_string());
                Missing { refusal: Site::from(reader).refuse(format!("{login} could not be read. {error}")), credential: Err(error.to_string()) }
            });
            (Secrets::default(), unread.collect())
        }
    }
}

pub fn unheld(wanted: impl IntoIterator<Item = (Secret, Address)>, held: &Secrets) -> impl Iterator<Item = Refusal> { missing(wanted, held).map(|missing| missing.refusal) }

fn missing(wanted: impl IntoIterator<Item = (Secret, Address)>, held: &Secrets) -> impl Iterator<Item = Missing> {
    let absent = wanted.into_iter().filter(move |(secret, _)| !secret.is_supplied(held));
    absent.map(|(secret, reader)| Missing { refusal: secret.unset(reader), credential: Ok(secret) })
}

// --- [SUPPLIERS]

fn suppliers<'placement>(view: &View<'_>, hosted: impl IntoIterator<Item = (&'placement Name, &'placement HostedService)>, signs_in: impl Fn(&Machine) -> bool) -> BTreeSet<(Secret, Address)> {
    let environment = view.environment;
    let machines = environment.machines.iter().map(|machine| (Address::from(&machine.id), machine.capacity.provider_scope()));
    let assets = environment.assets().map(|asset| (asset.address(), environment.asset_site(asset).map(|site| site.scope)));
    let filesystems = environment.shared_filesystems.iter().map(|filesystem| (Address::from(&filesystem.id), filesystem.source.provider_scope()));
    let networks = environment.networks.iter().map(|network| (Address::from(&network.id), network.provider.as_ref().map(Provider::provider_scope)));
    let zones = view.served_zones().into_iter().chain(dns::declared(environment).into_values().filter(|(_, origin)| matches!(origin, Origin::Adopt { .. })).map(|(zone, _)| zone));
    let zones = zones.map(|zone| (Address::from(zone.id()), zone.provider_scope()));
    let placed = chain!(machines, assets, filesystems, networks, zones).filter_map(|(address, scope)| Some((Secret::of(scope?)?, address)));
    let mesh = view.mesh().and_then(|mesh| Some((Secret::of(mesh.provider_scope()?)?, Address::from(Segment::Backend))));
    let hosted = hosted.into_iter().filter_map(|(name, offering)| Some((Secret::of_service(offering)?, Address::from(Segment::Instance(name.clone())))));
    let tunnels = edge::tunnels(environment).into_iter().filter_map(|(address, (_, tunnel))| {
        let scope = ProviderScope { credential: tunnel.credential.as_ref(), account: ProviderAccount::Cloudflare { account: None }, .. };
        Some((Secret::of(scope)?, address))
    });

    let keys = environment.hosts().filter(|machine| signs_in(machine) && !matches!(machine.connection.identity, Some(Identity::Agent { .. })));
    let keys = keys.map(|machine| (Secret::Named(machine_variable(&machine.id)), Address::from(&machine.id)));
    let clusters = environment.clusters.iter().filter(|cluster| cluster.k3s().is_none()).map(|cluster| (Secret::Named(cluster_variable(&cluster.id)), Address::from(&cluster.id)));

    let archives = environment.backup.iter().flat_map(|backups| {
        let is_scheduled = backups.rehearsals.is_some() || backups.schedule.or(backups.sanitized).is_some() || backups.lock.is_some();
        let deletion = backups.deletion.as_ref().filter(|policy| policy.on.is_some()).map(|policy| Secret::for_store(&backups.store, Some(&policy.credential)));
        chain!(is_scheduled.then(|| Secret::from(&backups.store)), deletion)
    });
    let external = environment.ingress.as_ref().and_then(|ingress| ingress.certificates.as_ref()?.authority.as_ref()?.external_account.as_ref());
    let own = archives.chain(external.map(|account| Secret::Named(account.key.clone()))).map(|secret| (secret, Address::from(&environment.id)));

    let prefixes = view.builders().iter().filter_map(|builder| if let Builder::Buildkit(Buildkit { tls: Some(tls), .. }) = builder { tls.credential.as_ref() } else { None });
    let identities = prefixes.flat_map(identity_variables).map(Secret::Named).collect::<Vec<_>>();
    let built = view.apps().filter(|app| !matches!(app.source, Source::Image(_)));
    let builders = built.flat_map(|app| identities.iter().map(move |secret| (secret.clone(), Address::from(&app.id))));
    chain!(placed, mesh, hosted, tunnels, keys, clusters, own, builders).collect()
}

// --- [APPLICATION]

pub(crate) fn application_names(document: &Document) -> BTreeSet<VariableName> {
    let environments = &document.environments;
    let received = document.views().flat_map(|view| view.programs()).flat_map(|program| program.secrets().map(|(name, _)| name.clone()).collect::<Vec<_>>());
    let headers = document.telemetry.iter().chain(environments.iter().filter_map(|named| named.telemetry.as_ref())).flat_map(|telemetry| telemetry.headers.values());
    let alerts = environments.iter().flat_map(|named| &named.receivers).flat_map(AlertReceiver::variables);
    received.chain(headers.chain(alerts).cloned()).collect()
}

pub(crate) fn application(view: &View<'_>, building: impl Fn(&Name) -> bool) -> BTreeSet<(Secret, Address)> {
    let environment = view.environment;
    let programs = view.programs();
    let read = programs.iter().flat_map(|program| {
        let secrets = program.secrets();
        match program.kind {
            ProgramKind::Process(..) | ProgramKind::Container(_) | ProgramKind::Daemon(_) => secrets.map(|(name, reader)| (Secret::Named(name.clone()), reader)).collect(),
            ProgramKind::Build(app) if building(app.id.name()) => secrets.map(|(name, _)| (Secret::Named(name.clone()), Address::from(&app.id))).collect(),
            ProgramKind::Build(_) | ProgramKind::Command(_) => Vec::new(),
        }
    });
    let collector = environment.is_observed().then(|| Address::from(Segment::Backend));
    let is_shared = !environment.effective_collection().stores.is_empty();
    let exporters = view.apps().filter(|app| !is_shared && !matches!(app.source, Source::Files(_))).map(|app| Address::from(&app.id));
    let headers = view.telemetry().into_iter().flat_map(|telemetry| telemetry.headers.values());
    let headers = headers.flat_map(|name| exporters.clone().chain(collector.clone()).map(move |reader| (Secret::Named(name.clone()), reader)));
    let alerts = environment.alert_receivers().flat_map(AlertReceiver::variables).map(|name| (Secret::Named(name.clone()), Address::from(&environment.id)));
    read.chain(headers).chain(alerts).collect()
}
