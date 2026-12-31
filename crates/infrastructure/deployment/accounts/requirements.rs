use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use nonempty_collections::NEVec;
use zirbana::app::source::Source;
use zirbana::builds::{Builder, Buildkit};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::hosting::HostedService;
use zirbana::literal;
use zirbana::machine::{Identity, Machine};
use zirbana::names::{Name, VariableName};
use zirbana::network::Provider;
use zirbana::program::ProgramKind;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::telemetry::AlertReceiver;
use zirbana::values::View;

use super::Secrets;
use super::credentials::{Cloudflare, Login, ROOT_KEY, Secret, cluster_variable, machine_variable};
use crate::network::ingress::{dns, edge};
use crate::observation::collection;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{refusal}")]
pub struct Missing {
    pub refusal: Refusal,
    pub credential: Option<Secret>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn required<'placement>(document: &Document, environment: &Environment, hosted: impl IntoIterator<Item = (&'placement Name, &'placement HostedService)>) -> BTreeSet<(Secret, Subject)> {
    let state = document.state.iter().flat_map(|store| [Secret::Named(literal!(VariableName, ROOT_KEY)), Secret::from(store)]).map(|secret| (secret, Subject::Backend));
    let keys = machine_keys(environment).map(|(machine, key)| (key, Subject::from(&machine.id)));
    chain!(suppliers(document, environment, hosted), keys, kubeconfigs(environment), application(document, Some(environment), |_| true), state).collect()
}

pub fn unheld(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, allow_ambient: bool) -> Result<(), NEVec<Refusal>> {
    let refused = missing(wanted, held, allow_ambient).map(|missing| missing.refusal);
    NEVec::try_from_vec(refused.collect()).map_or(Ok(()), Err)
}

pub(crate) fn missing(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, allow_ambient: bool) -> impl Iterator<Item = Missing> {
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
        let branches = backups.branches.as_ref().and_then(Secret::of_service).map(|secret| (secret, Subject::from(&environment.id)));
        iter::chain([(Secret::from(&backups.store), Subject::from(&environment.id))], branches)
    });
    let logins = servers.iter().filter_map(|(server, offering)| Some((Secret::of_service((*offering)?)?, server.clone()))).chain(stores).collect::<BTreeSet<_>>();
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

pub(crate) fn machine_keys(environment: &Environment) -> impl Iterator<Item = (&Machine, Secret)> {
    let logins = environment.hosts().filter(|machine| !matches!(machine.connection.identity, Some(Identity::Agent { .. })));
    logins.map(|machine| (machine, Secret::Named(machine_variable(&machine.id))))
}

pub(crate) fn kubeconfigs(environment: &Environment) -> impl Iterator<Item = (Secret, Subject)> {
    environment.clusters.iter().filter(|cluster| cluster.k3s().is_none()).map(|cluster| (Secret::Named(cluster_variable(&cluster.id)), Subject::from(&cluster.id)))
}

pub(crate) fn suppliers<'placement>(document: &Document, environment: &Environment, hosted: impl IntoIterator<Item = (&'placement Name, &'placement HostedService)>) -> BTreeSet<(Secret, Subject)> {
    let view = View { document, environment: Some(environment) };
    let machines = environment.machines.iter().map(|machine| (Address::from(&machine.id), machine.capacity.provider_scope()));
    let retired = environment.retire_machines.iter().map(|retired| (Address::from(&retired.machine), retired.capacity.provider_scope()));
    let assets = environment.assets().map(|asset| (asset.address(), environment.asset_site(asset).map(|site| site.scope)));
    let filesystems = environment.shared_filesystems.iter().map(|filesystem| (Address::from(&filesystem.id), filesystem.source.provider_scope()));
    let networks = environment.networks.iter().map(|network| (Address::from(&network.id), network.provider.as_ref().map(Provider::provider_scope)));
    let (routes, _) = view.addressed_routes();
    let zones = environment.served_zones(routes.iter().map(|(_, route)| route)).into_iter().chain(dns::adopted(environment).map(|(_, zone, _)| zone));
    let zones = zones.map(|zone| (Address::from(zone.id()), zone.provider_scope()));
    let placed = chain!(machines, retired, assets, filesystems, networks, zones).filter_map(|(address, scope)| Some((Secret::of(scope?)?, Subject::from(address))));
    let mesh = view.mesh().and_then(|mesh| Some((Secret::of(mesh.provider_scope()?)?, Subject::Backend)));
    let hosted = hosted.into_iter().filter_map(|(name, offering)| Some((Secret::of_service(offering)?, Subject::from(Segment::Instance(name.clone())))));
    let tunnels = edge::tunnels(environment).into_iter().map(|(address, (_, tunnel))| (Secret::credential(tunnel.credential.as_ref(), Cloudflare::SETS), Subject::from(address)));

    let rehearsal = environment.monitoring.as_ref().is_some_and(|monitoring| monitoring.rehearsals.is_some());
    let archives = environment.backup.iter().flat_map(|backups| {
        let is_scheduled = rehearsal || backups.schedule.or(backups.sanitized).is_some() || backups.lock.is_some();
        let deletion = backups.deletion.as_ref().filter(|policy| policy.on.is_some()).map(|policy| Secret::for_store(&backups.store, Some(&policy.credential)));
        chain!(is_scheduled.then(|| Secret::from(&backups.store)), deletion)
    });
    let external = environment.ingress.as_ref().and_then(|ingress| ingress.certificates.as_ref()?.authority.as_ref()?.external_account.as_ref());
    let own = archives.chain(external.map(|account| Secret::Named(account.key.clone()))).map(|secret| (secret, Subject::from(&environment.id)));

    let prefixes = view.builders().iter().filter_map(|builder| if let Builder::Buildkit(Buildkit { tls: Some(tls), .. }) = builder { tls.credential.as_ref() } else { None });
    let identities = prefixes.flat_map(identity_variables).filter_map(|name| Some(Secret::Named(name.parse().ok()?))).collect::<Vec<_>>();
    let built = document.apps.iter().filter(|app| environment.runs(&app.id) && !matches!(app.source, Source::Image(_)));
    let builders = built.flat_map(|app| identities.iter().map(move |secret| (secret.clone(), Subject::from(&app.id))));
    chain!(placed, mesh, hosted, tunnels, own, builders).collect()
}

// --- [APPLICATION]

pub(crate) fn application_names(document: &Document) -> BTreeSet<VariableName> {
    let environments = &document.environments;
    let received = document.views().flat_map(View::programs).flat_map(|program| program.secrets().map(|(name, _)| name.clone()).collect::<Vec<_>>());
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
    let headers = view.telemetry().into_iter().flat_map(|telemetry| telemetry.headers.values());
    let headers = headers.flat_map(|name| exporters.clone().chain(collector.clone()).map(move |reader| (Secret::Named(name.clone()), reader)));
    let alerts = environment.into_iter().flat_map(|named| named.alert_receivers().flat_map(AlertReceiver::variables).map(move |name| (Secret::Named(name.clone()), Subject::from(&named.id))));
    read.chain(headers).chain(alerts).collect()
}

pub(crate) fn identity_variables(prefix: &VariableName) -> [String; 2] { ["CERTIFICATE", "KEY"].map(|part| format!("{prefix}_{part}")) }

pub(crate) fn build_registry(source: &Source, publishes: bool) -> bool {
    match source {
        Source::Image(_) => false,
        Source::Dockerfile(_) => true,
        Source::Base(_) | Source::Files(_) => publishes || source.base().is_some_and(|base| base.package().images.is_some()),
    }
}
