use itertools::Itertools;
use zirbana::environment::Environment;
use zirbana::reference::{Address, Segment};
use zirbana::route::Addressed;

use super::hostnames;
use crate::state::Snapshot;
use crate::state::work::certificates::{AuthorityAccount, CertificateRequest, IssuedCertificate, Issuer};
use crate::state::work::{Resource, Settled};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn left<'state>(state: &'state Snapshot, declared: Option<(&Environment, &[Addressed])>) -> impl Iterator<Item = (&'state Address, String)> {
    let declared = declared.map_or_default(|(environment, routes)| hostnames(environment, routes));
    let is_public = declared.values().any(|entity| matches!(entity.issuer, Issuer::Public { .. }));
    state.records.iter().filter(|(_, record)| record.current.is_some() || record.open().is_some()).filter_map(move |(address, record)| match address.segments() {
        [Segment::Route(_), Segment::Certificate] if !declared.contains_key(address) => {
            let issued = record.outputs_of::<CertificateRequest>();
            let issued = issued.map(|IssuedCertificate { names, expires, .. }| format!("the certificate for {}, valid until {expires}", names.into_iter().format(", ")));
            Some((address, issued.unwrap_or_else(|| "an unfinished order for a certificate, with its proofs in DNS".to_owned())))
        }
        [Segment::Ingress, Segment::Certificate] if !is_public => {
            let AuthorityAccount { directory, .. } = AuthorityAccount::work(&record.current.as_ref()?.work)?;
            Some((address, format!("the account at {directory}")))
        }
        _ => None,
    })
}

impl Snapshot {
    pub(crate) fn is_presented(&self, address: &Address) -> bool {
        self.led().any(|host| self.issued_for(host).any(|(subject, _)| address.segments() == [Segment::Route(subject.clone()), Segment::Certificate]))
    }
}
