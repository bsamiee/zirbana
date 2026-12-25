use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use url::{Host, Url};
use validated::Validated;
use zirbana::app::App;
use zirbana::errors::Subject;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::ProcessReference;
use zirbana::resource::connection::{Property, properties};

use crate::PlanError;
use crate::catalog::{ServiceEngine, interface};
use crate::errors::service;
use crate::postgres::{EngineRole, engine_role};
use crate::services::ServicePlacement;

// --- [MODULES] -------------------------------------------------------------------------

mod bindings;
mod endpoints;

pub use bindings::{Binding, Bindings, ServiceBinding};
pub use endpoints::{Access, HostedEndpoint, NamedPool, PostgresPool, ServiceEndpoint, Serving, Tls};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Connection<'share> {
    Database { native_name: &'share str, login: &'share str, password: &'share SecretString, reader: &'share SecretString },
    Prefix { native_name: &'share str, password: &'share SecretString },
    Bucket { native_name: &'share str, id: &'share SecretString, secret: &'share SecretString },
    Queue { name: &'share str, role: &'share str, database: &'share str, password: &'share SecretString },
    Stream { native_name: &'share str, app: &'share Name, password: &'share SecretString },
}

#[derive(Debug, Clone, Copy)]
pub enum Credential<'kept> {
    Password(&'kept SecretString),
    Key { id: &'kept SecretString, secret: &'kept SecretString },
}

impl<P: ServicePlacement> Bindings<'_, P> {
    pub fn connect(
        &self,
        document: &Document,
        app: &App,
        kept: &BTreeMap<Name, Serving<'_>>,
        access: Access<'_>,
        processes: &BTreeMap<ProcessReference, Host<String>>,
    ) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
        let connections = app.connections().map(|(key, need)| {
            let variables = need.fields.into_iter().map(|field| (field.property, field.variable));
            match self.bind(app, key, need.request)? {
                Binding::Process(reference) => process_values(document, reference, access, processes, variables),
                Binding::Service(service) => {
                    let name = service.instance.name();
                    let served = kept.get(name).ok_or_else(|| PlanError::unrecorded(name))?;
                    let connection = service.connection(app, need.request, &served.credentials)?;
                    addressed(connection, need.kind, name, &service.instance.placed, served.endpoint, access, variables)
                }
            }
        });
        connections.collect::<Validated<Vec<_>, _>>().map(|values| values.into_iter().flatten().collect()).ok()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn outputs(
    connection: Connection<'_>,
    category: ServiceKind,
    instance: &Name,
    engine: ServiceEngine,
    loopback: &BTreeMap<NonZero<u16>, NonZero<u16>>,
) -> Result<Vec<(Property, SecretString)>, PlanError> {
    addressed(connection, category, instance, &engine, ServiceEndpoint::Machine(loopback), Access::Loopback, properties(category).iter().map(|&property| (property, property)))
}

fn addressed<K>(
    connection: Connection<'_>,
    category: ServiceKind,
    instance: &Name,
    offering: &impl ServicePlacement,
    target: ServiceEndpoint<'_>,
    access: Access<'_>,
    properties: impl IntoIterator<Item = (Property, K)>,
) -> Result<Vec<(K, SecretString)>, PlanError> {
    let engine = offering.engine();
    let malformed = |reason: String| PlanError::unconnected(service(instance), reason);
    let absent = |property| PlanError::unconnected(service(instance), format!("supplies no {property} value for {category}"));
    let endpoint = endpoints::endpoint(category, instance, engine, target, access)?;
    let (host, port, tls) = (&endpoint.host, endpoint.port, endpoint.tls != Tls::Disabled);
    let relational = match connection {
        Connection::Database { native_name, login, password, .. } => Some((login, password, native_name)),
        Connection::Stream { native_name, password, .. } => Some((native_name, password, native_name)),
        Connection::Queue { role, database, password, .. } => Some((role, password, database)),
        Connection::Prefix { .. } | Connection::Bucket { .. } => None,
    };
    let value = |property| {
        let postgres = |user: &str, password: &SecretString, database: &str| {
            let (server, listening, database) = match (property, &endpoint.pool, &endpoint.reader) {
                (Property::PoolUrl, pool, _) => pool.as_ref().and_then(|pool| pool.endpoint(database, user)).ok_or_else(|| absent(property))?,
                (Property::ReadUrl, _, Some((reader, listening))) => (reader, *listening, database),
                _ => (host, port, database),
            };
            located("postgresql", server, listening, user, password, database, Some(endpoint.tls)).map_err(malformed)
        };
        let text = match (connection, property) {
            (_, Property::Tls) => tls.to_string(),
            (Connection::Database { password, .. } | Connection::Prefix { password, .. }, Property::Password) => return Ok(password.clone()),
            (Connection::Bucket { secret, .. }, Property::SecretAccessKey) => return Ok(secret.clone()),
            (Connection::Bucket { id, .. }, Property::AccessKeyId) => return Ok(id.clone()),
            (_, Property::Url | Property::PoolUrl) if let Some((user, password, database)) = relational => return postgres(user, password, database),
            (Connection::Database { native_name, login, reader, .. }, Property::ReadUrl) => return postgres(&engine_role(login, EngineRole::Reader), reader, native_name),
            (Connection::Prefix { native_name, password }, Property::Url) => return located(if tls { "rediss" } else { "redis" }, host, port, native_name, password, "", None).map_err(malformed),
            (Connection::Database { .. } | Connection::Prefix { .. }, Property::Host) => host_name(host),
            (Connection::Database { .. } | Connection::Prefix { .. }, Property::Port) => port.to_string(),
            (Connection::Database { login, .. }, Property::User) => (*login).to_owned(),
            (Connection::Database { native_name, .. }, Property::Database)
            | (Connection::Prefix { native_name, .. }, Property::User)
            | (Connection::Bucket { native_name, .. }, Property::Bucket)
            | (Connection::Stream { native_name, .. }, Property::Name) => native_name.to_owned(),
            (Connection::Prefix { native_name, .. }, Property::Prefix) => format!("{native_name}:"),
            (Connection::Bucket { .. }, Property::Endpoint) =>
                Url::parse(&format!("{}://{host}:{port}", if tls { "https" } else { "http" })).map_err(|source| malformed(source.to_string()))?.origin().ascii_serialization(),
            (Connection::Bucket { .. }, Property::Region) => endpoint.region.clone().ok_or_else(|| absent(property))?,
            (Connection::Bucket { .. }, Property::ForcePathStyle) => (!matches!(offering.provider(), Some(HostedService::AwsObjectStorage(_) | HostedService::DigitaloceanSpaces(_)))).to_string(),
            (Connection::Bucket { .. }, Property::RequestChecksumCalculation) =>
                if matches!(offering.provider(), Some(HostedService::AwsObjectStorage(_))) { "WHEN_SUPPORTED" } else { "WHEN_REQUIRED" }.to_owned(),
            (Connection::Queue { .. } | Connection::Stream { .. }, Property::Store) => engine.or(interface(category).instance.map(|(_, default)| default)).ok_or_else(|| absent(property))?.to_string(),
            (Connection::Queue { name, .. }, Property::Name) => name.to_owned(),
            (Connection::Stream { app, .. }, Property::App) => app.to_string(),
            _ => return Err(absent(property)),
        };
        Ok(SecretString::from(text))
    };
    properties.into_iter().map(|(property, key)| value(property).map(|value| (key, value))).collect()
}

fn process_values(
    document: &Document,
    reference: &ProcessReference,
    access: Access<'_>,
    processes: &BTreeMap<ProcessReference, Host<String>>,
    variables: impl Iterator<Item = (Property, VariableName)>,
) -> Result<Vec<(VariableName, SecretString)>, PlanError> {
    let absent = |reason: &str| PlanError::unconnected(Subject::from(reference), reason);
    let app = document.apps.iter().find(|declared| declared.id == reference.app);
    let (app, process) = app.and_then(|app| Some((app, app.process(&reference.process)?))).ok_or_else(|| absent("has no reachable endpoint"))?;
    let port = app.serving_port(process).ok_or_else(|| absent("has no serving port"))?;
    let host = processes.get(reference).cloned().unwrap_or_else(|| match access {
        Access::Loopback => Host::Ipv4(Ipv4Addr::LOCALHOST),
        Access::Bridge { .. } | Access::Private { .. } => Host::Domain(reference.hostname().to_string()),
    });
    let endpoint = Url::parse(&format!("http://{host}:{port}")).map_err(|source| absent(&source.to_string()))?;
    let values = variables.filter_map(|(property, variable)| {
        let value = match property {
            Property::Host => host_name(&host),
            Property::Port => port.to_string(),
            Property::Url => endpoint.as_str().to_owned(),
            _ => return None,
        };
        Some((variable, SecretString::from(value)))
    });
    Ok(values.collect())
}

fn host_name(host: &Host<String>) -> String { host.to_string().trim_matches(['[', ']']).to_owned() }

fn located(scheme: &str, host: &Host<String>, port: NonZero<u16>, user: &str, password: &SecretString, path: &str, tls: Option<Tls>) -> Result<SecretString, String> {
    let mut url = Url::parse(&format!("{scheme}://{host}:{port}")).map_err(|source| source.to_string())?;
    let refused = |()| format!("is at {scheme}://{host}:{port}, which holds no login or path");
    if !path.is_empty() {
        url.path_segments_mut().map_err(refused)?.push(path);
    }
    url.set_username(user).map_err(refused)?;
    url.set_password(Some(password.expose_secret())).map_err(refused)?;
    tls.into_iter().for_each(|tls| _ = url.query_pairs_mut().append_pair("sslmode", &tls.to_string()));
    Ok(SecretString::from(String::from(url)))
}
