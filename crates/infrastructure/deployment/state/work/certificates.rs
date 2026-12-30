use core::iter;

use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use zirbana::names::{Email, Name};
use zirbana::provider::{DnsZone, ProviderName};
use zirbana::route::{Acme, Authority, ExternalAccount};
use zirbana_certificates::acme::{LetsEncrypt, Order};
use zirbana_certificates::{Certificate, PrivateKey, SubjectName};
use zirbana_dns::{Publication, Stage};

use super::{Rewrite, Staged};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CERTIFICATES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Issuer {
    Environment,
    Public { directory: String, profile: Option<ProviderName> },
}

impl From<&Acme> for Issuer {
    fn from(Acme { authority, profile, .. }: &Acme) -> Self { Self::Public { directory: directory(authority.as_ref()), profile: profile.clone() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CertificateRequest {
    pub issuer: Issuer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IssuedCertificate {
    pub names: NEBTreeSet<SubjectName>,
    pub fingerprint: String,
    pub expires: Timestamp,
}

impl IssuedCertificate {
    pub(crate) fn new(names: NEBTreeSet<SubjectName>, certificate: &Certificate) -> Self { Self { names, fingerprint: certificate.fingerprint(), expires: *certificate.validity.end() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenewalSchedule {
    pub fingerprint: String,
    pub at: Timestamp,
    pub ask_again: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum KeyMaterial {
    Ordered(PrivateKey),
    Issued(Certificate),
}

impl KeyMaterial {
    pub(crate) const fn certificate(&self) -> Option<&Certificate> { if let Self::Issued(certificate) = self { Some(certificate) } else { None } }
}

// --- [ACCOUNTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthorityAccount {
    pub directory: String,
    pub contact: Email,
    pub external: Option<ExternalAccount>,
}

impl AuthorityAccount {
    pub(crate) fn is_same_account(&self, other: &Self) -> bool {
        let [own, others] = [self, other].map(|account| (&account.directory, account.external.as_ref().map(|external| &external.id)));
        own == others
    }
}

impl From<&Acme> for AuthorityAccount {
    fn from(Acme { email, authority, .. }: &Acme) -> Self {
        Self { directory: directory(authority.as_ref()), contact: email.clone(), external: authority.as_ref().and_then(|authority| authority.external_account.clone()) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegisteredAccount {
    pub id: String,
}

// --- [ORDERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Proof {
    pub declared: DnsZone,
    pub publication: Publication,
    pub mirror: Option<Publication>,
}

impl Proof {
    pub(crate) fn is_written(&self) -> bool { iter::chain([&self.publication], &self.mirror).all(|copy| matches!(copy.stage, Stage::Accepted { .. } | Stage::Served)) }

    fn withdrawn(self) -> Self { Self { publication: self.publication.revised([]), mirror: self.mirror.map(|mirror| mirror.revised([])), ..self } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum OrderOutcome {
    Issued,
    Renamed,
    Refused(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum OrderStage {
    Ordering(Order),
    Proving { order: Order, proofs: Vec<Proof> },
    Validating { order: Order, proofs: Vec<Proof> },
    Withdrawing { proofs: Vec<Proof>, outcome: OrderOutcome },
}

impl OrderStage {
    pub(crate) const fn order(&self) -> Option<&Order> {
        match self {
            Self::Ordering(order) | Self::Proving { order, .. } | Self::Validating { order, .. } => Some(order),
            Self::Withdrawing { .. } => None,
        }
    }

    pub(crate) fn ended(self, outcome: OrderOutcome) -> Self {
        let proofs = match self {
            Self::Ordering(_) => Vec::new(),
            Self::Proving { proofs, .. } | Self::Validating { proofs, .. } => proofs.into_iter().map(Proof::withdrawn).collect(),
            Self::Withdrawing { proofs, .. } => proofs,
        };
        Self::Withdrawing { proofs, outcome }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrderProgress {
    pub stage: OrderStage,
    pub not_before: Option<Timestamp>,
}

impl From<OrderStage> for OrderProgress {
    fn from(stage: OrderStage) -> Self { Self { stage, not_before: None } }
}

impl Staged for OrderProgress {
    fn stage(&self) -> &'static str {
        match &self.stage {
            OrderStage::Ordering(_) => "ordering",
            OrderStage::Proving { .. } => "publishing the proofs",
            OrderStage::Validating { .. } => "waiting for the authority",
            OrderStage::Withdrawing { .. } => "taking the proofs back",
        }
    }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn directory(authority: Option<&Authority>) -> String { authority.map_or_else(|| LetsEncrypt::Production.url().to_owned(), |authority| authority.directory.as_ref().to_string()) }
