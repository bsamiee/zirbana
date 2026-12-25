use core::iter;

use hickory_resolver::proto::rr::{RData, RecordType};
use itertools::Itertools;
use serde_json::{Map, Value};
use zirbana_accounts::{Provider, ProviderError};

use super::RecordKey;
use super::presentation::TextForm;
use crate::errors::DnsError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn decode(provider: Provider, key: &RecordKey, names: &[&str], fields: &Map<String, Value>) -> Result<RData, DnsError> {
    let stated = |name: &&str| match fields.get(*name) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(Value::Number(number)) => Ok(number.to_string()),
        _ if [RecordType::HTTPS, RecordType::SVCB].contains(&key.kind) => Ok(String::new()),
        _ => Err(ProviderError::incomplete(provider, key)),
    };
    let mut texts = names.iter().map(stated).collect::<Result<Vec<_>, _>>()?;
    let raw = texts.pop_if(|last| key.kind == RecordType::CAA || key.kind == RecordType::TXT && !last.starts_with('"'));
    let quoted = raw.iter().flat_map(|text| text.as_bytes().chunks(u8::MAX.into()).pad_using(1, |_| &[])).map(|part| TextForm::ZONE.quoted(part)).collect::<Vec<_>>();
    TextForm::ZONE.parse(key, &texts.into_iter().chain(quoted).join(" "))
}

pub(crate) fn encode(value: &RData, names: &[&str]) -> Result<Map<String, Value>, DnsError> {
    let written = match value {
        RData::CAA(issuer) => format!("{} {} {}", issuer.flags(), issuer.tag, str::from_utf8(&issuer.value).map_err(DnsError::protocol("write the value of a CAA record as text"))?),
        other => TextForm::ZONE.write(other),
    };
    let texts = written.splitn(names.len(), ' ').chain(iter::repeat(""));
    let stated = iter::zip(names, texts).map(|(name, text)| match text.parse::<u16>() {
        Ok(number) if Some(name) != names.last() => ((*name).to_owned(), number.into()),
        _ => ((*name).to_owned(), text.into()),
    });
    Ok(stated.collect())
}
