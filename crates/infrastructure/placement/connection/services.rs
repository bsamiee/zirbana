use secrecy::{ExposeSecret, SecretString};
use zirbana::reference::Address;
use zirbana::resource::connection::Property;
use zirbana_postgres::connection::Access;
use zirbana_reachability::paths::{Login, unbracketed};
use zirbana_valkey::key_prefix;

use super::endpoints::Endpoint;
use super::{Credential, Serving};
use crate::PlanError;
use crate::catalog::ServiceEngine;
use crate::errors::{IssuedValue, UnconnectedReason};
use crate::postgres::{EngineRole, engine_role};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct ServiceConnection<'record> {
    pub server: Address,
    pub serving: Option<&'record Serving<'record>>,
    pub login: &'record str,
    pub object: &'record str,
    pub authority: String,
    pub is_named_by_supplier: bool,
}

impl<'record> ServiceConnection<'record> {
    pub(super) fn value(&self, property: Property) -> Result<Option<SecretString>, PlanError> {
        let bucket = || Ok::<_, PlanError>(self.endpoint()?.server().err());
        let value = match property {
            Property::Host => self.endpoint()?.server().ok().map(|(host, ..)| unbracketed(host)),
            Property::Port => self.endpoint()?.server().ok().map(|(_, port, _)| port.to_string()),
            Property::Tls => Some(self.endpoint()?.is_encrypted().to_string()),
            Property::Authority => self.endpoint()?.authority().map(|_| self.authority.clone()),
            Property::Endpoint => bucket()?.map(|endpoint| endpoint.url.clone()),
            Property::Region => bucket()?.map(|endpoint| endpoint.region.clone()),
            Property::ForcePathStyle => bucket()?.map(|endpoint| (!endpoint.virtual_hosted).to_string()),
            Property::RequestChecksumCalculation => bucket()?.map(|endpoint| endpoint.checksums.to_string()),
            Property::User if !self.is_named_by_supplier && self.credential(self.login).is_none() => Some(self.login.to_owned()),
            Property::User => Some(self.login(self.login)?.user.to_owned()),
            Property::Password => Some(self.login(self.login)?.password.expose_secret().to_owned()),
            Property::AccessKeyId => self.key().map(|[id, _]| Some(id.expose_secret().to_owned()))?,
            Property::SecretAccessKey => self.key().map(|[_, secret]| Some(secret.expose_secret().to_owned()))?,
            Property::Url => self.url(self.login, Access::Session)?,
            Property::PoolUrl => self.url(self.login, Access::Transaction)?,
            Property::ReadUrl => self.url(&engine_role(self.login, EngineRole::Reader), Access::Reading)?,
            Property::Database | Property::Bucket => Some(self.object.to_owned()),
            Property::Prefix => Some(key_prefix(self.login)),
            Property::Store => Some(ServiceEngine::Postgres.to_string()),
            Property::Name
            | Property::App
            | Property::Issuer
            | Property::DiscoveryUrl
            | Property::JwksUrl
            | Property::Audience
            | Property::ClientId
            | Property::ClientSecret
            | Property::Callback
            | Property::Scopes
            | Property::PublicUrl
            | Property::Value => None,
        };
        (value.is_some() || property.is_nullable()).ok_or_else(|| PlanError::unconnected(self.server.clone(), UnconnectedReason::Property(property)))?;
        Ok(value.map(SecretString::from))
    }

    fn issued<T>(&self, value: Option<T>, kind: IssuedValue) -> Result<T, PlanError> { value.ok_or_else(|| PlanError::unissued(self.server.clone(), kind)) }
    fn endpoint(&self) -> Result<&'record Endpoint, PlanError> { self.issued(self.serving.and_then(|serving| serving.endpoint.as_ref()), IssuedValue::Endpoint) }
    fn credential(&self, login: &str) -> Option<Credential<'record>> { self.serving?.credentials.get(login).copied() }

    fn login(&self, login: &str) -> Result<Login<'record>, PlanError> { self.issued(if let Some(Credential::Login(login)) = self.credential(login) { Some(login) } else { None }, IssuedValue::Login) }

    fn key(&self) -> Result<[&'record SecretString; 2], PlanError> {
        self.issued(if let Some(Credential::Key { id, secret }) = self.credential(self.login) { Some([id, secret]) } else { None }, IssuedValue::Login)
    }

    fn url(&self, login: &str, access: Access) -> Result<Option<String>, PlanError> {
        let (endpoint, issued) = match (self.endpoint(), self.login(login)) {
            (Ok(endpoint), Ok(login)) => (endpoint, login),
            (Err(_), Err(_)) => return Err(PlanError::Unissued { producer: self.server.clone(), values: [IssuedValue::Endpoint, IssuedValue::Login].into() }),
            (Err(error), Ok(_)) | (Ok(_), Err(error)) => return Err(error),
        };
        let named = access.name(self.object);
        let url = match endpoint {
            Endpoint::Database(endpoint) => {
                let direct = zirbana_postgres::Connection { host: &endpoint.host, port: endpoint.port, tls: &endpoint.tls, user: issued.user, password: issued.password, database: self.object, .. };
                let selected = endpoint.pool.as_ref().map_or(Some(direct), |pool| pool.connection(direct, access, &named, login));
                self.issued(selected, IssuedValue::Endpoint)?.url(&self.authority).map(Some)
            }
            Endpoint::KeyValue(endpoint) => endpoint.url(issued).map(Some),
            Endpoint::Bucket(_) => Ok(None),
        };
        url.map(|url| url.map(String::from)).map_err(|source| PlanError::unconnected(self.server.clone(), UnconnectedReason::Url(source)))
    }
}
