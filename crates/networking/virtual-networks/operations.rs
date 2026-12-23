#[cfg(any(feature = "azure", feature = "google"))]
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "azure", feature = "google"))]
use zirbana_accounts::{Provider, ProviderError};

// --- [TYPES] ---------------------------------------------------------------------------

cfg_select! {
    any(feature = "azure", feature = "google") => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
        #[serde(tag = "provider", content = "operation", rename_all = "kebab-case")]
        #[non_exhaustive]
        pub enum Operation {
            #[cfg(feature = "azure")]
            Azure(zirbana_accounts::azure::Operation),
            #[cfg(feature = "google")]
            Google(zirbana_accounts::google::Operation),
        }
    }
    _ => {
        #[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
        pub struct Operation(!);
    }
}

#[cfg(feature = "azure")]
impl<'operation> TryFrom<&'operation Operation> for &'operation zirbana_accounts::azure::Operation {
    type Error = ProviderError;

    fn try_from(operation: &'operation Operation) -> Result<Self, Self::Error> {
        match operation {
            Operation::Azure(held) => Ok(held),
            #[cfg(feature = "google")]
            Operation::Google(_) => Err(foreign(Provider::Azure, operation)),
        }
    }
}

#[cfg(feature = "google")]
impl<'operation> TryFrom<&'operation Operation> for &'operation zirbana_accounts::google::Operation {
    type Error = ProviderError;

    fn try_from(operation: &'operation Operation) -> Result<Self, Self::Error> {
        match operation {
            Operation::Google(held) => Ok(held),
            #[cfg(feature = "azure")]
            Operation::Azure(_) => Err(foreign(Provider::Google, operation)),
        }
    }
}

#[derive(Debug)]
pub enum Outcome<T> {
    Ready(T),
    Pending { resource: String, operation: Operation },
}

impl<T> Outcome<T> {
    #[cfg(any(feature = "azure", feature = "google"))]
    pub(crate) fn pending(resource: &str, operation: Operation) -> Self { Self::Pending { resource: resource.to_owned(), operation } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "azure", feature = "google"))]
pub(crate) fn foreign(provider: Provider, operation: &Operation) -> ProviderError { ProviderError::configuration(provider, operation, "the operation belongs to another account or provider") }
