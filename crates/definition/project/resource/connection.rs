use core::iter;

use crate::app::source::Source;
use crate::hosting::ServiceKind;
use crate::names::{Key, VariableName};
use crate::resource::Request;
use crate::resource::identity::{ClientType, Identity};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Connection<'app> {
    pub kind: ServiceKind,
    pub client_type: Option<ClientType>,
    pub variable: VariableName,
    pub fields: Vec<Field>,
    pub request: &'app Request,
}

impl<'app> Connection<'app> {
    pub(crate) fn new(key: &Key, request: &'app Request, source: &Source) -> Self {
        let (kind, variable) = (ServiceKind::from(request), VariableName::from(key));
        let client_type = match (request, source) {
            (Request::Identity(Identity { callback: Some(_), .. }), Source::Files(_)) => Some(ClientType::PublicClient),
            (Request::Identity(Identity { callback: Some(_), .. }), Source::Base(_) | Source::Image(_)) => Some(ClientType::ConfidentialClient),
            _ => None,
        };
        let properties = iter::chain(properties(kind), client_type.map_or_default(ClientType::properties));
        let fields = properties
            .copied()
            .filter_map(|property| {
                let confidential = property.is_secret() && kind != ServiceKind::Process;
                (!confidential || !matches!(source, Source::Files(_))).then(|| Field { property, variable: variable.suffixed(property), encoding: property.encoding(), confidential })
            })
            .collect();
        Self { kind, client_type, variable, fields, request }
    }
}

#[derive(Debug)]
pub struct Field {
    pub property: Property,
    pub variable: VariableName,
    pub encoding: Encoding,
    pub confidential: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Encoding {
    Text,
    Port,
    Flag,
    Integer,
    Store,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "SCREAMING_SNAKE_CASE")]
#[from_str(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Property {
    Host,
    Port,
    User,
    Password,
    Database,
    Url,
    PoolUrl,
    Endpoint,
    Region,
    Bucket,
    AccessKeyId,
    SecretAccessKey,
    ForcePathStyle,
    RequestChecksumCalculation,
    Prefix,
    Store,
    Name,
    App,
    ReadUrl,
    Tls,
    Issuer,
    DiscoveryUrl,
    JwksUrl,
    Audience,
    ClientId,
    ClientSecret,
    Callback,
    Scopes,
}

impl Property {
    #[must_use]
    pub const fn is_secret(self) -> bool { matches!(self, Self::Password | Self::Url | Self::PoolUrl | Self::ReadUrl | Self::SecretAccessKey | Self::ClientSecret) }

    #[must_use]
    pub const fn encoding(self) -> Encoding {
        match self {
            Self::Port => Encoding::Port,
            Self::Store => Encoding::Store,
            Self::Tls | Self::ForcePathStyle => Encoding::Flag,
            Self::Host
            | Self::User
            | Self::Password
            | Self::Database
            | Self::Url
            | Self::PoolUrl
            | Self::Endpoint
            | Self::Region
            | Self::Bucket
            | Self::AccessKeyId
            | Self::SecretAccessKey
            | Self::RequestChecksumCalculation
            | Self::Prefix
            | Self::Name
            | Self::App
            | Self::ReadUrl
            | Self::Issuer
            | Self::DiscoveryUrl
            | Self::JwksUrl
            | Self::Audience
            | Self::ClientId
            | Self::ClientSecret
            | Self::Callback
            | Self::Scopes => Encoding::Text,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn properties(kind: ServiceKind) -> &'static [Property] {
    use Property::{
        AccessKeyId, App, Audience, Bucket, Database, DiscoveryUrl, Endpoint, ForcePathStyle, Host, Issuer, JwksUrl, Name, Password, PoolUrl, Port, Prefix, ReadUrl, Region,
        RequestChecksumCalculation, SecretAccessKey, Store, Tls, Url, User,
    };
    match kind {
        ServiceKind::RelationalDatabase => &[Host, Port, User, Password, Database, Url, PoolUrl, ReadUrl, Tls],
        ServiceKind::ObjectStorage => &[Endpoint, Region, Bucket, AccessKeyId, SecretAccessKey, Tls, ForcePathStyle, RequestChecksumCalculation],
        ServiceKind::Cache | ServiceKind::KeyValue => &[Host, Port, User, Password, Prefix, Url, Tls],
        ServiceKind::Queue => &[Store, Url, PoolUrl, Name, Tls],
        ServiceKind::Stream => &[Store, Url, PoolUrl, Name, App, Tls],
        ServiceKind::Identity => &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls],
        ServiceKind::ReverseProxy | ServiceKind::SecretStore => &[],
        ServiceKind::Process => &[Host, Port, Url],
    }
}
