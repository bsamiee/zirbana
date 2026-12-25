use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use url::{Host, Origin, ParseError, Url};
use validated::Validated;
use zirbana::app::App;
use zirbana::errors::Subject;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::ProcessReference;
use zirbana::resource::connection::{Interface, Property, properties};

use crate::PlanError;
use crate::catalog::ServiceEngine;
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

impl Connection<'_> {
    fn values(self, instance: &Name, endpoint: &HostedEndpoint, supplier: Option<&HostedService>) -> Result<BTreeMap<Property, SecretString>, ParseError> {
        let (secured, encrypted, verified) = match endpoint.tls {
            Tls::Disabled => ("", "false", "sslmode=disable".to_owned()),
            Tls::Require => ("s", "true", "sslmode=require".to_owned()),
            Tls::Verified { .. } => ("s", "true", format!("sslmode=verify-full&sslrootcert={}", authority(instance))),
        };
        let primary = (&endpoint.host, endpoint.port);
        let text = |property, value: &str| (property, Some(SecretString::from(value)));
        let [host, port] = located(primary.0, primary.1);
        let tls = text(Property::Tls, encrypted);
        let database_url = |property, at: (&Host<String>, NonZero<u16>), login: (&str, &SecretString), database: &str| {
            let mut url = login_url("postgresql", at, login, Some(database))?;
            url.set_query(Some(&verified));
            Ok::<_, ParseError>(text(property, url.as_str()))
        };
        let database_urls = |login @ (user, _): (&str, &SecretString), database: &str| {
            let pooled = endpoint.pool.as_ref().and_then(|pool| pool.endpoint(database, user)).map(|(pooler, listens, pooled)| database_url(Property::PoolUrl, (pooler, listens), login, pooled));
            Ok::<_, ParseError>([database_url(Property::Url, primary, login, database)?, pooled.unwrap_or(Ok((Property::PoolUrl, None)))?])
        };
        let store = text(Property::Store, ServiceEngine::Postgres.into());
        Ok(match self {
            Self::Database { native_name, login, password, reader } => {
                let replica = endpoint.reader.as_ref().map_or(primary, |(reading, listens)| (reading, *listens));
                let (user, secret, database) = (text(Property::User, login), text(Property::Password, password.expose_secret()), text(Property::Database, native_name));
                let read_url = database_url(Property::ReadUrl, replica, (&engine_role(login, EngineRole::Reader), reader), native_name)?;
                let [url, pool_url] = database_urls((login, password), native_name)?;
                supplied::<{ Interface::RelationalDatabase.properties().len() }>([host, port, user, secret, database, url, pool_url, read_url, tls])
            }
            Self::Queue { name, role, database, password } => {
                let [url, pool_url] = database_urls((role, password), database)?;
                supplied::<{ Interface::Queue.properties().len() }>([store, url, pool_url, text(Property::Name, name), tls])
            }
            Self::Stream { native_name, app, password } => {
                let [url, pool_url] = database_urls((native_name, password), native_name)?;
                supplied::<{ Interface::Stream.properties().len() }>([store, url, pool_url, text(Property::Name, native_name), text(Property::App, app.as_ref()), tls])
            }
            Self::Prefix { native_name, password } => {
                let (user, secret, prefix) = (text(Property::User, native_name), text(Property::Password, password.expose_secret()), text(Property::Prefix, &format!("{native_name}:")));
                let url = login_url(&format!("redis{secured}"), primary, (native_name, password), None)?;
                supplied::<{ Interface::Cache.properties().len() }>([host, port, user, secret, prefix, text(Property::Url, url.as_str()), tls])
            }
            Self::Bucket { native_name, id, secret } => {
                let (path_style, checksums) = match supplier {
                    Some(HostedService::AwsObjectStorage(_)) => ("false", "WHEN_SUPPORTED"),
                    Some(HostedService::DigitaloceanSpaces(_)) => ("false", "WHEN_REQUIRED"),
                    _ => ("true", "WHEN_REQUIRED"),
                };
                supplied::<{ Interface::ObjectStorage.properties().len() }>([
                    text(Property::Endpoint, &Origin::Tuple(format!("http{secured}"), endpoint.host.clone(), endpoint.port.get()).ascii_serialization()),
                    (Property::Region, endpoint.region.as_deref().map(SecretString::from)),
                    text(Property::Bucket, native_name),
                    text(Property::AccessKeyId, id.expose_secret()),
                    text(Property::SecretAccessKey, secret.expose_secret()),
                    tls,
                    text(Property::ForcePathStyle, path_style),
                    text(Property::RequestChecksumCalculation, checksums),
                ])
            }
        })
    }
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
            let (subject, values) = match self.bind(app, key, need.request)? {
                Binding::Process(reference) => (Subject::from(reference), Ok(process_values(document, reference, access, processes)?)),
                Binding::Service(bound) => {
                    let (name, placed) = (bound.instance.name(), &bound.instance.placed);
                    let served = kept.get(name).ok_or_else(|| PlanError::unrecorded(name))?;
                    let connection = bound.connection(app, need.request, &served.credentials)?;
                    let endpoint = endpoints::endpoint(need.kind, name, placed.engine(), served.endpoint, access)?;
                    (service(name), connection.values(name, &endpoint, placed.provider()))
                }
            };
            selected((&subject, need.kind), values, need.fields.into_iter().map(|field| (field.property, field.variable)))
        });
        connections.collect::<Validated<Vec<_>, _>>().map(|values| values.into_iter().flatten().collect()).ok()
    }

    #[must_use]
    pub fn authorities(&self, app: &App, kept: &BTreeMap<Name, Serving<'_>>) -> BTreeMap<String, String> {
        let servers = self.resolve(app).filter_map(|(_, _, binding)| match binding {
            Ok(Binding::Service(bound)) => Some(bound.instance.name()),
            Ok(Binding::Process(_)) | Err(_) => None,
        });
        let verified = servers.filter_map(|name| match kept.get(name)?.endpoint {
            ServiceEndpoint::Hosted(HostedEndpoint { tls: Tls::Verified { authority: trusted }, .. }) => Some((authority(name), trusted.clone())),
            ServiceEndpoint::Hosted(_) | ServiceEndpoint::Machine(_) => None,
        });
        verified.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn authority(instance: &Name) -> String { format!("/etc/ssl/{instance}.pem") }

pub fn outputs(
    connection: Connection<'_>,
    category: ServiceKind,
    instance: &Name,
    engine: ServiceEngine,
    loopback: &BTreeMap<NonZero<u16>, NonZero<u16>>,
) -> Result<Vec<(Property, SecretString)>, PlanError> {
    let endpoint = endpoints::endpoint(category, instance, Some(engine), ServiceEndpoint::Machine(loopback), Access::Loopback)?;
    selected((&service(instance), category), connection.values(instance, &endpoint, None), properties(category).iter().map(|&property| (property, property)))
}

fn process_values(document: &Document, reference: &ProcessReference, access: Access<'_>, processes: &BTreeMap<ProcessReference, Host<String>>) -> Result<BTreeMap<Property, SecretString>, PlanError> {
    let unconnected = |reason: &str| PlanError::unconnected(Subject::from(reference), reason);
    let app = document.apps.iter().find(|declared| declared.id == reference.app);
    let (app, process) = app.and_then(|app| Some((app, app.process(&reference.process)?))).ok_or_else(|| unconnected("is not declared"))?;
    let serving = app.serving_port(process).ok_or_else(|| unconnected("listens on no port"))?;
    let (host, port) = match (processes.get(reference), access) {
        (Some(host), _) => (host.clone(), serving),
        (None, Access::Loopback) => (Host::Ipv4(Ipv4Addr::LOCALHOST), process.port.ok_or_else(|| unconnected("has no fixed port on this computer. State its `port`"))?),
        (None, Access::Bridge { .. } | Access::Private { .. }) => (Host::Domain(reference.hostname().to_string()), serving),
    };
    let [name, listening] = located(&host, port);
    let url = format!("{}/", Origin::Tuple("http".to_owned(), host, port.get()).ascii_serialization());
    Ok(supplied::<{ Interface::Process.properties().len() }>([name, listening, (Property::Url, Some(url.into()))]))
}

fn supplied<const LISTED: usize>(values: [(Property, Option<SecretString>); LISTED]) -> BTreeMap<Property, SecretString> {
    values.into_iter().filter_map(|(property, value)| Some((property, value?))).collect()
}

fn selected<K>(
    (subject, category): (&Subject, ServiceKind),
    values: Result<BTreeMap<Property, SecretString>, ParseError>,
    wanted: impl IntoIterator<Item = (Property, K)>,
) -> Result<Vec<(K, SecretString)>, PlanError> {
    let values = values.map_err(|source| PlanError::unconnected(subject.clone(), format!("has an address no URL can hold: {source}")))?;
    let absent = |property| PlanError::unconnected(subject.clone(), format!("supplies no {property} value for {category}"));
    wanted.into_iter().map(|(property, key)| values.get(&property).map(|value| (key, value.clone())).ok_or_else(|| absent(property))).collect()
}

fn located(host: &Host<String>, port: NonZero<u16>) -> [(Property, Option<SecretString>); 2] {
    let name = match host {
        Host::Ipv6(address) => address.to_string(),
        Host::Domain(_) | Host::Ipv4(_) => host.to_string(),
    };
    [(Property::Host, Some(name.into())), (Property::Port, Some(port.to_string().into()))]
}

fn login_url(scheme: &str, (host, port): (&Host<String>, NonZero<u16>), (user, password): (&str, &SecretString), database: Option<&str>) -> Result<Url, ParseError> {
    let escaped = |text: &str| text.replace('%', "%25");
    let mut url = Url::parse(&format!("{scheme}://{host}:{port}"))?;
    url.set_username(&escaped(user)).and_then(|()| url.set_password(Some(&escaped(password.expose_secret())))).map_err(|()| ParseError::EmptyHost)?;
    url.path_segments_mut().map_err(|()| ParseError::EmptyHost)?.extend(database);
    Ok(url)
}
