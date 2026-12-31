#![feature(default_field_values)]
#![cfg_attr(feature = "accounts", feature(error_reporter))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "accounts")]
pub mod charges;
pub mod prices;
pub mod rates;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Gap {
    #[display("left out: {_0}")]
    #[schemars(description = "What nobody states, so asking again changes nothing.")]
    Omitted(String),
    #[display("not read: {_0}")]
    #[schemars(description = "What could not be read this time.")]
    Unread(String),
}

impl Gap {
    pub const fn is_unread(&self) -> bool { matches!(self, Self::Unread(_)) }
}

#[cfg(feature = "accounts")]
impl From<&zirbana_accounts::ProviderError> for Gap {
    fn from(error: &zirbana_accounts::ProviderError) -> Self {
        let reason = std::error::Report::new(error).to_string();
        if error.kind() == std::io::ErrorKind::Unsupported { Self::Omitted(reason) } else { Self::Unread(reason) }
    }
}
