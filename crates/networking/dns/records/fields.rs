use hickory_resolver::proto::rr::rdata::{CNAME, MX, NS, PTR, SRV};
use hickory_resolver::proto::rr::{RData, RecordType};
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use zirbana_accounts::{Provider, ProviderError};

use super::presentation::{caa, parse_value, presentation};
use super::{RecordKey, absolute};
use crate::errors::DnsError;

// --- [TYPES] ---------------------------------------------------------------------------

#[skip_serializing_none]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Fields {
    #[serde(alias = "preference")]
    pub priority: Option<u16>,
    pub weight: Option<u16>,
    pub port: Option<u16>,
    pub flags: Option<u8>,
    pub tag: Option<String>,
    #[serde(alias = "cname", alias = "exchange", alias = "ipv4Address", alias = "ipv6Address", alias = "nsdname", alias = "ptrdname", alias = "target", alias = "value")]
    pub data: Option<String>,
}

impl Fields {
    pub(crate) fn decode(&self, provider: Provider, key: &RecordKey) -> Result<RData, DnsError> {
        let missing = || ProviderError::incomplete(provider, key);
        let data = self.data.as_deref().ok_or_else(missing)?;
        let priority = self.priority.ok_or_else(missing);
        match key.kind {
            RecordType::MX => Ok(RData::MX(MX::new(priority?, absolute(data)?))),
            RecordType::SRV => Ok(RData::SRV(SRV::new(priority?, self.weight.ok_or_else(missing)?, self.port.ok_or_else(missing)?, absolute(data)?))),
            RecordType::CAA => caa(self.flags.ok_or_else(missing)?, self.tag.as_deref().ok_or_else(missing)?, data.as_bytes()),
            RecordType::NS => absolute(data).map(|target| RData::NS(NS(target))),
            RecordType::PTR => absolute(data).map(|target| RData::PTR(PTR(target))),
            _ => parse_value(key, data, true),
        }
    }

    pub(crate) fn encode(value: &RData) -> Result<Self, DnsError> {
        let named = |data: String| Self { data: Some(data), ..Self::default() };
        match value {
            RData::MX(mail) => Ok(Self { priority: Some(mail.preference), ..named(mail.exchange.to_ascii()) }),
            RData::SRV(service) => Ok(Self { priority: Some(service.priority), weight: Some(service.weight), port: Some(service.port), ..named(service.target.to_ascii()) }),
            RData::CAA(record) => {
                let text = str::from_utf8(&record.value).map_err(DnsError::protocol("encode the CAA record value"))?;
                Ok(Self { flags: Some(record.flags()), tag: Some(record.tag.clone()), ..named(text.to_owned()) })
            }
            RData::CNAME(CNAME(target)) | RData::NS(NS(target)) | RData::PTR(PTR(target)) => Ok(named(target.to_ascii())),
            value => Ok(named(presentation(value))),
        }
    }
}
