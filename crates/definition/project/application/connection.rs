use core::iter;

use super::named;
use crate::application::source::Source;
use crate::catalog::{ClientType, Member, Property, interface, secret};
use crate::category::Category;
use crate::names::{Key, VariableName};
use crate::service::{Identity, Request};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Encoding {
    Text,
    Port,
    Flag,
    Store,
}

#[derive(Debug)]
pub struct Field {
    pub property: Property,
    pub variable: VariableName,
    pub encoding: Encoding,
    pub confidential: bool,
}

#[derive(Debug)]
pub struct Connection<'app> {
    pub category: Category,
    pub member: Option<Member>,
    pub client_type: Option<ClientType>,
    pub variable: VariableName,
    pub fields: Vec<Field>,
    pub request: &'app Request,
}

impl<'app> Connection<'app> {
    pub(super) fn new(key: &Key, request: &'app Request, source: &Source) -> Self {
        let (category, variable) = (Category::from(request), VariableName::from(key));
        let interface = interface(category);
        let client_type = match (request, source) {
            (Request::Identity(Identity { callback: Some(_), .. }), Source::Files(_)) => Some(ClientType::PublicClient),
            (Request::Identity(Identity { callback: Some(_), .. }), Source::Base(_) | Source::Image(_)) => Some(ClientType::ConfidentialClient),
            _ => None,
        };
        let properties = iter::chain(interface.properties, client_type.map_or_default(ClientType::properties));
        let fields = properties
            .copied()
            .filter_map(|property| {
                let confidential = secret(property) && category != Category::Process;
                (!confidential || !matches!(source, Source::Files(_))).then(|| Field { property, variable: named(format!("{variable}_{property}")), encoding: property.encoding(), confidential })
            })
            .collect();
        Self { category, member: interface.instance.map(|(_, member)| member), client_type, variable, fields, request }
    }
}

impl Property {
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
            | Self::From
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
