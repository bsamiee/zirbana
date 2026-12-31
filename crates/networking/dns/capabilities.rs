use std::collections::BTreeSet;

use hickory_resolver::proto::rr::{Name, RecordType};
use zirbana_accounts::Ownership;

use crate::records::{RecordKey, RecordSet, Ttl};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REFUSALS]

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unsupported {
    #[error("the provider holds no record of this type")]
    Type,
    #[error("its zone does not accept a TTL of {seconds}s. Every zone of the provider accepts {minimum}s to {maximum}s")]
    Ttl { seconds: u32, minimum: u32, maximum: u32 },
    #[error("the provider needs its TTL in seconds")]
    AutomaticTtl,
    #[error("its zone proxies no records. A provider with a proxy offers it once the parent zone delegates to it")]
    Proxy,
    #[error("the provider answers no CNAME at the apex of a zone")]
    ApexCname,
    #[error("the provider holds at most {limit} values in such a set")]
    Values { limit: usize },
    #[error("the provider holds at most {limit} characters there")]
    Characters { limit: usize },
    #[error("the changes at its name are more than one request of the provider takes")]
    Request,
    #[error("the provider protects it from changes until somebody removes that protection")]
    Protected,
    #[error("{0}")]
    Value(&'static str),
}

// --- [CAPABILITIES]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub types: Option<&'static [RecordType]> = None,
    pub ownership: Ownership = Ownership::Unrecorded,
    pub ttl: TtlLimits = TtlLimits { .. },
    pub values: Option<usize> = None,
    pub texts: Option<usize> = None,
    pub name_servers: Option<usize> = None,
    pub characters: Option<usize> = None,
    pub value_characters: Option<usize> = None,
    pub transaction: Option<RequestLimits> = None,
    pub proxies: bool = false,
    pub flattens_cnames: bool = false,
    pub separate_records: bool = false,
}

impl Capabilities {
    pub(crate) fn check(&self, apex: &Name, set: &RecordSet) -> Result<(), Unsupported> {
        let RecordKey { name, kind } = set.key();
        self.types.is_none_or(|types| types.contains(kind)).ok_or(Unsupported::Type)?;
        (self.flattens_cnames || *kind != RecordType::CNAME || name != apex).ok_or(Unsupported::ApexCname)?;
        self.check_ttl(set.ttl())?;

        let values = match *kind {
            RecordType::NS => self.name_servers.or(self.values),
            RecordType::TXT => self.texts.or(self.values),
            _ => self.values,
        };
        let sizes = set.zone_values().map(|value| value.chars().count()).collect::<Vec<_>>();
        let within = |limit: Option<usize>, size: usize| limit.filter(|limit| size > *limit).map_or(Ok(()), Err);
        within(values, sizes.len()).map_err(|limit| Unsupported::Values { limit })?;
        let length = within(self.characters, sizes.iter().sum()).and_then(|()| within(self.value_characters, sizes.iter().copied().max().unwrap_or_default()));
        length.map_err(|limit| Unsupported::Characters { limit })
    }

    pub(crate) fn check_ttl(&self, ttl: Ttl) -> Result<(), Unsupported> {
        let TtlLimits { lowest, maximum, automatic, .. } = self.ttl;
        match ttl {
            Ttl::Automatic => automatic.ok_or(Unsupported::AutomaticTtl),
            Ttl::Proxied => self.proxies.ok_or(Unsupported::Proxy),
            Ttl::Seconds(seconds) => (lowest..=maximum).contains(&seconds).ok_or_else(|| self.ttl.refused(seconds)),
        }
    }

    pub(crate) fn names_owner(&self, kind: RecordType) -> bool { self.ownership == Ownership::Writable && (self.separate_records || kind != RecordType::TXT) }

    pub(crate) fn writable(&self, set: &RecordSet) -> RecordSet { if self.ttl.automatic { set.clone() } else { set.with_explicit_ttl() } }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TtlLimits {
    pub minimum: u32 = 0,
    pub lowest: u32 = 0,
    pub maximum: u32 = i32::MAX.cast_unsigned(),
    pub automatic: bool = false,
}

impl TtlLimits {
    pub(crate) const fn refused(self, seconds: u32) -> Unsupported { Unsupported::Ttl { seconds, minimum: self.minimum, maximum: self.maximum } }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestLimits {
    pub additions: usize = usize::MAX,
    pub deletions: usize = usize::MAX,
    pub values: usize = usize::MAX,
    pub characters: usize = usize::MAX,
}

// --- [CAPACITY]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capacity {
    pub capabilities: Capabilities,
    pub limit: Option<usize> = None,
    pub used: Option<usize> = None,
    pub protected: BTreeSet<RecordKey> = BTreeSet::new(),
    pub is_signed: bool = false,
}
