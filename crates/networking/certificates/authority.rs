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
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use x509_cert::der::asn1::{Any, ObjectIdentifier};
use x509_cert::der::{self, Decode, Encode, Tag};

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

impl Scope {
    #[must_use]
    pub fn private() -> NEBTreeSet<Self> {
        let [ten, twelve, sixteen, shared] =
            [([10, 0, 0, 0], 8), ([172, 16, 0, 0], 12), ([192, 168, 0, 0], 16), ([100, 64, 0, 0], 10)].map(|(network, length)| Self::Range(IpNet::new_assert(network.into(), length)));
        nebts![ten, twelve, sixteen, shared, Self::Range(IpNet::new_assert(Ipv6Addr::new(0xFC00, 0, 0, 0, 0, 0, 0, 0).into(), 7))]
    }

    fn covers(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Domain(_), Self::Domain(domain)) => self.holds(&SubjectName::Dns(domain.clone())),
            (Self::Range(range), Self::Range(part)) => range.contains(part),
            (Self::Domain(_), Self::Range(_)) | (Self::Range(_), Self::Domain(_)) => false,
        }
    }

    fn holds(&self, name: &SubjectName) -> bool {
        match (self, name) {
            (Self::Domain(zone), SubjectName::Dns(domain)) => {
                let domain: &str = domain.as_ref();
                domain.strip_suffix(zone.base()).is_some_and(|below| below.is_empty() || below.ends_with('.'))
            }
            (Self::Range(range), SubjectName::Ip(address)) => range.contains(address),
            (Self::Domain(_), SubjectName::Ip(_)) | (Self::Range(_), SubjectName::Dns(_)) => false,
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
        let mut contents = issuing(&name, validity);
        contents.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        let everything = [IpAddr::V4(Ipv4Addr::UNSPECIFIED), IpAddr::V6(Ipv6Addr::UNSPECIFIED)].map(|address| GeneralSubtree::IpAddress(CidrSubnet::from_addr_prefix(address, 0)));
        let (domains, ranges): (Vec<_>, Vec<_>) = scope.iter().partition(|scope| matches!(scope, Scope::Domain(_)));
        let excluded = domains.is_empty().then(|| GeneralSubtree::DnsName(String::new())).into_iter().chain(everything.into_iter().filter(|_| ranges.is_empty()));
        contents.name_constraints = Some(NameConstraints { permitted_subtrees: scope.iter().map(Scope::subtree).collect(), excluded_subtrees: excluded.collect() });
        let certificate = [contents.self_signed(&key)?.pem(), key.serialize_pem()].concat().parse()?;
        Ok(Self { name, scope, certificate })
    }

    #[must_use]
    pub fn certificate(&self) -> &str { &self.certificate.chain }

    fn subject_hash(&self) -> Result<String, der::Error> {
        const COMMON_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");
        let encoded = |tag: Tag, contents: &[u8]| Any::new(tag, contents)?.to_der();
        let name = self.name.split_ascii_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
        let attribute = [COMMON_NAME.to_der()?, encoded(Tag::Utf8String, name.as_bytes())?].concat();
        let subject = encoded(Tag::Set, &encoded(Tag::Sequence, &attribute)?)?;
        let [first, second, third, fourth, ..] = <[u8; 20]>::from(Sha1::digest(subject));
        Ok(format!("{:08x}", u32::from_le_bytes([first, second, third, fourth])))
    }

    fn refused<'name>(&self, names: &'name NEBTreeSet<SubjectName>) -> Option<&'name SubjectName> { names.iter().find(|name| !self.scope.iter().any(|scope| scope.holds(name))) }

    fn permits(&self, names: &NEBTreeSet<SubjectName>, at: Timestamp) -> bool { self.refused(names).is_none() && at < *self.certificate.validity.end() }

    pub fn issue(&self, names: &NEBTreeSet<SubjectName>, validity: &RangeInclusive<Timestamp>) -> Result<Certificate, AuthorityError> {
        self.refused(names).map_or(Ok(()), |name| Err(AuthorityError::OutOfScope { authority: self.name.clone(), name: name.clone() }))?;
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
        let issuer = Issuer::new(issuing(&self.name, &self.certificate.validity), KeyPair::from_pem(self.certificate.key.expose_secret())?);
        Ok([leaf.signed_by(&key, &issuer)?.pem(), key.serialize_pem()].concat().parse()?)
    }

    fn has_issued(&self, certificate: &Certificate) -> Result<bool, der::Error> {
        let [issued, own] = [&certificate.leaf, &self.certificate.leaf].map(|leaf| x509_cert::Certificate::from_der(leaf));
        Ok(issued?.tbs_certificate().issuer() == own?.tbs_certificate().subject())
    }
}

