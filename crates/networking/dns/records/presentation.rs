use core::{error::Error, iter, str::FromStr};

use base64::{Engine, engine::general_purpose::STANDARD};
use hickory_resolver::proto::ProtoError;
use hickory_resolver::proto::rr::rdata::svcb::{Alpn, EchConfigList, IpHint, Mandatory, SvcParamKey, SvcParamValue, Unknown};
use hickory_resolver::proto::rr::rdata::{CNAME, HTTPS, MX, NS, PTR, SRV, SVCB, TXT};
use hickory_resolver::proto::rr::{Label, Name, RData, RecordType};
use hickory_resolver::proto::serialize::binary::{BinDecoder, Restrict};
use itertools::Itertools;
#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
use serde_json::{Map, Value};

use super::RecordKey;
use crate::errors::DnsError;

// --- [VALUES] --------------------------------------------------------------------------

const ADDITIONAL_PARAMETERS: [(SvcParamKey, &str); 2] = [(SvcParamKey::Unknown(7), "dohpath"), (SvcParamKey::Unknown(8), "ohttp")];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) struct PresentationFormat {
    radix: u32,
}

impl PresentationFormat {
    pub(crate) const ZONE: Self = Self { radix: 10 };
    #[cfg(feature = "aws")]
    pub(crate) const OCTAL: Self = Self { radix: 8 };

    // --- [READING]

    pub(crate) fn parse(self, key: &RecordKey, value: &str) -> Result<RData, DnsError> {
        let name = |field: &str| self.absolute(field);
        match (key.kind, record_fields(value).as_slice()) {
            (RecordType::A, [address]) => parse_field(address).map(RData::A),
            (RecordType::AAAA, [address]) => parse_field(address).map(RData::AAAA),
            (RecordType::CNAME, [target]) => Ok(RData::CNAME(CNAME(name(target)?))),
            (RecordType::NS, [target]) => Ok(RData::NS(NS(name(target)?))),
            (RecordType::PTR, [target]) => Ok(RData::PTR(PTR(name(target)?))),
            (RecordType::MX, [preference, exchange]) => Ok(RData::MX(MX::new(parse_field(preference)?, name(exchange)?))),
            (RecordType::SRV, [priority, weight, port, target]) => Ok(RData::SRV(SRV::new(parse_field(priority)?, parse_field(weight)?, parse_field(port)?, name(target)?))),
            (RecordType::CAA, [flags, tag, value]) => {
                let tag = self.string(tag)?;
                let size = u8::try_from(tag.len()).map_err(DnsError::protocol("encode the CAA tag"))?;
                from_wire(RecordType::CAA, &[[parse_field(flags)?, size].as_slice(), &tag, &self.string(value)?].concat())
            }
            (RecordType::HTTPS | RecordType::SVCB, [priority, target, parameters @ ..]) => {
                let parameters = parameters.iter().map(|field| self.parameter(field)).collect::<Result<_, _>>()?;
                let binding = SVCB::new(parse_field(priority)?, name(target)?, parameters);
                Ok(if key.kind == RecordType::HTTPS { RData::HTTPS(HTTPS(binding)) } else { RData::SVCB(binding) })
            }
            (RecordType::TXT, strings @ [_, ..]) => {
                let strings = strings.iter().map(|field| self.string(field)).collect::<Result<Vec<_>, _>>()?;
                TXT::try_new(strings.into_iter()).map(RData::TXT).map_err(DnsError::protocol("read a TXT record"))
            }
            _ => Err(DnsError::refused(key, "its value has other fields than its type, or the type is not supported")),
        }
    }

    pub(crate) fn absolute(self, text: &str) -> Result<Name, DnsError> {
        let has_reserved = text.contains(unescaped_match(|character| !matches!(character, '.' | '\\') && u8::try_from(character).is_ok_and(is_reserved)));
        (!has_reserved).ok_or_else(|| DnsError::refused(text, "a character with a meaning in zone files needs an escape in a DNS name"))?;
        self.parse_name(text, &Name::root())
    }

    pub(crate) fn parse_name(self, text: &str, origin: &Name) -> Result<Name, DnsError> {
        let labels = text.split(unescaped_match(|character| character == '.')).collect::<Vec<_>>();
        let (labels, origin) = match labels.as_slice() {
            ["", ""] => (&[][..], &Name::root()),
            [labels @ .., ""] if !labels.is_empty() => (labels, &Name::root()),
            labels => (labels, origin),
        };
        let read = |label: &str| {
            let octets = self.unescaped(label)?;
            if label.is_ascii() { Label::from_raw_bytes(&octets) } else { Label::from_utf8(&String::from_utf8_lossy(&octets)) }
        };
        let name = labels.iter().try_fold(Name::new(), |held, label| held.append_label(read(label)?)).and_then(|relative| relative.append_domain(origin));
        name.map(|absolute| absolute.to_lowercase()).map_err(DnsError::protocol(format_args!("read the DNS name {text:?}")))
    }

