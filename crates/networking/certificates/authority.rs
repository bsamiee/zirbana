use core::iter;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::ops::RangeInclusive;
use std::collections::BTreeMap;
use std::io::ErrorKind;

use ipnet::IpNet;
use jiff::Timestamp;
use nonempty_collections::{NEBTreeSet, nebts};
use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose, NameConstraints, SanType,
    date_time_ymd,
};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use x509_cert::attr::AttributeTypeAndValue;
use x509_cert::der::asn1::Any;
use x509_cert::der::{self, Decode, Encode, Tag, oid::db::rfc4519::COMMON_NAME};
use x509_cert::name::RelativeDistinguishedName;

use crate::certificate::{Certificate, CertificateError};
use crate::names::{Domain, SubjectName};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [AUTHORITIES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, derive_more::From)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    Domain(Domain),
    Range(IpNet),
}

impl From<&SubjectName> for Scope {
    fn from(name: &SubjectName) -> Self {
        match name {
            SubjectName::Dns(domain) => Self::Domain(domain.clone()),
            SubjectName::Ip(address) => Self::Range((*address).into()),
        }
    }
}

impl Scope {
    pub fn private() -> NEBTreeSet<Self> {
        let [ten, twelve, sixteen, shared] =
            [([10, 0, 0, 0], 8), ([172, 16, 0, 0], 12), ([192, 168, 0, 0], 16), ([100, 64, 0, 0], 10)].map(|(network, length)| Self::Range(IpNet::new_assert(network.into(), length)));
        nebts![ten, twelve, sixteen, shared, Self::Range(IpNet::new_assert(Ipv6Addr::new(0xFC00, 0, 0, 0, 0, 0, 0, 0).into(), 7))]
    }

    fn covers(&self, part: &Self) -> bool {
        match (self, part) {
            (Self::Domain(zone), Self::Domain(domain)) => AsRef::<str>::as_ref(domain).strip_suffix(zone.base()).is_some_and(|below| below.is_empty() || below.ends_with('.')),
            (Self::Range(range), Self::Range(part)) => range.contains(part),
            (Self::Domain(_), Self::Range(_)) | (Self::Range(_), Self::Domain(_)) => false,
        }
    }

    fn subtree(&self) -> GeneralSubtree {
        match self {
            Self::Domain(zone) => GeneralSubtree::DnsName(zone.base().to_owned()),
            Self::Range(range) => GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(range.network(), range.prefix_len())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authority {
    name: String,
    scope: NEBTreeSet<Scope>,
    certificate: Certificate,
}

impl Authority {
    pub fn new(name: &str, scope: NEBTreeSet<Scope>, validity: &RangeInclusive<Timestamp>) -> Result<Self, AuthorityError> {
        let key = KeyPair::generate()?;
        let name = format!("{name} {:.16}", hex::encode(Sha256::digest(key.public_key_raw())));
        let mut contents = signed(validity);
        contents.distinguished_name.push(DnType::CommonName, name.as_str());
        contents.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        contents.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        let everything = [IpAddr::V4(Ipv4Addr::UNSPECIFIED), IpAddr::V6(Ipv6Addr::UNSPECIFIED)].map(|address| GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(address, 0)));
        let (domains, ranges): (Vec<_>, Vec<_>) = scope.iter().partition(|scope| matches!(scope, Scope::Domain(_)));
        let excluded = domains.is_empty().then(|| GeneralSubtree::DnsName(String::new())).into_iter().chain(everything.into_iter().filter(|_| ranges.is_empty()));
        contents.name_constraints = Some(NameConstraints { permitted_subtrees: scope.iter().map(Scope::subtree).collect(), excluded_subtrees: excluded.collect() });
        let certificate = [contents.self_signed(&key)?.pem(), key.serialize_pem()].concat().parse()?;
        Ok(Self { name, scope, certificate })
    }

    pub fn certificate(&self) -> &str { &self.certificate.chain }

    fn subject_hash(&self) -> Result<String, der::Error> {
        let name = self.name.split_ascii_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
        let subject = RelativeDistinguishedName::try_from(vec![AttributeTypeAndValue { oid: COMMON_NAME, value: Any::new(Tag::Utf8String, name.into_bytes())? }])?;
        let [first, second, third, fourth, ..] = <[u8; 20]>::from(Sha1::digest(subject.to_der()?));
        Ok(format!("{:08x}", u32::from_le_bytes([first, second, third, fourth])))
    }

    fn covers(&self, part: &Scope) -> bool { self.scope.iter().any(|scope| scope.covers(part)) }

    fn permits(&self, names: &NEBTreeSet<SubjectName>, at: Timestamp) -> bool { names.iter().all(|name| self.covers(&name.into())) && at < *self.certificate.validity.end() }

    pub fn issue(&self, names: &NEBTreeSet<SubjectName>, validity: &RangeInclusive<Timestamp>) -> Result<Certificate, AuthorityError> {
        let refused = names.iter().find(|name| !self.covers(&(*name).into()));
        refused.map_or(Ok(()), |name| Err(AuthorityError::OutOfScope { authority: self.name.clone(), name: name.clone() }))?;
        let end = *self.certificate.validity.end();
        let validity = Some(*validity.start()..=end.min(*validity.end())).filter(|validity| !validity.is_empty()).ok_or_else(|| AuthorityError::Expired { authority: self.name.clone(), end })?;
        let key = KeyPair::generate()?;
        let subject_names = names.iter().map(|name| match name {
            SubjectName::Dns(domain) => Ok(SanType::DnsName(domain.to_string().try_into()?)),
            SubjectName::Ip(address) => Ok(SanType::IpAddress(*address)),
        });
        let mut leaf = signed(&validity);
        leaf.distinguished_name.push(DnType::OrganizationName, self.name.as_str());
        leaf.subject_alt_names = subject_names.collect::<Result<_, rcgen::Error>>()?;
        leaf.is_ca = IsCa::ExplicitNoCa;
        leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth, ExtendedKeyUsagePurpose::ClientAuth];
        let issuer = Issuer::from_ca_cert_der(&self.certificate.leaf, self.certificate.key.pair()?)?;
        Ok([leaf.signed_by(&key, &issuer)?.pem(), key.serialize_pem()].concat().parse()?)
    }

    fn has_issued(&self, certificate: &Certificate) -> bool {
        let [issued, own] = [&certificate.leaf, &self.certificate.leaf].map(|leaf| x509_cert::Certificate::from_der(leaf));
        issued.is_ok_and(|issued| own.is_ok_and(|own| issued.tbs_certificate().issuer() == own.tbs_certificate().subject()))
    }
}

// --- [REPLACEMENT]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trust {
    pub former: Option<Authority> = None,
    pub current: Authority,
    pub next: Option<Authority> = None,
}

