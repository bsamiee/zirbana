use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use zirbana::names::Email;
use zirbana::provider::{DnsZone, ProviderName};
use zirbana::route::{Acme, Authority, ExternalAccount};
use zirbana_certificates::acme::{LetsEncrypt, Order};
use zirbana_certificates::{Certificate, PrivateKey, SubjectName};
use zirbana_dns::{Publication, Stage};

use super::{Infrastructure, stored};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CERTIFICATES]

#[stored(PartialOrd, Ord)]
pub enum Issuer {
    Environment,
    Public { directory: String, profile: Option<ProviderName> },
}

impl Issuer {
    pub(crate) const fn is_public(&self) -> bool { matches!(self, Self::Public { .. }) }
}

impl From<&Acme> for Issuer {
    fn from(Acme { authority, profile, .. }: &Acme) -> Self { Self::Public { directory: directory(authority.as_ref()), profile: profile.clone() } }
}

#[stored]
pub struct CertificateRequest {
    pub issuer: Issuer,
}

#[stored]
pub struct IssuedCertificate {
    pub names: NEBTreeSet<SubjectName>,
    pub fingerprint: String,
    pub expires: Timestamp,
}

impl IssuedCertificate {
    pub(crate) fn new(names: NEBTreeSet<SubjectName>, certificate: &Certificate) -> Self { Self { names, fingerprint: certificate.fingerprint(), expires: *certificate.validity.end() } }
}

#[stored]
pub struct RenewalSchedule {
    pub fingerprint: String,
    pub at: Timestamp,
    pub ask_again: Timestamp,
}

#[stored]
pub enum KeyMaterial {
    Ordered(PrivateKey),
    Issued(Certificate),
}

impl KeyMaterial {
    pub(crate) const fn certificate(&self) -> Option<&Certificate> { if let Self::Issued(certificate) = self { Some(certificate) } else { None } }
}

// --- [ACCOUNTS]

#[stored]
pub struct AuthorityAccount {
    pub directory: String,
    pub contact: Email,
    pub external: Option<ExternalAccount> = None,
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

#[stored]
pub struct RegisteredAccount {
    pub id: String,
}

// --- [ORDERS]

#[stored]
pub struct Proof {
    pub declared: DnsZone,
    pub publication: Publication,
}

#[stored]
pub enum OrderOutcome {
    Issued,
    Obsolete,
    Refused(String),
}

#[stored(Default)]
pub struct OrderProgress {
    pub order: Option<Order> = None,
    pub proofs: Vec<Proof> = Vec::new(),
    pub outcome: Option<OrderOutcome> = None,
    pub not_before: Option<Timestamp> = None,
}

impl OrderProgress {
    pub(crate) fn ended(self, outcome: OrderOutcome) -> Self {
        let proofs = self.proofs.into_iter().map(|proof| Proof { publication: proof.publication.revised([]), ..proof });
        Self { proofs: proofs.collect(), outcome: Some(outcome), .. }
    }

    pub(crate) fn is_published(&self) -> bool {
        let mut copies = self.proofs.iter().flat_map(|proof| proof.publication.copies());
        copies.all(|copy| copy.stage == Stage::Served || self.outcome.is_some() && matches!(copy.stage, Stage::Accepted { .. }))
    }

    pub(super) fn stage(&self) -> &'static str {
        match &self.outcome {
            Some(_) => "taking the proofs back",
            None if !self.is_published() => "publishing the proofs",
            None if self.proofs.is_empty() => "ordering",
            None => "waiting for the authority",
        }
    }
}

zirbana::Rewrite! { Infrastructure: Certificate, NEBTreeSet<SubjectName>, Order, PrivateKey, Publication }

// --- [OPERATIONS] ----------------------------------------------------------------------

fn directory(authority: Option<&Authority>) -> String { authority.map_or_else(|| LetsEncrypt::Production.url().to_owned(), |authority| authority.directory.as_ref().to_string()) }
