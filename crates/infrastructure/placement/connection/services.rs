use secrecy::{ExposeSecret, SecretString};
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana::resource::connection::Property;
use zirbana_object_storage::AddressingStyle;
use zirbana_postgres::connection::{Access, Pool};
use zirbana_valkey::key_prefix;

use super::endpoints::Endpoint;
use super::{Credential, Serving, unbracketed};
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
    pub message: Option<&'record str>,
    pub app: Option<&'record Name>,
    pub authority: String,
    pub is_named_by_supplier: bool,
}

impl<'record> ServiceConnection<'record> {
    // --- [RECORD]

    fn issued<T>(&self, value: Option<T>, kind: IssuedValue) -> Result<T, PlanError> { value.ok_or_else(|| PlanError::unissued(self.server.clone(), kind)) }

    fn endpoint(&self) -> Result<&'record Endpoint, PlanError> { self.issued(self.serving.and_then(|serving| serving.endpoint.as_ref()), IssuedValue::Endpoint) }

    fn credential(&self, login: &str) -> Option<Credential<'record>> { self.serving?.credentials.get(login).copied() }

    fn user<'login>(&self, login: &'login str) -> Result<&'login str, PlanError>
    where 'record: 'login {
        let user = match self.credential(login) {
            Some(Credential::Login { user, .. }) => Some(user),
            Some(Credential::Password(_) | Credential::Key { .. }) => Some(login),
            None => (!self.is_named_by_supplier).then_some(login),
        };
        self.issued(user, IssuedValue::Login)
    }

    fn password(&self, login: &str) -> Result<&'record SecretString, PlanError> {
        let password = self.credential(login).and_then(|credential| match credential {
            Credential::Password(password) | Credential::Login { password, .. } => Some(password),
            Credential::Key { .. } => None,
        });
        self.issued(password, IssuedValue::Login)
    }

    fn key(&self) -> Result<[&'record SecretString; 2], PlanError> {
        let key = self.credential(self.login).and_then(|credential| match credential {
            Credential::Key { id, secret } => Some([id, secret]),
            Credential::Password(_) | Credential::Login { .. } => None,
        });
        self.issued(key, IssuedValue::Login)
    }

    // --- [PROPERTIES]

    fn url(&self, login: &str, access: Access) -> Result<Option<String>, PlanError> {
        let (endpoint, password) = PlanError::both(self.endpoint(), self.password(login))?;
        let (user, routed) = (self.user(login)?, access.name(self.object));
        let url = match endpoint {
            Endpoint::Database(endpoint) => {
                let direct = zirbana_postgres::Connection { host: &endpoint.host, port: endpoint.port, tls: &endpoint.tls, user, password, database: self.object, .. };
                let selected = match (&endpoint.pool, access) {
                    (Some(Pool::Routed), _) => Some(zirbana_postgres::Connection { database: &routed, ..direct }),
                    (Some(pool), Access::Transaction) => pool.connection(direct, login),
                    (Some(_), Access::Session | Access::Reading) | (None, _) => Some(direct),
                };
                self.issued(selected, IssuedValue::Endpoint)?.url(&self.authority).map(Some)
            }
            Endpoint::KeyValue(endpoint) => endpoint.url((user, password).into()).map(Some),
            Endpoint::Bucket(_) => Ok(None),
        };
        url.map(|url| url.map(String::from)).map_err(|source| PlanError::unconnected(self.server.clone().into(), UnconnectedReason::Url(source)))
    }

    pub(super) fn value(&self, property: Property) -> Result<Option<SecretString>, PlanError> {
        let bucket = || Ok::<_, PlanError>(self.endpoint()?.try_as_bucket_ref());
        let value = match property {
            Property::Host => self.endpoint()?.socket().map(|(host, _)| unbracketed(host)),
            Property::Port => self.endpoint()?.socket().map(|(_, port)| port.to_string()),
            Property::Tls => Some(self.endpoint()?.is_encrypted().to_string()),
            Property::Authority => self.endpoint()?.authority().map(|_| self.authority.clone()),
            Property::Endpoint => bucket()?.map(|endpoint| endpoint.url.clone()),
            Property::Region => bucket()?.map(|endpoint| endpoint.region.clone()),
            Property::ForcePathStyle => bucket()?.map(|endpoint| (endpoint.addressing == AddressingStyle::Path).to_string()),
            Property::RequestChecksumCalculation => bucket()?.map(|endpoint| endpoint.checksums.to_string()),
            Property::User => Some(self.user(self.login)?.to_owned()),
            Property::Password => Some(self.password(self.login)?.expose_secret().to_owned()),
            Property::AccessKeyId => self.key().map(|[id, _]| Some(id.expose_secret().to_owned()))?,
            Property::SecretAccessKey => self.key().map(|[_, secret]| Some(secret.expose_secret().to_owned()))?,
            Property::Url => self.url(self.login, Access::Session)?,
            Property::PoolUrl => self.url(self.login, Access::Transaction)?,
            Property::ReadUrl => self.url(&engine_role(self.login, EngineRole::Reader), Access::Reading)?,
            Property::Database | Property::Bucket => Some(self.object.to_owned()),
            Property::Prefix => Some(key_prefix(self.login)),
            Property::Store => Some(ServiceEngine::Postgres.to_string()),
            Property::Name => self.message.map(str::to_owned),
            Property::App => self.app.map(ToString::to_string),
            Property::Issuer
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
        (value.is_some() || property.is_nullable()).ok_or_else(|| PlanError::unconnected(self.server.clone().into(), UnconnectedReason::Property(property)))?;
        Ok(value.map(SecretString::from))
    }
}
