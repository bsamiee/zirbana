use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! variants {
    ($set:ident: $($feature:literal $variant:ident($held:ty) beside [$($other:literal)+]),+ $(,)?) => {$(
        #[cfg(feature = $feature)]
        impl<'held> TryFrom<&'held $set> for &'held $held {
            type Error = zirbana_accounts::ProviderError;

            fn try_from(set: &'held $set) -> Result<Self, Self::Error> {
                match set {
                    $set::$variant(held) => Ok(held),
                    #[cfg(any($(feature = $other),+))]
                    _ => Err(zirbana_accounts::ProviderError::Configuration {
                        provider: set.provider(),
                        resource: stringify!($set).to_owned(),
                        reason: "it belongs to another resource or provider",
                    }),
                }
            }
        }
    )+};
}

pub(crate) use variants;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub id: String,
    pub immutable: String,
}

#[derive(Debug, Clone, Copy)]
pub enum Lookup<'resource> {
    Id(&'resource str),
    Owner(Uuid),
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "incus"))]
impl<'resource> Lookup<'resource> {
    pub(crate) async fn resolve<T>(
        self,
        by_id: impl AsyncFnOnce(&'resource str) -> Result<Option<T>, zirbana_accounts::ProviderError>,
        by_owner: impl AsyncFnOnce(Uuid) -> Result<Option<T>, zirbana_accounts::ProviderError>,
    ) -> Result<Option<T>, zirbana_accounts::ProviderError> {
        match self {
            Self::Id(id) => by_id(id).await,
            Self::Owner(owner) => by_owner(owner).await,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found<T> {
    pub identity: Identity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<Uuid>,
    pub ready: bool,
    pub observed: T,
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "incus"))]
impl<T> Found<T> {
    pub(crate) fn new(id: &str, immutable: &str, owner: Option<Uuid>, ready: bool, observed: T) -> Self {
        Self { identity: Identity { id: id.to_owned(), immutable: immutable.to_owned() }, owner, ready, observed }
    }

    pub(crate) fn is_unchanged(&self, provider: Provider, expected: &Self) -> bool {
        self.owner == expected.owner && is_same(provider, &self.identity.id, &expected.identity.id) && is_same(provider, &self.identity.immutable, &expected.identity.immutable)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submitted {
    pub id: Option<String>,
    pub operation: Option<Operation>,
}

impl Submitted {
    pub(crate) fn new(id: impl Into<String>, operation: Option<Operation>) -> Self { Self { id: Some(id.into()), operation } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", content = "operation", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Operation {
    #[cfg(feature = "aws")]
    ElasticIp(crate::addresses::aws::Operation),
    #[cfg(feature = "aws")]
    EbsVolume(crate::disks::aws::Operation),
    #[cfg(feature = "aws")]
    Ec2Image(crate::images::aws::Operation),
    #[cfg(feature = "aws")]
    Ec2Instance(crate::machines::aws::Operation),
    #[cfg(feature = "azure")]
    Azure(zirbana_accounts::azure::Operation),
    #[cfg(feature = "digitalocean")]
    Digitalocean(zirbana_accounts::digitalocean::ActionId),
    #[cfg(feature = "google")]
    Google(zirbana_accounts::google::Operation),
    #[cfg(feature = "hostinger")]
    Hostinger(crate::machines::hostinger::ActionId),
    #[cfg(feature = "incus")]
    Incus(zirbana_accounts::incus::OperationId),
}

impl Operation {
    #[must_use]
    pub const fn provider(&self) -> Provider {
        match self {
            #[cfg(feature = "aws")]
            Self::ElasticIp(_) | Self::EbsVolume(_) | Self::Ec2Image(_) | Self::Ec2Instance(_) => Provider::Aws,
            #[cfg(feature = "azure")]
            Self::Azure(_) => Provider::Azure,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(_) => Provider::Digitalocean,
            #[cfg(feature = "google")]
            Self::Google(_) => Provider::Google,
            #[cfg(feature = "hostinger")]
            Self::Hostinger(_) => Provider::Hostinger,
            #[cfg(feature = "incus")]
            Self::Incus(_) => Provider::Incus,
        }
    }
}

variants!(Operation:
    "aws" ElasticIp(crate::addresses::aws::Operation) beside ["aws"],
    "aws" EbsVolume(crate::disks::aws::Operation) beside ["aws"],
    "aws" Ec2Image(crate::images::aws::Operation) beside ["aws"],
    "aws" Ec2Instance(crate::machines::aws::Operation) beside ["aws"],
    "azure" Azure(zirbana_accounts::azure::Operation) beside ["aws" "digitalocean" "google" "hostinger" "incus"],
    "digitalocean" Digitalocean(zirbana_accounts::digitalocean::ActionId) beside ["aws" "azure" "google" "hostinger" "incus"],
    "google" Google(zirbana_accounts::google::Operation) beside ["aws" "azure" "digitalocean" "hostinger" "incus"],
    "hostinger" Hostinger(crate::machines::hostinger::ActionId) beside ["aws" "azure" "digitalocean" "google" "incus"],
    "incus" Incus(zirbana_accounts::incus::OperationId) beside ["aws" "azure" "digitalocean" "google" "hostinger"],
);

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn is_same(provider: Provider, left: &str, right: &str) -> bool {
    match provider {
        Provider::Azure => left.eq_ignore_ascii_case(right),
        _ => left == right,
    }
}
