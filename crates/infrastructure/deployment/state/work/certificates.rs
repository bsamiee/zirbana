use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use zirbana::names::Email;
use zirbana::provider::{DnsZone, ProviderName};
use zirbana::route::{Acme, Authority, ExternalAccount};
use zirbana_certificates::acme::{LetsEncrypt, Order, Renewal};
use zirbana_certificates::{Certificate, PrivateKey, SubjectName};
use zirbana_dns::{Publication, Stage};
use zirbana_provisioning::procedure::{self, Cause, Undo};
use zirbana_provisioning::record::Request;

use super::{Infrastructure, stored};
use crate::{DeploymentError, FailureClass};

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

#[stored(strum::EnumTryAs)]
pub enum KeyMaterial {
    Ordered(PrivateKey),
    Issued(Certificate),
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

#[stored]
pub enum OrderStage {
    Ordering(Order),
    Ending(OrderOutcome),
}

#[stored]
pub struct OrderProgress {
    pub stage: OrderStage,
    pub proofs: Vec<Proof> = Vec::new(),
    pub not_before: Option<Timestamp> = None,
}

impl OrderProgress {
    pub(crate) fn is_published(&self) -> bool {
        self.proofs.iter().all(|proof| matches!((&self.stage, &proof.publication.stage), (_, Stage::Served) | (OrderStage::Ending(_), Stage::Accepted { .. })))
    }

    pub(crate) fn ended(self, outcome: OrderOutcome) -> Self {
        let proofs = self.proofs.into_iter().map(|proof| Proof { publication: proof.publication.revised([]), ..proof });
        Self { stage: OrderStage::Ending(outcome), proofs: proofs.collect(), .. }
    }

    pub(super) fn stage(&self) -> &'static str {
        match &self.stage {
            OrderStage::Ending(_) => "taking the proofs back",
            OrderStage::Ordering(_) if !self.is_published() => "publishing the proofs",
            OrderStage::Ordering(_) if self.proofs.is_empty() => "ordering",
            OrderStage::Ordering(_) => "waiting for the authority",
        }
    }
}

impl procedure::Stage<Infrastructure> for OrderProgress {
    fn undo(self, _: &Request<Infrastructure>, cause: Cause<'_, DeploymentError>) -> Undo<Self> {
        match cause {
            Cause::Failed(error) if !matches!(error.class(), FailureClass::Refused | FailureClass::Defect) => Undo::Irreversible,
            _ if matches!(self.stage, OrderStage::Ending(_)) => Undo::Stage(self),
            _ if self.proofs.is_empty() => Undo::Nothing,
            _ => Undo::Stage(self.ended(OrderOutcome::Refused(cause.to_string()))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: Certificate, NEBTreeSet<SubjectName>, Order, PrivateKey, Publication, Renewal }

pub(crate) fn directory(authority: Option<&Authority>) -> String { authority.map_or_else(|| LetsEncrypt::Production.url().to_owned(), |authority| authority.directory.as_ref().to_string()) }
