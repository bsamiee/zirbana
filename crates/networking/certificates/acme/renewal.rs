use core::ops::RangeInclusive;
use core::time::Duration;
use std::error::Report;

use instant_acme::{CertificateIdentifier, RenewalInfo};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Account;
use super::errors::RequestError;
use crate::certificate::{Certificate, CertificateError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("{authority}.{serial}")]
pub struct CertificateId {
    authority: String,
    serial: String,
}

impl TryFrom<&Certificate> for CertificateId {
    type Error = CertificateError;

    fn try_from(certificate: &Certificate) -> Result<Self, CertificateError> {
        let CertificateIdentifier { authority_key_identifier, serial } = CertificateIdentifier::try_from(&certificate.leaf).map_err(|_| CertificateError::NoAuthority)?;
        Ok(Self { authority: authority_key_identifier.into_owned(), serial: serial.into_owned() })
    }
}

impl<'id> From<&'id CertificateId> for CertificateIdentifier<'id> {
    fn from(CertificateId { authority, serial }: &'id CertificateId) -> Self { Self { authority_key_identifier: authority.into(), serial: serial.into() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Renewal {
    pub fingerprint: String,
    pub at: Timestamp,
    pub ask_again: Timestamp,
    pub basis: Basis,
}

impl Renewal {
    pub fn unanswered(certificate: &Certificate, former: Option<&Self>, reason: &RequestError) -> Self {
        let is_temporary = matches!(reason, RequestError::Unanswered(_)) || matches!(reason, RequestError::Refused { status, .. } if status.is_server_error());
        let interval = Duration::from_hours(if is_temporary { 1 } else { 6 });
        let (fingerprint, fallback) = (certificate.fingerprint(), certificate.renew_at());
        let earlier = former.filter(|former| former.fingerprint == fingerprint && former.at < fallback);
        let (at, basis) = earlier.map_or_else(|| (fallback, Basis::Lifetime { reason: Report::new(reason).to_string() }), |former| (former.at, former.basis.clone()));
        Self { fingerprint, at, ask_again: reason.retry_at().unwrap_or_else(|| Timestamp::now() + interval), basis }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Basis {
    Window { explanation: Option<String> },
    Lifetime { reason: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    pub async fn renewal(&self, certificate: &Certificate, former: Option<&Renewal>) -> Renewal {
        self.suggested(certificate).await.unwrap_or_else(|reason| Renewal::unanswered(certificate, former, &reason))
    }

    async fn suggested(&self, certificate: &Certificate) -> Result<Renewal, RequestError> {
        const INTERVALS: RangeInclusive<Duration> = Duration::from_mins(1)..=Duration::from_hours(24);
        let now = Timestamp::now();
        certificate.validity.contains(&now).ok_or_else(|| RequestError::Unsupported("window for a certificate that is not valid now".to_owned()))?;
        let id = CertificateId::try_from(certificate)?;
        let (RenewalInfo { suggested_window, explanation_url }, interval) = self.session.renewal_info(&CertificateIdentifier::from(&id)).await?;
        let [start, end] = [suggested_window.start, suggested_window.end].map(|at| Timestamp::from_second(at.unix_timestamp()).unwrap_or(Timestamp::MAX));
        (start < end).ok_or_else(|| RequestError::Unsupported(format!("usable window, as its own ends at {end} and starts at {start}")))?;
        let [high, low, ..] = <[u8; 32]>::from(Sha256::digest(&certificate.leaf));
        Ok(Renewal {
            fingerprint: certificate.fingerprint(),
            at: start + end.duration_since(start) / (1 << u16::BITS) * i32::from(u16::from_be_bytes([high, low])),
            ask_again: now + interval.clamp(*INTERVALS.start(), *INTERVALS.end()),
            basis: Basis::Window { explanation: explanation_url },
        })
    }
}
