use core::num::NonZero;
use std::{borrow::Cow, collections::BTreeMap};

use secrecy::{ExposeSecret, SecretString};
use url::{Host, ParseError, Url};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::resource::connection::Property;
use zirbana_postgres::connection::{Pool, Tls};
use zirbana_valkey::key_prefix;

use super::endpoints::{BucketEndpoint, DatabaseEndpoint, Endpoint, ServiceEndpoint, Serving};
use super::{Access, Credential, origin, unbracketed};
use crate::catalog::{REGION, ServiceEngine};
use crate::errors::{IssuedValue, service};
use crate::postgres::{EngineRole, engine_role};
use crate::{PlanError, services::Instance, services::ServicePlacement};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LOGINS]

struct Login<'held> {
    server: Address,
    name: &'held str,
    credentials: Option<&'held BTreeMap<&'held str, Credential<'held>>>,
    is_named_by_supplier: bool,
}

impl<'held> Login<'held> {
    fn refused(&self, reason: impl Into<String>) -> PlanError { PlanError::unconnected(self.server.clone().into(), reason) }

    fn unissued(&self, value: IssuedValue) -> PlanError { PlanError::unissued(self.server.clone(), value) }

    fn unaddressable(&self, source: ParseError) -> PlanError { self.refused(format!("has an address no URL can hold: {source}")) }

    fn credential(&self, login: &str) -> Result<Credential<'held>, PlanError> {
        self.credentials.and_then(|credentials| credentials.get(login)).copied().ok_or_else(|| self.unissued(IssuedValue::Login))
    }

    fn user<'login>(&self, login: &'login str) -> Result<&'login str, PlanError>
    where 'held: 'login {
        match self.credential(login) {
            Ok(Credential::Login { user, .. }) => Ok(user),
            Ok(Credential::Password(_) | Credential::Key { .. }) => Ok(login),
            Err(unissued) => (!self.is_named_by_supplier).then_some(login).ok_or(unissued),
        }
    }

    fn password(&self, login: &str) -> Result<&'held SecretString, PlanError> {
        match self.credential(login)? {
            Credential::Password(password) | Credential::Login { password, .. } => Ok(password),
            Credential::Key { .. } => Err(self.refused(format!("holds a key for `{login}` in place of a password"))),
        }
    }

    fn key(&self) -> Result<[&'held SecretString; 2], PlanError> {
        match self.credential(self.name)? {
            Credential::Key { id, secret } => Ok([id, secret]),
            Credential::Password(_) | Credential::Login { .. } => Err(self.refused(format!("holds a password for `{}` in place of a key", self.name))),
        }
    }

    fn issued<'endpoint, T>(&self, endpoint: Option<&'endpoint T>) -> Result<&'endpoint T, PlanError> { endpoint.ok_or_else(|| self.unissued(IssuedValue::Endpoint)) }
}

// --- [SERVICES]

pub(super) struct Tenant<'held> {
    pub login: &'held str,
    pub object: &'held str,
    pub message: Option<&'held str>,
    pub app: Option<&'held Name>,
}

