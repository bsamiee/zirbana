use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site, Subject};
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::literal;
use zirbana::machine::Identity;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Segment};
use zirbana::route::{Edge, Visibility};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, hosted_service};
use zirbana_registry::AuthConfig;
use zirbana_secret_stores::doppler;

use super::AccountError;
use super::credentials::{CLOUDFLARE, DOPPLER_TOKEN, ROOT_KEY, Secret, app_variable, machine_variable};
use crate::host::Host;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Secrets {
    pub docker_auth_config: Option<SecretString>,
    pub names: BTreeMap<String, SecretString>,
}

impl Secrets {
    pub(crate) async fn read(token: &SecretString, project: &Name, config: &Name) -> Result<Self, AccountError> {
        let absent = || AccountError::Unavailable { target: format!("Doppler config `{config}` of project `{project}`"), missing: "secrets the token reads" };
        let mut names = doppler::Client::connect(token)?.download(project.as_ref(), config.as_ref()).await?.ok_or_else(absent)?;
        Ok(Self { docker_auth_config: names.remove(AuthConfig::VARIABLE), names })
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
        let login = (machine.reach() != Reach::Priced && !matches!(machine.connection.identity, Some(Identity::Agent { .. }))).then(|| Secret::Named(machine_variable(&machine.id)));
        iter::chain(Secret::of_capacity(&machine.capacity, None), login).map(move |secret| (secret, Subject::from(&machine.id)))
    });
    let retired = environment.retire_machines.iter().filter_map(|retired| Some((Secret::of_capacity(&retired.capacity, None)?, Subject::from(&retired.machine))));
    let declarations = environment.assets().map(|asset| (asset.address(), asset)).collect::<BTreeMap<_, _>>();
    let machines_by_id = environment.machines.iter().map(|machine| (&machine.id, &machine.capacity)).collect::<BTreeMap<_, _>>();
    let assets = declarations.iter().filter_map(|(address, asset)| {
        let located = if asset.machine().is_some() { asset } else { declarations.get(&asset.dependency()?)? };
        Some((Secret::of_capacity(machines_by_id.get(located.machine()?)?, located.credential_scope())?, Subject::Declared(address.clone())))
    });
    let state = document.state.iter().flat_map(|store| [(Secret::Named(literal!(VariableName, ROOT_KEY)), Subject::Backend), (Secret::from(store), Subject::Backend)]);
    let zones = environment.served_zones(&document.apps).into_iter().filter_map(|zone| Some((Secret::of_zone(zone)?, Subject::from(zone.id()))));
    let edges = environment.routes.iter().filter_map(|route| match (route.visibility, route.edge.as_ref(), route.zone.as_ref().or(environment.zone.as_ref())) {
        (Visibility::Public, Some(Edge::Tunnel(tunnel)), Some(DnsZone::Cloudflare(zone))) => Some((Secret::credential(tunnel.credential.as_ref(), CLOUDFLARE), Subject::from(&zone.id))),
        _ => None,
    });
    let backup = matches!(scope, Scope::Backup | Scope::Deploy(_));
    let storage = environment.backup.iter().filter(|_| backup).map(|backups| (Secret::from(&backups.store), Subject::from(&environment.id)));
    let mut wanted = machines.chain(retired).chain(assets).chain(state).chain(zones).chain(edges).chain(storage).collect::<BTreeSet<_>>();
    match scope {
        Scope::Access | Scope::Backup => return wanted,
        Scope::Repair => {
            let relational = ServiceKind::Resource(ResourceKind::Postgres);
            let overrides = environment.instances.iter().filter_map(|instance| instance.hosted.as_ref()).filter(|provider| provider.serves() == relational);
            wanted.extend(hosted_service(document, environment, relational).into_iter().chain(overrides).map(|provider| (Secret::from(provider), Subject::from(&environment.id))));
        }
        Scope::Deploy(offerings) => {
            wanted.extend(document.apps.iter().filter(|app| environment.apps.as_ref().is_none_or(|apps| apps.contains(&app.id))).flat_map(app_secrets));
            wanted.extend(offerings.into_iter().map(|(name, provider)| (Secret::from(provider), Subject::from(Segment::Instance(name.clone())))));
        }
    }
    let overlay = document.network.iter().map(|network| (Secret::from(network), Subject::Backend));
    let networks = environment.networks.iter().filter_map(|network| {
        let provider = network.provider.as_ref()?;
        Some((Secret::from(provider), Subject::from(&network.id)))
    });
    wanted.extend(overlay.chain(networks));
    wanted
}

fn app_secrets(app: &App) -> impl Iterator<Item = (Secret, Subject)> {
    app.exposed_settings()
        .filter(|(_, setting)| matches!(setting, Setting::Secret {}))
        .map(|(key, _)| (Secret::Named(app_variable(&app.id, key)), Subject::from(Address::from(&app.id).child(Segment::Setting(key.clone())))))
}

#[must_use]
pub fn input_variables(wanted: &BTreeSet<(Secret, Subject)>) -> BTreeSet<Cow<'_, str>> { wanted.iter().flat_map(|(secret, _)| secret.variables().chain(secret.ancillary_variables())).collect() }

pub fn unheld(wanted: impl IntoIterator<Item = (Secret, Subject)>, held: impl Fn(&str) -> bool, allow_ambient: bool) -> Result<(), NEVec<Refusal>> {
    let refused = wanted.into_iter().filter(|(secret, _)| !(secret.satisfied_by(&held) || allow_ambient && secret.ambient_capable() && !secret.variables().any(|key| held(&key))));
    NEVec::try_from_vec(refused.map(|(secret, reader)| unset(&secret, reader)).collect()).map_or(Ok(()), Err)
}

pub(crate) async fn load_inputs(document: &Document, named: &Environment, wanted: BTreeSet<(Secret, Subject)>, host: &Host) -> (Secrets, Vec<Refusal>, bool) {
    let is_managed = matches!(hosted_service(document, named, ServiceKind::SecretStore), Some(HostedService::DopplerProject {}));
    let (project, config) = (&document.backend, named.secret_configuration());
    let held = match (is_managed, &host.doppler_token) {
        (true, _) if wanted.is_empty() => Ok(Secrets::default()),
        (true, Some(token)) => Secrets::read(token, project, config).await.map_err(|error| error.to_string()),
        (true, None) => Err(format!("needs {DOPPLER_TOKEN} for Doppler project {project}, config {config}")),
        (false, _) => {
            let values = input_variables(&wanted).into_iter().filter_map(|name| Some((name.to_string(), std::env::var(name.as_ref()).ok()?.into())));
            Ok(Secrets { docker_auth_config: host.auth_config.clone(), names: values.collect() })
        }
    };
    match held {
        Ok(inputs) => {
            let values = inputs.names.into_iter().filter(|(_, value)| !value.expose_secret().is_empty()).collect::<BTreeMap<_, _>>();
            let missing = unheld(wanted, |name| values.contains_key(name), !is_managed).err().into_iter().flatten().collect();
            (Secrets { names: values, ..inputs }, missing, !is_managed)
        }
        Err(reason) => {
            let unread = wanted.into_iter().map(|(name, subject)| Site::from(subject).refuse(format!("{name} could not be read")));
            (Secrets::default(), iter::once(Site::from(Subject::Backend).refuse(reason)).chain(unread).collect(), false)
        }
    }
}

pub(crate) fn unset(secret: &Secret, reader: Subject) -> Refusal { Site::from(reader).refuse(format!("needs {secret}, which is not set")) }
