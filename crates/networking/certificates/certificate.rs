use core::net::IpAddr;
use core::ops::RangeInclusive;
use core::str::FromStr;
use std::collections::BTreeSet;
use std::io::ErrorKind;

use jiff::Timestamp;
use rcgen::{KeyPair, PKCS_ECDSA_P384_SHA384, PublicKeyData, SignatureAlgorithm};
use rustls_pki_types::pem::{self, PemObject};
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_with::DeserializeFromStr;
use sha2::{Digest, Sha256};
use x509_cert::der::pem::{LineEnding, encode_string};
use x509_cert::der::{self, Decode};
use x509_cert::ext::pkix::{SubjectAltName, name::GeneralName};
use x509_cert::time::Time;

use crate::names::SubjectName;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [KEYS]

#[derive(Debug, Clone, DeserializeFromStr)]
pub struct PrivateKey(SecretString);

impl PrivateKey {
    pub fn generate() -> Result<Self, CertificateError> { Self::generate_for(&PKCS_ECDSA_P384_SHA384) }

    pub(crate) fn generate_for(algorithm: &'static SignatureAlgorithm) -> Result<Self, CertificateError> { Ok(Self(KeyPair::generate_for(algorithm)?.serialize_pem().into())) }

    pub(crate) fn pair(&self) -> Result<KeyPair, CertificateError> { Ok(KeyPair::from_pem(self.expose_secret())?) }
}

impl ExposeSecret<str> for PrivateKey {
    fn expose_secret(&self) -> &str { self.0.expose_secret() }
}

impl PartialEq for PrivateKey {
    fn eq(&self, other: &Self) -> bool { self.expose_secret() == other.expose_secret() }
}

impl Eq for PrivateKey {}

impl FromStr for PrivateKey {
    type Err = CertificateError;

    fn from_str(text: &str) -> Result<Self, CertificateError> {
        let keys = PrivateKeyDer::pem_slice_iter(text.as_bytes()).collect::<Result<Vec<_>, _>>()?;
        let [key] = keys.as_slice() else { return Err(CertificateError::Keys { count: keys.len() }) };
        let label = match key {
            PrivateKeyDer::Pkcs1(_) => "RSA PRIVATE KEY",
            PrivateKeyDer::Sec1(_) => "EC PRIVATE KEY",
            _ => "PRIVATE KEY",
        };
        let key = Self(encode_string(label, LineEnding::LF, key.secret_der()).map_err(der::Error::from)?.into());
        key.pair().map(|_| key)
    }
}

impl Serialize for PrivateKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(self.expose_secret()) }
}

#[derive(Debug, Clone)]
pub struct ExternalAccountKey {
    pub id: String,
    pub key: SecretString,
}

// --- [CERTIFICATES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Certificate {
    pub mut(self) chain: String,
    pub mut(self) key: PrivateKey,
    pub mut(self) leaf: CertificateDer<'static>,
    pub mut(self) names: BTreeSet<SubjectName>,
    pub mut(self) validity: RangeInclusive<Timestamp>,
}

impl Certificate {
    pub fn answers_for(&self, name: &SubjectName) -> bool { self.names.iter().any(|own| own.covers(name)) }

    pub fn fingerprint(&self) -> String { hex::encode(Sha256::digest(&self.leaf)) }

    pub fn renew_at(&self) -> Timestamp {
        let (issued, expires) = (*self.validity.start(), *self.validity.end());
        issued + expires.duration_since(issued) / 3 * 2
    }

    pub fn to_pem(&self) -> SecretString { [&self.chain, self.key.expose_secret()].concat().into() }
}

impl FromStr for Certificate {
    type Err = CertificateError;

    fn from_str(text: &str) -> Result<Self, CertificateError> {
        let certificates = CertificateDer::pem_slice_iter(text.as_bytes()).collect::<Result<Vec<_>, _>>()?;
        let leaf = certificates.first().ok_or(CertificateError::NoCertificate)?;
        let key = text.parse::<PrivateKey>()?;

        let parsed = x509_cert::Certificate::from_der(leaf)?;
        let contents = parsed.tbs_certificate();
        let is_own_key = key.pair()?.der_bytes() == contents.subject_public_key_info().subject_public_key.raw_bytes();
        is_own_key.ok_or(CertificateError::ForeignKey)?;

        let alternatives = contents.get_extension::<SubjectAltName>()?.map_or_default(|(_, SubjectAltName(names))| names);
        let [issued, expires] = [contents.validity().not_before, contents.validity().not_after].map(timestamp);
        Ok(Self {
            chain: certificates.iter().map(|certificate| encode_string("CERTIFICATE", LineEnding::LF, certificate)).collect::<Result<_, _>>().map_err(der::Error::from)?,
            key,
            leaf: leaf.clone(),
            names: alternatives.iter().filter_map(subject_name).collect(),
            validity: issued..=expires,
        })
    }
}

impl Serialize for Certificate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(self.to_pem().expose_secret()) }
}

impl<'de> Deserialize<'de> for Certificate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { SecretString::deserialize(deserializer)?.expose_secret().parse().map_err(de::Error::custom) }
}

// --- [FAILURES]

#[derive(Debug, thiserror::Error)]
pub enum CertificateError {
    #[error("the PEM text cannot be read")]
    Pem(#[from] pem::Error),
    #[error("the PEM text holds no certificate")]
    NoCertificate,
    #[error("one private key is needed, and the PEM text holds {count}")]
    Keys { count: usize },
    #[error("the certificate cannot be read")]
    Undecoded(#[from] der::Error),
    #[error("the private key cannot be used")]
    UnusableKey(#[from] rcgen::Error),
    #[error("the private key belongs to another certificate than the first one")]
    ForeignKey,
    #[error("the certificate does not say which key signed it")]
    NoAuthority,
}

impl CertificateError {
    pub const fn kind(&self) -> ErrorKind {
        match self {
            Self::NoAuthority => ErrorKind::Unsupported,
            Self::Pem(_) | Self::NoCertificate | Self::Keys { .. } | Self::Undecoded(_) | Self::UnusableKey(_) | Self::ForeignKey => ErrorKind::InvalidData,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn timestamp(time: Time) -> Timestamp { Timestamp::from_second(time.to_unix_duration().as_secs().cast_signed()).unwrap_or(Timestamp::MAX) }

fn subject_name(name: &GeneralName) -> Option<SubjectName> {
    match name {
        GeneralName::DnsName(domain) => domain.as_str().parse().ok().map(SubjectName::Dns),
        GeneralName::IpAddress(address) => {
            let octets = address.as_bytes();
            <[u8; 4]>::try_from(octets).map(IpAddr::from).or_else(|_| <[u8; 16]>::try_from(octets).map(IpAddr::from)).ok().map(SubjectName::Ip)
        }
        _ => None,
    }
}