enum Service<'held> {
    Database(Option<Cow<'held, DatabaseEndpoint>>),
    KeyValue(Option<Cow<'held, zirbana_valkey::Endpoint>>),
    Bucket(Option<Cow<'held, BucketEndpoint>>),
}

impl<'held> Service<'held> {
    fn new(category: ServiceKind, instance: &Name, endpoint: Option<ServiceEndpoint<'held>>, sockets: Vec<(Host<String>, NonZero<u16>)>) -> Result<Self, PlanError> {
        let mut sockets = sockets.into_iter();
        let own = sockets.next();
        match category {
            ServiceKind::Queue | ServiceKind::Resource(ResourceKind::Postgres | ResourceKind::Stream) => Ok(Self::Database(match endpoint {
                Some(ServiceEndpoint::Database(endpoint)) => Some(Cow::Borrowed(endpoint)),
                _ => own.map(|(host, port)| Cow::Owned(DatabaseEndpoint { host, port, tls: Tls::Disabled, pool: sockets.next().map(|(host, port)| Pool::PgBouncer { host, port }) })),
            })),
            ServiceKind::Resource(ResourceKind::Cache | ResourceKind::Kv) => Ok(Self::KeyValue(match endpoint {
                Some(ServiceEndpoint::KeyValue(endpoint)) => Some(Cow::Borrowed(endpoint)),
                _ => own.map(|(host, port)| Cow::Owned(zirbana_valkey::Endpoint { host, port, tls: zirbana_valkey::Tls::Disabled })),
            })),
            ServiceKind::Resource(ResourceKind::Bucket) => Ok(Self::Bucket(match endpoint {
                Some(ServiceEndpoint::Bucket(endpoint)) => Some(Cow::Borrowed(endpoint)),
                _ => own.map(|(host, port)| s3_endpoint(instance, &host, port)).transpose()?.map(Cow::Owned),
            })),
            ServiceKind::Resource(ResourceKind::Identity) | ServiceKind::ReverseProxy | ServiceKind::Process =>
                Err(PlanError::unconnected(service(instance), format!("gives no connection value for {category}"))),
        }
    }
}

pub(super) struct ServiceConnection<'held> {
    category: ServiceKind,
    service: Service<'held>,
    login: Login<'held>,
    tenant: Tenant<'held>,
    authority: String,
}

impl<'held> ServiceConnection<'held> {
    pub(super) fn new<P: ServicePlacement>(
        category: ServiceKind,
        instance: &'held Instance<P>,
        served: Option<&'held Serving<'_>>,
        access: Access<'_>,
        tenant: Tenant<'held>,
    ) -> Result<Self, PlanError> {
        let (name, endpoint) = (instance.name(), served.map(|served| served.endpoint));
        let sockets = match (endpoint, instance.placed.engine()) {
            (Some(ServiceEndpoint::Machine(ports)), Some(engine)) => access.sockets(category, name, engine, ports)?,
            (None, Some(engine)) => access.sockets(category, name, engine, &BTreeMap::new())?,
            _ => None,
        };
        let service = Service::new(category, name, endpoint, sockets.unwrap_or_default())?;
        let login = Login { server: instance.address(), name: tenant.login, credentials: served.map(|served| &served.credentials), is_named_by_supplier: instance.placed.provider().is_some() };
        Ok(Self { category, service, login, tenant, authority: access.authority(name) })
    }

    pub(super) fn at(
        category: ServiceKind,
        instance: &'held Name,
        endpoint: &'held Endpoint,
        credentials: &'held BTreeMap<&'held str, Credential<'held>>,
        tenant: Tenant<'held>,
        access: Access<'_>,
    ) -> Result<Self, PlanError> {
        let service = Service::new(category, instance, Some(endpoint.into()), Vec::new())?;
        Ok(Self {
            category,
            service,
            login: Login { server: Segment::Instance(instance.clone()).into(), name: tenant.login, credentials: Some(credentials), is_named_by_supplier: true },
            tenant,
            authority: access.authority(instance),
        })
    }

    pub(super) fn field(&self, property: Property) -> Result<Option<SecretString>, PlanError> {
        let value = match &self.service {
            Service::Database(endpoint) => self.database(endpoint.as_deref(), property),
            Service::KeyValue(endpoint) => self.key_value(endpoint.as_deref(), property),
            Service::Bucket(endpoint) => self.bucket(endpoint.as_deref(), property),
        }?;
        (value.is_some() || property.is_nullable()).ok_or_else(|| self.absent(property))?;
        Ok(value.map(SecretString::from))
    }

    fn absent(&self, property: Property) -> PlanError { self.login.refused(format!("supplies no {property} value for {}", self.category)) }

    fn database(&self, endpoint: Option<&DatabaseEndpoint>, property: Property) -> Result<Option<String>, PlanError> {
        let (login, endpoint) = (&self.login, || self.login.issued(endpoint));
        let connection = |name: &str, is_pooled: bool| {
            let (DatabaseEndpoint { host, port, tls, pool }, password) = PlanError::both(endpoint(), login.password(name))?;
            let direct = zirbana_postgres::Connection { host, port: *port, tls, user: login.user(name)?, password, database: self.tenant.object, .. };
            let selected = pool.as_ref().filter(|_| is_pooled).map_or(Some(direct), |pool| pool.connection(direct, name));
            selected.map(|connection| connection.url(&self.authority).map(String::from).map_err(|source| login.unaddressable(source))).transpose()
        };
        match property {
            Property::Host => Ok(Some(unbracketed(&endpoint()?.host))),
            Property::Port => Ok(Some(endpoint()?.port.to_string())),
            Property::Tls => Ok(Some((endpoint()?.tls != Tls::Disabled).to_string())),
            Property::Authority => Ok(matches!(endpoint()?.tls, Tls::Verified { .. }).then(|| self.authority.clone())),
            Property::User => Ok(Some(login.user(login.name)?.to_owned())),
            Property::Password => Ok(Some(login.password(login.name)?.expose_secret().to_owned())),
            Property::Database => Ok(Some(self.tenant.object.to_owned())),
            Property::Url => connection(login.name, false),
            Property::PoolUrl => connection(login.name, true),
            Property::ReadUrl => connection(&engine_role(login.name, EngineRole::Reader), false),
            Property::Store => Ok(Some(ServiceEngine::Postgres.to_string())),
            Property::Name => Ok(self.tenant.message.map(str::to_owned)),
            Property::App => Ok(self.tenant.app.map(ToString::to_string)),
            _ => Err(self.absent(property)),
        }
    }

    fn key_value(&self, endpoint: Option<&zirbana_valkey::Endpoint>, property: Property) -> Result<Option<String>, PlanError> {
        let (login, endpoint) = (&self.login, || self.login.issued(endpoint));
        match property {
            Property::Host => Ok(Some(unbracketed(&endpoint()?.host))),
            Property::Port => Ok(Some(endpoint()?.port.to_string())),
            Property::Tls => Ok(Some((endpoint()?.tls != zirbana_valkey::Tls::Disabled).to_string())),
            Property::Authority => Ok(matches!(endpoint()?.tls, zirbana_valkey::Tls::Authority(_)).then(|| self.authority.clone())),
            Property::User => Ok(Some(login.user(login.name)?.to_owned())),
            Property::Password => Ok(Some(login.password(login.name)?.expose_secret().to_owned())),
            Property::Prefix => Ok(Some(key_prefix(login.name))),
            Property::Url => {
                let (endpoint, password) = PlanError::both(endpoint(), login.password(login.name))?;
                endpoint.url((login.user(login.name)?, password)).map(|url| Some(url.into())).map_err(|source| login.unaddressable(source))
            }
            _ => Err(self.absent(property)),
        }
    }

    fn bucket(&self, endpoint: Option<&BucketEndpoint>, property: Property) -> Result<Option<String>, PlanError> {
        let (login, endpoint) = (&self.login, || self.login.issued(endpoint));
        match property {
            Property::Endpoint => Ok(Some(endpoint()?.url.origin().ascii_serialization())),
            Property::Region => Ok(Some(endpoint()?.region.clone())),
            Property::Tls => Ok(Some((endpoint()?.url.scheme() == "https").to_string())),
            Property::Authority => Ok(None),
            Property::ForcePathStyle => Ok(Some((!endpoint()?.is_virtual_hosted).to_string())),
            Property::RequestChecksumCalculation => Ok(Some(endpoint()?.checksums.to_string())),
            Property::Bucket => Ok(Some(self.tenant.object.to_owned())),
            Property::AccessKeyId => login.key().map(|[id, _]| Some(id.expose_secret().to_owned())),
            Property::SecretAccessKey => login.key().map(|[_, secret]| Some(secret.expose_secret().to_owned())),
            _ => Err(self.absent(property)),
        }
    }
}

// --- [WORKLOADS]

pub(super) fn workload_field(workload: &Address, (host, port): &(Host<String>, NonZero<u16>), property: Property) -> Result<String, PlanError> {
    match property {
        Property::Host => Ok(unbracketed(host)),
        Property::Port => Ok(port.to_string()),
        Property::Url | Property::PublicUrl => Ok(format!("{}/", origin("http", host, *port))),
        _ => Err(PlanError::unconnected(workload.clone().into(), format!("supplies no {property} value"))),
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn s3_endpoint(instance: &Name, host: &Host<String>, port: NonZero<u16>) -> Result<BucketEndpoint, PlanError> {
    let url = Url::parse(&origin("http", host, port)).map_err(|source| PlanError::unconnected(service(instance), format!("has an address no URL can hold: {source}")))?;
    Ok(BucketEndpoint { url, region: REGION.to_owned(), .. })
}
