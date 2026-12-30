use core::ops::RangeInclusive;
use core::time::Duration;
use std::error::Report;

use instant_acme::{CertificateIdentifier, RenewalInfo};
use jiff::Timestamp;
use rustls_pki_types::Der;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x509_cert::der::{Decode, EncodeValue};
use x509_cert::ext::pkix::AuthorityKeyIdentifier;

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
        let parsed = x509_cert::Certificate::from_der(&certificate.leaf)?;
        let contents = parsed.tbs_certificate();
        let authority = contents.get_extension::<AuthorityKeyIdentifier>()?.and_then(|(_, extension)| extension.key_identifier).ok_or(CertificateError::NoAuthority)?;
        let mut serial = Vec::new();
        contents.serial_number().encode_value(&mut serial)?;
        let CertificateIdentifier { authority_key_identifier, serial } = CertificateIdentifier::new(Der::from_slice(authority.as_bytes()), Der::from_slice(&serial));
        Ok(Self { authority: authority_key_identifier.into_owned(), serial: serial.into_owned() })
    }
}

impl<'id> From<&'id CertificateId> for CertificateIdentifier<'id> {
    fn from(CertificateId { authority, serial }: &'id CertificateId) -> Self { Self { authority_key_identifier: authority.into(), serial: serial.into() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Renewal {
    pub at: Timestamp,
    pub ask_again: Timestamp,
    pub basis: Basis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Basis {
    Window { explanation: Option<String> },
    Lifetime { reason: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Account {
    pub async fn renewal(&self, certificate: &Certificate) -> Renewal {
        const INTERVAL: Duration = Duration::from_hours(6);
        let now = Timestamp::now();
        self.suggested(certificate, now).await.unwrap_or_else(|error| Renewal {
            at: certificate.renew_at(),
            ask_again: error.retry_at().unwrap_or(now + INTERVAL),
            basis: Basis::Lifetime { reason: Report::new(error).to_string() },
        })
    }

    async fn suggested(&self, certificate: &Certificate, now: Timestamp) -> Result<Renewal, RequestError> {
        const INTERVALS: RangeInclusive<Duration> = Duration::from_mins(1)..=Duration::from_hours(24);
        certificate.validity.contains(&now).ok_or_else(|| RequestError::Unsupported("window for a certificate that is not valid now".to_owned()))?;
        let id = CertificateId::try_from(certificate)?;
        let (RenewalInfo { suggested_window, explanation_url }, interval) = self.session.renewal_info(&CertificateIdentifier::from(&id)).await?;
        let [start, end] = [suggested_window.start, suggested_window.end].map(|at| Timestamp::from_second(at.unix_timestamp()).unwrap_or(Timestamp::MAX));
        (start < end).ok_or_else(|| RequestError::Unsupported(format!("usable window, as its own ends at {end} and starts at {start}")))?;
        let [high, low, ..] = <[u8; 32]>::from(Sha256::digest(&certificate.leaf));
        Ok(Renewal {
            at: start + end.duration_since(start) / (1 << u16::BITS) * i32::from(u16::from_be_bytes([high, low])),
            ask_again: now + interval.clamp(*INTERVALS.start(), *INTERVALS.end()),
            basis: Basis::Window { explanation: explanation_url },
        })
    }
}
