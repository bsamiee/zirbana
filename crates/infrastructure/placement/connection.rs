use core::num::NonZero;
use std::{borrow::Cow, collections::BTreeMap};

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use url::{Host, Origin, ParseError, Url};
use validated::Validated;
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::names::{Key, Name, VariableName};
use zirbana::resource::connection::{Connection, Property, properties};
use zirbana::{app::App, errors::Subject};
use zirbana::{project::Document, reference::ProcessReference};
use zirbana_valkey::key_prefix;

use crate::postgres::{EngineRole, engine_role};
use crate::services::ServicePlacement;
use crate::{PlanError, catalog::ServiceEngine, errors::service};

// --- [MODULES] -------------------------------------------------------------------------

mod bindings;
mod endpoints;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'kept> {
    Password(&'kept SecretString),
    Login { user: &'kept str, password: &'kept SecretString },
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
    authority: String,
}

impl Account<'_> {
    fn refused(&self, reason: String) -> PlanError { PlanError::unconnected(service(self.instance), reason) }

    fn secret(&self, login: &str, property: Property) -> Result<&SecretString, PlanError> {
        match (self.credentials.get(login).copied(), property) {
            (Some(Credential::Password(password) | Credential::Login { password, .. }), Property::Password) => Ok(password),
            (Some(Credential::Key { id, .. }), Property::AccessKeyId) => Ok(id),
            (Some(Credential::Key { secret, .. }), Property::SecretAccessKey) => Ok(secret),
            _ => Err(self.refused(format!("holds no {property} for `{login}`"))),
        }
    }

    fn user<'account>(&'account self, login: &'account str) -> &'account str {
        match self.credentials.get(login) {
            Some(Credential::Login { user, .. }) => user,
            _ => login,
        }
    }

    fn url(&self, (host, port): (&Host<String>, NonZero<u16>), login: &str, database: Option<&str>) -> Result<String, PlanError> {
        let (cache, trust) = match self.endpoint.tls {
            Tls::Disabled => ("redis", "sslmode=disable".to_owned()),
            Tls::Require => ("rediss", "sslmode=require".to_owned()),
            Tls::Verified { .. } => {
                let mode = if matches!(host, Host::Domain(_)) { "verify-full" } else { "verify-ca" };
                ("rediss", format!("sslmode={mode}&sslrootcert={}", self.authority))
            }
        };
        let scheme = database.map_or(cache, |_| "postgresql");
        let unheld = |source: ParseError| self.refused(format!("has an address no URL can hold: {source}"));
        let [user, password] = [self.user(login), self.secret(login, Property::Password)?.expose_secret()].map(|text| text.replace('%', "%25"));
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
            Property::User => Some(self.user(self.login).to_owned()),
            Property::Password | Property::AccessKeyId | Property::SecretAccessKey => Some(self.secret(self.login, property)?.expose_secret().to_owned()),
            Property::Database | Property::Bucket => Some(self.object.to_owned()),
            Property::Prefix => Some(key_prefix(self.login)),
            Property::Url => {
                let database = (!matches!(self.category, ServiceKind::Resource(ResourceKind::Cache | ResourceKind::Kv))).then_some(self.object);
                Some(self.url((host, *port), self.login, database)?)
            }
            Property::PoolUrl => match pool {
                None => Some(self.url((host, *port), self.login, Some(self.object))?),
                Some(pool) => pool.endpoint(self.object, self.login).map(|(pooler, listens, database)| self.url((pooler, listens), self.login, Some(database))).transpose()?,
            },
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'app, P: ServicePlacement> Bindings<'app, P> {
    pub fn connect(
        &self,
        document: &Document,
        app: &'app App,
        kept: &BTreeMap<Name, Serving<'_>>,
        access: Access<'_>,
        processes: &BTreeMap<ProcessReference, Host<String>>,
    ) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
        self.connect_fields(document, app, kept, access, processes, app.connections())
    }

    pub fn field(
        &self,
        document: &Document,
        app: &'app App,
        (key, property): (&Key, Property),
        kept: &BTreeMap<Name, Serving<'_>>,
        access: Access<'_>,
        processes: &BTreeMap<ProcessReference, Host<String>>,
    ) -> Result<SecretString, NEVec<PlanError>> {
        let selected = app.connection(key).map(|connection| {
            let fields = connection.fields.into_iter().filter(|field| field.property == property).collect();
            (key, Connection { fields, ..connection })
        });
        let selected = self.connect_fields(document, app, kept, access, processes, selected)?;
        selected
            .into_iter()
            .next()
            .map(|(_, value)| value)
            .ok_or_else(|| NEVec::new(PlanError::unconnected(Subject::from(app.address(key).unwrap_or_else(|| (&app.id).into())), format!("has no {property} field of resource `{key}`"))))
    }

    fn connect_fields<'key>(
        &self,
        document: &Document,
        app: &'app App,
        kept: &BTreeMap<Name, Serving<'_>>,
        access: Access<'_>,
        processes: &BTreeMap<ProcessReference, Host<String>>,
        requests: impl IntoIterator<Item = (&'key Key, Connection<'app>)>,
    ) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
        let connections = requests.into_iter().filter(|(_, need)| !need.fields.is_empty()).map(|(key, Connection { kind, fields, request, .. })| -> Result<Vec<_>, PlanError> {
            match self.bind(app, key, request)? {
                Binding::Process(reference) => {
                    let (host, port) = access.process(document, reference, processes)?;
                    let value = |property| match property {
                        Property::Host => Ok(unbracketed(&host)),
                        Property::Port => Ok(port.to_string()),
                        Property::Url => Ok(format!("{}/", origin("http", &host, port))),
                        absent => Err(PlanError::unconnected(Subject::from(reference), format!("supplies no {absent} value"))),
                    };
                    fields.into_iter().map(|field| value(field.property).map(|text| (field.variable, SecretString::from(text)))).collect()
                }
                Binding::Service(bound) => {
                    let (name, placed) = (bound.instance.name(), &bound.instance.placed);
                    let served = kept.get(name).ok_or_else(|| PlanError::unrecorded(name))?;
                    let endpoint = match served.endpoint {
                        ServiceEndpoint::Hosted(endpoint) => Cow::Borrowed(endpoint),
                        ServiceEndpoint::Machine(ports) => Cow::Owned(access.service(kind, name, placed.engine().ok_or_else(|| PlanError::unrecorded(name))?, ports)?),
                    };
                    let account = Account {
                        instance: name,
                        category: kind,
                        endpoint,
                        provider: placed.provider(),
                        credentials: &served.credentials,
                        login: bound.credential_name(),
                        object: bound.share.object(),
                        message: bound.message.map(|message| message.native_name.as_str()),
                        app: Some(app.id.name()),
                        authority: access.authority(name),
                    };
                    fields.into_iter().map(|field| account.value(field.property).map(|value| (field.variable, value))).collect()
                }
            }
        });
        connections.collect::<Validated<Vec<_>, _>>().map(|values| values.into_iter().flatten().collect()).ok()
    }
}

