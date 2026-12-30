use core::iter;

use hickory_resolver::proto::rr::{RData, RecordType};
use itertools::Itertools;
use serde_json::{Map, Value};

use crate::capabilities::Unsupported;
use crate::errors::DnsError;
use crate::records::{RecordKey, presentation::PresentationFormat};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn decode(key: &RecordKey, names: &[&str], fields: &Value) -> Result<RData, DnsError> {
    let quoted = |octets: &[u8]| PresentationFormat::ZONE.quoted(octets);
    let stated = |(position, name): (usize, &&str)| match fields.get(*name) {
        Some(Value::String(text)) if is_character_string(key.kind, position) => Ok(quoted(text.as_bytes())),
        Some(Value::String(text)) if key.kind == RecordType::TXT && !text.starts_with('"') => Ok(text.as_bytes().chunks(u8::MAX.into()).pad_using(1, |_| &[]).map(quoted).join(" ")),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(Value::Number(number)) => Ok(number.to_string()),
        Some(Value::Array(parts)) if let Some(parts) = parts.iter().map(Value::as_str).collect::<Option<Vec<_>>>() => Ok(parts.into_iter().map(|part| quoted(part.as_bytes())).join(" ")),
        _ if [RecordType::HTTPS, RecordType::SVCB].contains(&key.kind) => Ok(String::new()),
        _ => Err(DnsError::refused(key, "the provider does not state each part of its value")),
    };
    PresentationFormat::ZONE.parse(key, &names.iter().enumerate().map(stated).collect::<Result<Vec<_>, _>>()?.join(" "))
}

pub(super) fn encode(key: &RecordKey, names: &[&str], value: &RData) -> Result<Map<String, Value>, DnsError> {
    let text = |octets: &[u8]| String::from_utf8(octets.to_vec()).map_err(|_| unsupported(key, Unsupported::Value("the provider takes its text in UTF-8 alone")));
    let texts = match value {
        RData::CAA(issuer) => vec![issuer.flags().to_string(), issuer.tag.clone(), text(&issuer.value)?],
        RData::NAPTR(rule) => {
            let [flags, services, regexp] = [&rule.flags, &rule.services, &rule.regexp].map(|octets| text(octets));
            vec![rule.order.to_string(), rule.preference.to_string(), flags?, services?, regexp?, PresentationFormat::ZONE.name(&rule.replacement)]
        }
        other => PresentationFormat::ZONE.write(other).splitn(names.len(), ' ').map(str::to_owned).collect(),
    };
    let stated = iter::zip(names, texts.into_iter().chain(iter::repeat_with(String::new))).enumerate().map(|(position, (name, text))| match text.parse::<u16>() {
        Ok(number) if position + 1 < names.len() && !is_character_string(key.kind, position) => ((*name).to_owned(), number.into()),
        _ => ((*name).to_owned(), text.into()),
    });
    Ok(stated.collect())
}

pub(super) fn unsupported(key: &RecordKey, reason: Unsupported) -> DnsError { DnsError::Unsupported { key: key.clone(), reason, source: None } }

const fn is_character_string(kind: RecordType, position: usize) -> bool { matches!((kind, position), (RecordType::CAA, 2) | (RecordType::NAPTR, 2..=4)) }
