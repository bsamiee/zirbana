use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use url::{Host, Origin, ParseError, Url};
use validated::Validated;
use zirbana::app::App;
use zirbana::errors::Subject;
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::ProcessReference;
use zirbana::resource::connection::{Property, properties};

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
}

#[derive(Debug, Clone, Copy)]
pub enum Credential<'kept> {
    Password(&'kept SecretString),
    Key { id: &'kept SecretString, secret: &'kept SecretString },
}

struct Account<'held> {
    instance: &'held Name,
    category: ServiceKind,
    endpoint: Cow<'held, HostedEndpoint>,
    provider: Option<&'held HostedService>,
    credentials: &'held BTreeMap<&'held str, Credential<'held>>,
    login: &'held str,
    object: &'held str,
    message: Option<&'held str>,
    app: Option<&'held Name>,
}

impl Account<'_> {
    fn refused(&self, reason: String) -> PlanError { PlanError::unconnected(service(self.instance), reason) }

    fn secret(&self, login: &str, property: Property) -> Result<&SecretString, PlanError> {
        match (self.credentials.get(login).copied(), property) {
            (Some(Credential::Password(password)), Property::Password) => Ok(password),
            (Some(Credential::Key { id, .. }), Property::AccessKeyId) => Ok(id),
            (Some(Credential::Key { secret, .. }), Property::SecretAccessKey) => Ok(secret),
            _ => Err(self.refused(format!("holds no {property} for `{login}`"))),
        }
    }

    fn url(&self, (host, port): (&Host<String>, NonZero<u16>), login: &str, database: Option<&str>) -> Result<String, PlanError> {
        let (cache, trust) = match self.endpoint.tls {
            Tls::Disabled => ("redis", "sslmode=disable".to_owned()),
            Tls::Require => ("rediss", "sslmode=require".to_owned()),
            Tls::Verified { .. } => ("rediss", format!("sslmode=verify-full&sslrootcert={}", authority(self.instance))),
        };
        let scheme = database.map_or(cache, |_| "postgresql");
        let unheld = |source: ParseError| self.refused(format!("has an address no URL can hold: {source}"));
        let [user, password] = [login, self.secret(login, Property::Password)?.expose_secret()].map(|text| text.replace('%', "%25"));
        let mut url = Url::parse(&format!("{scheme}://{host}:{port}")).map_err(unheld)?;
        let signed = url.set_username(&user).and_then(|()| url.set_password(Some(&password)));
        signed.and_then(|()| url.path_segments_mut().map(|mut path| _ = path.extend(database))).map_err(|()| unheld(ParseError::EmptyHost))?;
        url.set_query(database.map(|_| trust.as_str()));
        Ok(url.into())
    }

    fn value(&self, property: Property) -> Result<SecretString, PlanError> {
        let HostedEndpoint { host, port, pool, reader, region, tls } = &*self.endpoint;
        let value = match property {
            Property::Host => Some(unbracketed(host)),
            Property::Port => Some(port.to_string()),
            Property::Tls => Some((*tls != Tls::Disabled).to_string()),
            Property::User => Some(self.login.to_owned()),
            Property::Password | Property::AccessKeyId | Property::SecretAccessKey => Some(self.secret(self.login, property)?.expose_secret().to_owned()),
            Property::Database | Property::Bucket => Some(self.object.to_owned()),
            Property::Prefix => Some(format!("{}:", self.login)),
            Property::Url => {
                let database = (!matches!(self.category, ServiceKind::Resource(ResourceKind::Cache | ResourceKind::Kv))).then_some(self.object);
                Some(self.url((host, *port), self.login, database)?)
            }
            Property::PoolUrl => {
                let pooled = pool.as_ref().and_then(|pool| pool.endpoint(self.object, self.login));
                pooled.map(|(pooler, listens, database)| self.url((pooler, listens), self.login, Some(database))).transpose()?
            }
            Property::ReadUrl => {
                let replica = reader.as_ref().map_or((host, *port), |(replica, listens)| (replica, *listens));
                Some(self.url(replica, &engine_role(self.login, EngineRole::Reader), Some(self.object))?)
            }
            Property::Store => Some(ServiceEngine::Postgres.to_string()),
            Property::Name => self.message.map(str::to_owned),
            Property::App => self.app.map(ToString::to_string),
            Property::Endpoint => Some(origin(if *tls == Tls::Disabled { "http" } else { "https" }, host, *port)),
            Property::Region => region.clone(),
            Property::ForcePathStyle => Some((!matches!(self.provider, Some(HostedService::AwsObjectStorage(_) | HostedService::DigitaloceanSpaces(_)))).to_string()),
            Property::RequestChecksumCalculation => {
                let is_aws = matches!(self.provider, Some(HostedService::AwsObjectStorage(_)));
                Some(if is_aws { "WHEN_SUPPORTED" } else { "WHEN_REQUIRED" }.to_owned())
            }
            Property::Issuer | Property::DiscoveryUrl | Property::JwksUrl | Property::Audience | Property::ClientId | Property::ClientSecret | Property::Callback | Property::Scopes => None,
        };
        value.map(SecretString::from).ok_or_else(|| self.refused(format!("supplies no {property} value for {}", self.category)))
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
        let connections = self.resolve(app).map(|(_, need, binding)| -> Result<Vec<_>, PlanError> {
            match binding? {
                Binding::Process(reference) => {
                    let (host, port) = access.process(document, reference, processes)?;
                    let value = |property| match property {
                        Property::Host => Ok(unbracketed(&host)),
                        Property::Port => Ok(port.to_string()),
                        Property::Url => Ok(format!("{}/", origin("http", &host, port))),
                        absent => Err(PlanError::unconnected(Subject::from(reference), format!("supplies no {absent} value"))),
                    };
                    need.fields.into_iter().map(|field| value(field.property).map(|text| (field.variable, SecretString::from(text)))).collect()
                }
                Binding::Service(bound) => {
                    let (name, placed) = (bound.instance.name(), &bound.instance.placed);
                    let served = kept.get(name).ok_or_else(|| PlanError::unrecorded(name))?;
                    let endpoint = match served.endpoint {
                        ServiceEndpoint::Hosted(endpoint) => Cow::Borrowed(endpoint),
                        ServiceEndpoint::Machine(ports) => Cow::Owned(access.service(need.kind, name, placed.engine().ok_or_else(|| PlanError::unrecorded(name))?, ports)?),
                    };
                    let account = Account {
                        instance: name,
                        category: need.kind,
                        endpoint,
                        provider: placed.provider(),
                        credentials: &served.credentials,
                        login: bound.credential_name(),
                        object: bound.share.object(),
                        message: bound.message.map(|message| message.native_name.as_str()),
                        app: Some(app.id.name()),
                    };
                    need.fields.into_iter().map(|field| account.value(field.property).map(|value| (field.variable, value))).collect()
                }
            }
        });
        connections.collect::<Validated<Vec<_>, _>>().map(|values| values.into_iter().flatten().collect()).ok()
    }

    #[must_use]
    pub fn authorities(&self, app: &App, kept: &BTreeMap<Name, Serving<'_>>) -> BTreeMap<String, String> {
        let servers = self.resolve(app).filter_map(|(.., binding)| if let Ok(Binding::Service(bound)) = binding { Some(bound.instance.name()) } else { None });
        let verified = servers.filter_map(|name| match kept.get(name)?.endpoint {
            ServiceEndpoint::Hosted(HostedEndpoint { tls: Tls::Verified { authority: trusted }, .. }) => Some((authority(name), trusted.clone())),
            ServiceEndpoint::Hosted(_) | ServiceEndpoint::Machine(_) => None,
        });
        verified.collect()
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
    let Connection::Database { native_name, login, password, reader } = connection;
    let reading = engine_role(login, EngineRole::Reader);
    let credentials = BTreeMap::from([(login, Credential::Password(password)), (reading.as_str(), Credential::Password(reader))]);
    let endpoint = Cow::Owned(Access::Loopback.service(category, instance, engine, loopback)?);
    let account = Account { instance, category, endpoint, provider: None, credentials: &credentials, login, object: native_name, message: None, app: None };
    properties(category).iter().map(|&property| account.value(property).map(|value| (property, value))).collect()
}

fn authority(instance: &Name) -> String { format!("/etc/ssl/{instance}.pem") }

fn unbracketed(host: &Host<String>) -> String { host.to_string().trim_matches(['[', ']']).to_owned() }

fn origin(scheme: &str, host: &Host<String>, port: NonZero<u16>) -> String { Origin::Tuple(scheme.to_owned(), host.clone(), port.get()).ascii_serialization() }
