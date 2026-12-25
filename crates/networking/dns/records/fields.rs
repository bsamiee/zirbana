use hickory_resolver::proto::rr::rdata::HTTPS;
use hickory_resolver::proto::rr::{RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use zirbana_accounts::{Provider, ProviderError};

use super::RecordKey;
use super::presentation::{TextForm, caa, parameters, parse_value, presentation};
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
    #[serde(alias = "cname", alias = "exchange", alias = "ipv4Address", alias = "ipv6Address", alias = "nsdname", alias = "ptrdname", alias = "target")]
    pub data: Option<String>,
    pub value: Option<String>,
}

impl Fields {
    pub(crate) fn decode(&self, provider: Provider, key: &RecordKey) -> Result<RData, DnsError> {
        let missing = || ProviderError::incomplete(provider, key);
        let number = |field: Option<u16>| field.ok_or_else(missing);
        let data = || self.data.as_deref().ok_or_else(missing);
        let parsed = |text: &str| parse_value(key, text, TextForm::Bare);
        match key.kind {
            RecordType::CAA => caa(self.flags.ok_or_else(missing)?, self.tag.as_deref().ok_or_else(missing)?, self.value.as_deref().map_or_else(data, Ok)?.as_bytes()),
            RecordType::HTTPS | RecordType::SVCB => parsed(&format!("{} {} {}", number(self.priority)?, data()?, self.value.as_deref().unwrap_or_default())),
            RecordType::MX => parsed(&format!("{} {}", number(self.priority)?, data()?)),
            RecordType::SRV => parsed(&format!("{} {} {} {}", number(self.priority)?, number(self.weight)?, number(self.port)?, data()?)),
            _ => parsed(data()?),
        }
    }

    pub(crate) fn encode(value: &RData) -> Result<Self, DnsError> {
        let named = |data: String| Self { data: Some(data), ..Self::default() };
        match value {
            RData::MX(mail) => Ok(Self { priority: Some(mail.preference), ..named(TextForm::Bare.name(&mail.exchange)) }),
            RData::SRV(service) => Ok(Self { priority: Some(service.priority), weight: Some(service.weight), port: Some(service.port), ..named(TextForm::Bare.name(&service.target)) }),
            RData::SVCB(binding) | RData::HTTPS(HTTPS(binding)) => {
                let parameters = parameters(binding, TextForm::Bare).join(" ");
                Ok(Self { priority: Some(binding.svc_priority), value: Some(parameters), ..named(TextForm::Bare.name(&binding.target_name)) })
            }
            RData::CAA(record) => {
                let text = str::from_utf8(&record.value).map_err(DnsError::protocol("encode the CAA record value"))?;
                Ok(Self { flags: Some(record.flags()), tag: Some(record.tag.clone()), ..named(text.to_owned()) })
            }
            value => Ok(named(presentation(value, TextForm::Zone))),
        }
    }
}