impl Access<'_> {
    #[must_use]
    pub fn authorities(self, kept: &BTreeMap<Name, Serving<'_>>) -> BTreeMap<String, String> {
        kept.iter()
            .filter_map(|(name, served)| match served.endpoint {
                ServiceEndpoint::Hosted(HostedEndpoint { tls: Tls::Verified { authority: trusted }, .. }) => Some((self.authority(name), trusted.clone())),
                ServiceEndpoint::Hosted(_) | ServiceEndpoint::Machine(_) => None,
            })
            .collect()
    }
}

pub fn outputs(
    category: ServiceKind,
    instance: &Name,
    engine: ServiceEngine,
    loopback: &BTreeMap<NonZero<u16>, NonZero<u16>>,
    (login, object): (&str, &str),
    credentials: &BTreeMap<&str, Credential<'_>>,
) -> Result<Vec<(Property, SecretString)>, PlanError> {
    let endpoint = Cow::Owned(Access::Loopback.service(category, instance, engine, loopback)?);
    let account = Account { instance, category, endpoint, provider: None, credentials, login, object, message: None, app: None, authority: Access::Loopback.authority(instance) };
    properties(category).iter().map(|&property| account.value(property).map(|value| (property, value))).collect()
}

fn unbracketed(host: &Host<String>) -> String { host.to_string().trim_matches(['[', ']']).to_owned() }

fn origin(scheme: &str, host: &Host<String>, port: NonZero<u16>) -> String { Origin::Tuple(scheme.to_owned(), host.clone(), port.get()).ascii_serialization() }

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use bindings::source;
pub use bindings::{Binding, Bindings, ServiceBinding};
pub use endpoints::{Access, HostedEndpoint, NamedPool, PostgresPool, ServiceEndpoint, Serving, Tls};