    fn string(self, field: &str) -> Result<Vec<u8>, DnsError> {
        let text = field.strip_circumfix('"', '"').unwrap_or(field);
        (!text.contains(unescaped_match(|character| character == '"'))).ok_or_else(|| DnsError::protocol(format_args!("read {field}"))("a quotation mark in it has no escape"))?;
        self.unescaped(text).map_err(DnsError::protocol("read a character string"))
    }

    fn parameter(self, field: &str) -> Result<(SvcParamKey, SvcParamValue), DnsError> {
        let (name, value) = field.split_once('=').unwrap_or((field, ""));
        let (key, octets) = (parse_parameter_key(name)?, self.string(value)?);
        let text = str::from_utf8(&octets).map_err(DnsError::protocol("read a service parameter as text"));
        let parameter = match key {
            SvcParamKey::Key(_) | SvcParamKey::Key65535 | SvcParamKey::NoDefaultAlpn | SvcParamKey::Unknown(_) => SvcParamValue::Unknown(Unknown(octets)),
            _ if octets.is_empty() => return Err(DnsError::refused(field, "the service parameter needs a value")),
            SvcParamKey::Mandatory => SvcParamValue::Mandatory(Mandatory(text?.split(',').map(parse_parameter_key).collect::<Result<_, _>>()?)),
            SvcParamKey::Alpn => SvcParamValue::Alpn(Alpn(self.alpn_identifiers(text?)?)),
            SvcParamKey::Port => SvcParamValue::Port(parse_field(text?)?),
            SvcParamKey::Ipv4Hint => SvcParamValue::Ipv4Hint(IpHint(text?.split(',').map(parse_field).collect::<Result<_, _>>()?)),
            SvcParamKey::Ipv6Hint => SvcParamValue::Ipv6Hint(IpHint(text?.split(',').map(parse_field).collect::<Result<_, _>>()?)),
            SvcParamKey::EchConfigList => SvcParamValue::EchConfigList(EchConfigList(STANDARD.decode(&octets).map_err(DnsError::protocol("read the ECH configurations"))?)),
        };
        Ok((key, parameter))
    }

    fn alpn_identifiers(self, text: &str) -> Result<Vec<String>, DnsError> {
        let read = |identifier| match self.unescaped(identifier).map(String::from_utf8) {
            Ok(Ok(read)) if !read.is_empty() => Ok(read),
            _ => Err(DnsError::refused(text, "an ALPN identifier in it is empty or no text")),
        };
        text.split(unescaped_match(|character| character == ',')).map(read).collect()
    }

    fn unescaped(self, text: &str) -> Result<Vec<u8>, ProtoError> {
        let numbered = |digits: [u8; 3]| u8::from_str_radix(str::from_utf8(&digits).ok()?, self.radix).ok();
        let octets = text.bytes().batching(|bytes| match bytes.next()? {
            b'\\' => Some(match bytes.next() {
                Some(first @ b'0'..=b'9') => iter::once(first).chain(bytes.take(2)).collect_array().and_then(numbered),
                escaped => escaped,
            }),
            plain => Some(Some(plain)),
        });
        octets.collect::<Option<_>>().ok_or_else(|| format!("{text:?} holds an incomplete or unknown escape").into())
    }

    // --- [WRITING]

    pub(crate) fn write(self, value: &RData) -> String {
        match value {
            RData::TXT(text) => text.txt_data.iter().map(|part| self.quoted(part)).join(" "),
            RData::CAA(issuer) => format!("{} {} {}", issuer.flags(), issuer.tag, self.quoted(&issuer.value)),
            RData::CNAME(CNAME(target)) | RData::NS(NS(target)) | RData::PTR(PTR(target)) => self.name(target),
            RData::MX(mail) => format!("{} {}", mail.preference, self.name(&mail.exchange)),
            RData::SRV(service) => format!("{} {} {} {}", service.priority, service.weight, service.port, self.name(&service.target)),
            RData::SVCB(binding) | RData::HTTPS(HTTPS(binding)) => {
                let parameters = binding.svc_params.iter().map(|(key, parameter)| self.write_parameter(*key, parameter));
                [binding.svc_priority.to_string(), self.name(&binding.target_name)].into_iter().chain(parameters).join(" ")
            }
            _ => value.to_string(),
        }
    }

    pub(crate) fn name(self, name: &Name) -> String {
        let character = |&byte: &u8| if is_reserved(byte) || !byte.is_ascii() { self.escaped(byte) } else { char::from(byte).to_string() };
        format!("{}.", name.iter().map(|label| label.iter().map(character).collect::<String>()).join("."))
    }

    pub(crate) fn quoted(self, bytes: &[u8]) -> String {
        let character = |&byte: &u8| match byte {
            b'"' | b'\\' => format!("\\{}", char::from(byte)),
            b' '..=b'~' => char::from(byte).to_string(),
            _ => self.escaped(byte),
        };
        format!("\"{}\"", bytes.iter().map(character).collect::<String>())
    }