// --- [REPLACEMENT]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Trust {
    Settled(Authority),
    Introducing { current: Authority, next: Authority },
    Retiring { former: Authority, current: Authority },
}

impl Trust {
    #[must_use]
    pub const fn current(&self) -> &Authority {
        match self {
            Self::Settled(current) | Self::Introducing { current, .. } | Self::Retiring { current, .. } => current,
        }
    }

    fn issuer(&self, names: &NEBTreeSet<SubjectName>, at: Timestamp) -> &Authority {
        match self {
            Self::Introducing { current, next } if !current.permits(names, at) => next,
            Self::Settled(current) | Self::Introducing { current, .. } | Self::Retiring { current, .. } => current,
        }
    }

    #[must_use]
    pub fn permits(&self, names: &NEBTreeSet<SubjectName>, at: Timestamp) -> bool { self.issuer(names, at).permits(names, at) }

    pub fn issue(&self, names: &NEBTreeSet<SubjectName>, validity: &RangeInclusive<Timestamp>) -> Result<Certificate, AuthorityError> { self.issuer(names, *validity.start()).issue(names, validity) }

    #[must_use]
    pub fn bundle(&self) -> String { self.authorities().map(Authority::certificate).collect() }

    pub fn directory(&self) -> Result<BTreeMap<String, &str>, CertificateError> {
        self.authorities().map(|authority| Ok((format!("{}.0", authority.subject_hash()?), authority.certificate()))).collect()
    }

    fn authorities(&self) -> impl Iterator<Item = &Authority> {
        let (first, second) = match self {
            Self::Settled(current) => (current, None),
            Self::Introducing { current: first, next: second } | Self::Retiring { former: first, current: second } => (first, Some(second)),
        };
        iter::once(first).chain(second)
    }

    #[must_use]
    pub fn has_issued(&self, certificate: &Certificate, names: &NEBTreeSet<SubjectName>, now: Timestamp) -> bool { self.issuer(names, now).has_issued(certificate).is_ok_and(|is_own| is_own) }

    #[must_use]
    pub fn is_current(&self, certificate: &Certificate, names: &NEBTreeSet<SubjectName>, now: Timestamp) -> bool {
        names.iter().all(|name| certificate.answers_for(name)) && now < certificate.renew_at() && self.has_issued(certificate, names, now)
    }

    #[must_use]
    pub fn needs_next(&self, scope: &NEBTreeSet<Scope>, now: Timestamp) -> bool {
        match self {
            Self::Settled(current) => now >= current.certificate.renew_at() || !scope.iter().all(|asked| current.scope.iter().any(|own| own.covers(asked))),
            Self::Introducing { .. } | Self::Retiring { .. } => false,
        }
    }

    pub fn introduce(self, next: Authority) -> Result<Self, Box<Self>> {
        match self {
            Self::Settled(current) => Ok(Self::Introducing { current, next }),
            Self::Introducing { .. } | Self::Retiring { .. } => Err(Box::new(self)),
        }
    }

    #[must_use]
    pub fn advance(self) -> Self {
        match self {
            Self::Introducing { current: former, next: current } => Self::Retiring { former, current },
            Self::Settled(current) | Self::Retiring { current, .. } => Self::Settled(current),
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
    #[must_use]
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

fn issuing(name: &str, validity: &RangeInclusive<Timestamp>) -> CertificateParams {
    let mut contents = signed(validity);
    contents.distinguished_name.push(DnType::CommonName, name);
    contents.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    contents
}