impl Trust {
    pub const fn is_settled(&self) -> bool { self.former.is_none() && self.next.is_none() }

    fn authorities(&self) -> impl Iterator<Item = &Authority> { self.former.iter().chain(iter::once(&self.current)).chain(&self.next) }

    // --- [ISSUANCE]

    fn issuer(&self, names: &NEBTreeSet<SubjectName>, at: Timestamp) -> &Authority { self.next.as_ref().filter(|_| !self.current.permits(names, at)).unwrap_or(&self.current) }

    pub fn permits(&self, names: &NEBTreeSet<SubjectName>, at: Timestamp) -> bool { self.issuer(names, at).permits(names, at) }

    pub fn issue(&self, names: &NEBTreeSet<SubjectName>, validity: &RangeInclusive<Timestamp>) -> Result<Certificate, AuthorityError> { self.issuer(names, *validity.start()).issue(names, validity) }

    pub fn has_issued(&self, certificate: &Certificate, names: &NEBTreeSet<SubjectName>, now: Timestamp) -> bool { self.issuer(names, now).has_issued(certificate) }

    pub fn is_current(&self, certificate: &Certificate, names: &NEBTreeSet<SubjectName>, now: Timestamp) -> bool {
        names.iter().all(|name| certificate.answers_for(name)) && now < certificate.renew_at() && self.has_issued(certificate, names, now)
    }

    // --- [CLIENTS]

    pub fn bundle(&self) -> String { self.authorities().map(Authority::certificate).collect() }

    pub fn directory(&self) -> Result<BTreeMap<String, &str>, CertificateError> {
        self.authorities().map(|authority| Ok((format!("{}.0", authority.subject_hash()?), authority.certificate()))).collect()
    }

    // --- [CHANGE]

    pub fn needs_next(&self, scope: &NEBTreeSet<Scope>, now: Timestamp) -> bool {
        self.is_settled() && (now >= self.current.certificate.renew_at() || !scope.iter().all(|part| self.current.covers(part)))
    }

    pub fn introduce(self, next: Authority) -> Self { if self.is_settled() { Self { next: Some(next), ..self } } else { self } }

    pub fn advance(self) -> Self {
        match self.next {
            Some(next) => Self { former: Some(self.current), current: next, next: None },
            None => Self { former: None, ..self },
        }
    }
}

// --- [FAILURES]

#[derive(Debug, thiserror::Error)]
pub enum AuthorityError {
    #[error("{authority} issues no certificate for `{name}`, as its own certificate does not permit that name")]
    OutOfScope { authority: String, name: SubjectName },
    #[error("the certificate of {authority} ended at {end}, so clients would accept none it issues")]
    Expired { authority: String, end: Timestamp },
    #[error("the certificate cannot be signed")]
    Unsigned(#[from] rcgen::Error),
    #[error("the signed certificate cannot be used")]
    Unusable(#[from] CertificateError),
}

impl AuthorityError {
    pub const fn kind(&self) -> ErrorKind {
        match self {
            Self::OutOfScope { .. } | Self::Expired { .. } => ErrorKind::InvalidInput,
            Self::Unsigned(_) | Self::Unusable(_) => ErrorKind::Other,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn signed(validity: &RangeInclusive<Timestamp>) -> CertificateParams {
    let at = |moment: &Timestamp| date_time_ymd(1970, 1, 1) + moment.duration_since(Timestamp::UNIX_EPOCH).unsigned_abs();
    let mut contents = CertificateParams::default();
    (contents.not_before, contents.not_after) = (at(validity.start()), at(validity.end()));
    contents.distinguished_name = DistinguishedName::new();
    contents.use_authority_key_identifier_extension = true;
    contents
}
