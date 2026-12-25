use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::error::Report;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use zirbana::environment::{Backups, Environment};
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::literal;
use zirbana::machine::{Identity, Reach};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::doppler;
use zirbana_placement::services::{Instance, ServicePlacement, hosted_service};
use zirbana_registry::AuthConfig;

use super::AccountError;
use super::credentials::{CLOUDFLARE, DOPPLER, ROOT_KEY, Secret, app_variable, machine_variable};
use crate::host::Host;
use crate::ingress::{dns, edge};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Secrets {
    pub docker_auth_config: Option<SecretString>,
    pub names: BTreeMap<String, SecretString>,
    pub unread: Option<AccountError>,
}

impl Secrets {
    fn stated(values: impl IntoIterator<Item = (String, SecretString)>) -> Self {
        Self { names: values.into_iter().filter(|(_, value)| !value.expose_secret().trim().is_empty()).collect(), ..Self::default() }
    }

    pub(crate) fn inherited() -> Self { Self::stated(env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?.into())))) }

    pub(crate) async fn managed(host: &Host, project: &Name, config: &Name) -> Result<Self, AccountError> {
        let unset = || AccountError::MissingCredential { target: format!("Doppler project {project}, config {config}"), credential: Secret::credential(None, DOPPLER) };
        Self::read(host.doppler_token.as_ref().ok_or_else(unset)?, project, config).await
    }

    pub(crate) async fn read(token: &SecretString, project: &Name, config: &Name) -> Result<Self, AccountError> {
        let absent = || AccountError::Unavailable { target: format!("Doppler config `{config}` of project `{project}`"), missing: "secrets the token reads" };
        let mut held = Self::stated(doppler::Client::connect(token.expose_secret())?.download(project.as_ref(), config.as_ref()).await?.ok_or_else(absent)?);
        Ok(Self { docker_auth_config: held.names.remove(AuthConfig::VARIABLE), ..held })
    }
}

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
    pub fn deploy(instances: &'placement [Instance<impl ServicePlacement>]) -> Self {
        Self::Deploy(instances.iter().filter_map(|instance| Some((instance.name(), instance.placed.provider()?))).collect())
    }
}

#[must_use]
pub fn required(document: &Document, environment: &Environment, scope: Scope<'_>) -> BTreeSet<(Secret, Subject)> {
    let logins = environment.machines.iter().filter(|machine| machine.reach() != Reach::Priced && !matches!(machine.connection.identity, Some(Identity::Agent { .. })));
    let logins = logins.map(|machine| (Secret::Named(machine_variable(&machine.id)), Subject::from(&machine.id)));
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
    let operated: Vec<_> = match scope {
        Scope::Access => Vec::new(),
        Scope::Backup => environment.backup.iter().map(copies).collect(),
        Scope::Repair => {
            let relational = ServiceKind::Resource(ResourceKind::Postgres);
            let stated = environment.instances.iter().filter_map(|instance| instance.hosted.as_ref()).filter(|offering| offering.terms().serves == relational);
            let offerings = hosted_service(document, environment, relational).into_iter().chain(stated);
            offerings.map(|offering| (Secret::from(offering), Subject::from(&environment.id))).chain(networks).chain(environment.backup.iter().map(copies)).collect()
        }
        Scope::Deploy(offerings) => {
            let services = offerings.into_iter().map(|(name, offering)| (Secret::from(offering), Subject::from(Segment::Instance(name.clone()))));
            let scheduled = environment.backup.iter().filter(|backups| backups.schedule.is_some()).map(copies);
            let mesh = document.network.iter().map(|mesh| (Secret::from(mesh), Subject::Backend));
            let apps = document.apps.iter().filter(|app| environment.runs(&app.id));
            let builds = apps.clone().filter_map(|app| Some((app, app.source.base()?.package())));
            let builds = builds.flat_map(|(app, package)| package.secrets.iter().map(move |name| (Secret::Named(name.clone()), Subject::from(&app.id))));
            let settings = apps.flat_map(|app| app.secrets().map(move |key| (app, key)));
            let settings = settings.map(|(app, key)| (Secret::Named(app_variable(&app.id, key)), Subject::from(Address::from(&app.id).child(Segment::Setting(key.clone())))));
            let headers = crate::observation::settings(document, Some(environment)).into_iter().flat_map(|telemetry| telemetry.headers.values());
            let headers = headers.map(|held| (Secret::Named(held.clone()), Subject::Backend));
            services.chain(scheduled).chain(mesh).chain(networks).chain(builds).chain(settings).chain(headers).collect()
        }
    };
    logins.chain(capacities).chain(assets).chain(backing(document)).chain(zones).chain(tunnels).chain(operated).collect()
}

fn backing(document: &Document) -> impl Iterator<Item = (Secret, Subject)> {
    document.state.iter().flat_map(|store| [Secret::Named(literal!(VariableName, ROOT_KEY)), Secret::from(store)]).map(|secret| (secret, Subject::Backend))
}

#[must_use]
pub fn input_variables(wanted: &BTreeSet<(Secret, Subject)>) -> BTreeSet<Cow<'_, str>> { wanted.iter().flat_map(|(secret, _)| secret.variables().chain(secret.ancillary_variables())).collect() }

pub fn unheld(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, allow_ambient: bool) -> Result<(), NEVec<Refusal>> {
    let refused = wanted.into_iter().filter(|(secret, _)| !secret.is_supplied(&held, allow_ambient));
    NEVec::try_from_vec(refused.map(|(secret, reader)| unset(&secret, reader)).collect()).map_or(Ok(()), Err)
}

pub(crate) async fn load_inputs(document: &Document, named: &Environment, wanted: BTreeSet<(Secret, Subject)>, host: &Host) -> (Secrets, Vec<Refusal>, bool) {
    let is_managed = matches!(hosted_service(document, named, ServiceKind::SecretStore), Some(HostedService::DopplerProject {}));
    let read = match (is_managed, &host.doppler_token) {
        (false, _) => Ok(Secrets::inherited()),
        (true, None) if wanted.is_empty() => Ok(Secrets::default()),
        (true, _) => Secrets::managed(host, &document.backend, named.secret_configuration()).await,
    };
    let held = read.unwrap_or_else(|error| Secrets { unread: Some(error), ..Secrets::default() });
    let held = Secrets { docker_auth_config: held.docker_auth_config.or_else(|| host.auth_config.clone()), ..held };
    let missing = match &held.unread {
        Some(error) => {
            let unread = wanted.into_iter().map(|(secret, reader)| Site::from(reader).refuse(format!("{secret} could not be read")));
            iter::once(Site::from(Subject::Backend).refuse(Report::new(error).to_string())).chain(unread).collect()
        }
        None => {
            let is_held = |name: &str| held.names.contains_key(name);
            let (stored, others): (Vec<_>, Vec<_>) = wanted.into_iter().partition(|asked| backing(document).any(|stated| stated == *asked));
            let is_stated = |name: &str| is_held(name) || env::var(name).is_ok_and(|value| !value.trim().is_empty());
            [unheld(stored, is_stated, true), unheld(others, is_held, !is_managed)].into_iter().filter_map(Result::err).flatten().collect()
        }
    };
    (held, missing, !is_managed)
}

pub(crate) fn unset(secret: &Secret, reader: Subject) -> Refusal { Site::from(reader).refuse(format!("needs {secret}, which is not set")) }