    fn write_parameter(self, key: SvcParamKey, value: &SvcParamValue) -> String {
        let octets = match value {
            SvcParamValue::Unknown(Unknown(octets)) => octets.clone(),
            SvcParamValue::Mandatory(Mandatory(keys)) => keys.iter().copied().map(parameter_key_name).join(",").into_bytes(),
            SvcParamValue::Alpn(Alpn(identifiers)) => identifiers.iter().map(|identifier| identifier.replace('\\', r"\\").replace(',', r"\,")).join(",").into_bytes(),
            other => other.to_string().trim_matches([',', '"']).as_bytes().to_vec(),
        };
        match octets.as_slice() {
            [] => parameter_key_name(key),
            plain if plain.iter().all(u8::is_ascii_alphanumeric) => format!("{}={}", parameter_key_name(key), plain.escape_ascii()),
            quoted => format!("{}={}", parameter_key_name(key), self.quoted(quoted)),
        }
    }

    fn escaped(self, byte: u8) -> String { if self.radix == 8 { format!("\\{byte:03o}") } else { format!("\\{byte:03}") } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn from_wire(kind: RecordType, data: &[u8]) -> Result<RData, DnsError> {
    let length = u16::try_from(data.len()).map_err(DnsError::protocol("represent the length of the DNS record"))?;
    RData::read(&mut BinDecoder::new(data), kind, Restrict::new(length)).map_err(DnsError::protocol("decode the DNS record"))
}

fn parse_field<T: FromStr<Err: Into<Box<dyn Error + Send + Sync>>>>(field: &str) -> Result<T, DnsError> { field.parse().map_err(DnsError::protocol(format_args!("read {field:?} in a DNS record"))) }

const fn is_reserved(byte: u8) -> bool { matches!(byte, 0..=b' ' | b'"' | b'$' | b'(' | b')' | b'.' | b';' | b'@' | b'\\' | 0x7F) }

fn parse_parameter_key(name: &str) -> Result<SvcParamKey, DnsError> { ADDITIONAL_PARAMETERS.iter().find(|(_, later)| *later == name).map_or_else(|| parse_field(name), |(key, _)| Ok(*key)) }

fn parameter_key_name(key: SvcParamKey) -> String {
    let later = ADDITIONAL_PARAMETERS.iter().find(|(held, _)| *held == key).map(|(_, name)| (*name).to_owned());
    later.unwrap_or_else(|| if let SvcParamKey::Unknown(number) = key { format!("key{number}") } else { key.to_string() })
}

fn record_fields(value: &str) -> Vec<&str> {
    let (mut is_quoted, mut quotes, mut parts) = (false, unescaped_match(|character| character == '"'), unescaped_match(|character| character.is_ascii_whitespace()));
    let separates = |character| {
        is_quoted ^= quotes(character);
        parts(character) && !is_quoted
    };
    value.split(separates).filter(|field| !field.is_empty()).collect()
}

fn unescaped_match(is_sought: impl Fn(char) -> bool) -> impl FnMut(char) -> bool {
    let mut is_escaped = false;
    move |character| {
        let stands_alone = !is_escaped;
        is_escaped = stands_alone && character == '\\';
        stands_alone && is_sought(character)
    }
}

#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
pub(crate) fn decode(key: &RecordKey, names: &[&str], fields: &Value) -> Result<RData, DnsError> {
    let stated = |name: &&str| match fields.get(*name) {
        Some(Value::String(text)) if key.kind == RecordType::CAA && Some(name) == names.last() || key.kind == RecordType::TXT && !text.starts_with('"') =>
            Ok(text.as_bytes().chunks(u8::MAX.into()).pad_using(1, |_| &[]).map(|part| PresentationFormat::ZONE.quoted(part)).join(" ")),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(Value::Number(number)) => Ok(number.to_string()),
        Some(Value::Array(parts)) if let Some(parts) = parts.iter().map(Value::as_str).collect::<Option<Vec<_>>>() =>
            Ok(parts.into_iter().map(|part| PresentationFormat::ZONE.quoted(part.as_bytes())).join(" ")),
        _ if [RecordType::HTTPS, RecordType::SVCB].contains(&key.kind) => Ok(String::new()),
        _ => Err(DnsError::refused(key, "the provider does not state each part of its value")),
    };
    PresentationFormat::ZONE.parse(key, &names.iter().map(stated).collect::<Result<Vec<_>, _>>()?.join(" "))
}

#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
pub(crate) fn encode(value: &RData, names: &[&str]) -> Result<Map<String, Value>, DnsError> {
    let written = match value {
        RData::CAA(issuer) => format!("{} {} {}", issuer.flags(), issuer.tag, str::from_utf8(&issuer.value).map_err(DnsError::protocol("write the value of a CAA record as text"))?),
        other => PresentationFormat::ZONE.write(other),
    };
    let texts = written.splitn(names.len(), ' ').chain(iter::repeat(""));
    let stated = iter::zip(names, texts).map(|(name, text)| match text.parse::<u16>() {
        Ok(number) if Some(name) != names.last() => ((*name).to_owned(), number.into()),
        _ => ((*name).to_owned(), text.into()),
    });
    Ok(stated.collect())
}
