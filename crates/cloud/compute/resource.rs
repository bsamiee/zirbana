use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! providers {
    ($(#[$meta:meta])* $set:ident as $each:ident { $($feature:literal $variant:ident($held:ty)),+ $(,)? }) => {
        $crate::resource::providers! {
            $(#[$meta])*
            $set { $($feature $variant($held)),+ }
        }

        macro_rules! $each {
            ($$held:expr, $$provider:ident => $$operation:expr) => {
                match $$held {
                    $(#[cfg(feature = $feature)] $set::$variant($$provider) => $$operation),+
                }
            };
        }
    };
    ($(#[$meta:meta])* $set:ident { $($feature:literal $variant:ident($held:ty)),+ $(,)? }) => {
        $(#[$meta])*
        #[non_exhaustive]
        pub enum $set {
            $(#[cfg(feature = $feature)] $variant($held)),+
        }

        impl $set {
            #[must_use]
            pub const fn provider(&self) -> zirbana_accounts::Provider {
                match self {
                    $(#[cfg(feature = $feature)] Self::$variant(_) => zirbana_accounts::Provider::$variant),+
                }
            }
        }

        $crate::resource::providers!(@held $set [] $($feature $variant($held))+);
    };
    (@held $set:ident [$($before:literal)*]) => {};
    (@held $set:ident [$($before:literal)*] $feature:literal $variant:ident($held:ty) $($after:literal $next:ident($type:ty))*) => {
        #[cfg(feature = $feature)]
        impl From<$held> for $set {
            fn from(held: $held) -> Self { Self::$variant(held) }
        }

        #[cfg(feature = $feature)]
        impl<'held> TryFrom<&'held $set> for &'held $held {
            type Error = zirbana_accounts::ProviderError;

            fn try_from(set: &'held $set) -> Result<Self, Self::Error> {
                match set {
                    $set::$variant(held) => Ok(held),
                    #[cfg(any($(feature = $before,)* $(feature = $after),*))]
                    _ => Err(zirbana_accounts::ProviderError::configuration(set.provider(), stringify!($set), "it belongs to another provider")),
                }
            }
        }

        $crate::resource::providers!(@held $set [$($before)* $feature] $($after $next($type))*);
    };
}

pub(crate) use providers;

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
    pub(crate) fn new(id: impl Into<String>, operation: Option<impl Into<Operation>>) -> Self { Self { id: Some(id.into()), operation: operation.map(Into::into) } }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google", feature = "incus"))]
    pub(crate) fn unchanged(id: impl Into<String>) -> Self { Self { id: Some(id.into()), operation: None } }
}

providers! {
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(tag = "provider", content = "operation", rename_all = "kebab-case")]
    Operation {
        "aws" Aws(crate::machines::aws::Operation),
        "azure" Azure(zirbana_accounts::azure::Operation),
        "digitalocean" Digitalocean(zirbana_accounts::digitalocean::ActionId),
        "google" Google(zirbana_accounts::google::Operation),
        "hostinger" Hostinger(crate::machines::hostinger::ActionId),
        "incus" Incus(zirbana_accounts::incus::OperationId),
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn is_same(provider: Provider, left: &str, right: &str) -> bool {
    match provider {
        Provider::Azure => left.eq_ignore_ascii_case(right),
        _ => left == right,
    }
}
