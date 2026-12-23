use core::num::NonZero;
use core::time::Duration;

use jiff::Timestamp;
use secrecy::SecretString;
use serde::Deserialize;
use zirbana_accounts::{Provider, ProviderError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct EnrollmentKey {
    pub id: String,
    pub expires: Timestamp,
    #[serde(rename = "key")]
    pub secret: SecretString,
}

#[derive(Debug, Clone, Copy)]
pub struct EnrollmentKeySpec<'key> {
    pub description: &'key str,
    pub lifetime: Duration,
    pub ephemeral: bool,
}

impl EnrollmentKeySpec<'_> {
    pub(crate) fn seconds(&self, provider: Provider) -> Result<NonZero<u64>, ProviderError> {
        let seconds = self.lifetime.as_secs().saturating_add(u64::from(self.lifetime.subsec_nanos() != 0));
        NonZero::new(seconds).ok_or_else(|| ProviderError::configuration(provider, self.description, "an enrollment key needs a lifetime"))
    }
}
