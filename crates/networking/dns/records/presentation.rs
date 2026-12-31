use core::{error::Error, iter, net::IpAddr, str::FromStr};

use base64::{Engine, engine::general_purpose::STANDARD};
use hickory_resolver::proto::ProtoError;
use hickory_resolver::proto::rr::rdata::HTTPS;
use hickory_resolver::proto::rr::rdata::svcb::{Alpn, EchConfigList, IpHint, Mandatory, SvcParamKey, SvcParamValue, Unknown};
use hickory_resolver::proto::rr::{Label, Name, RData, RecordType};
use hickory_resolver::proto::serialize::binary::{BinDecodable, BinDecoder, BinEncodable, Restrict};
use itertools::Itertools;
use serde_json::{Map, Value};

use super::{RecordKey, RecordSet};
use crate::capabilities::Unsupported;
use crate::errors::DnsError;

// --- [VALUES] --------------------------------------------------------------------------

const ADDITIONAL_PARAMETERS: [(SvcParamKey, &str); 2] = [(SvcParamKey::Unknown(7), "dohpath"), (SvcParamKey::Unknown(8), "ohttp")];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FIELDS]

#[derive(Debug, Clone, Copy)]
enum Field {
    Address,
    Digest,
    Name,
    Number,
    Octet,
    Parameters,
    Property,
    Strings,
    Tag,
    Text,
}

impl Field {
    const fn of(kind: RecordType) -> &'static [Self] {
        match kind {
            RecordType::A | RecordType::AAAA => &[Self::Address],
            RecordType::CAA => &[Self::Octet, Self::Tag, Self::Property],
            RecordType::CNAME | RecordType::NS | RecordType::PTR => &[Self::Name],
            RecordType::DS => &[Self::Number, Self::Octet, Self::Octet, Self::Digest],
            RecordType::HTTPS | RecordType::SVCB => &[Self::Number, Self::Name, Self::Parameters],
            RecordType::MX => &[Self::Number, Self::Name],
            RecordType::NAPTR => &[Self::Number, Self::Number, Self::Text, Self::Text, Self::Text, Self::Name],
            RecordType::SRV => &[Self::Number, Self::Number, Self::Number, Self::Name],
            RecordType::SSHFP => &[Self::Octet, Self::Octet, Self::Digest],
            RecordType::TLSA => &[Self::Octet, Self::Octet, Self::Octet, Self::Digest],
            RecordType::TXT => &[Self::Strings],
            _ => &[],
        }
    }
}

enum Part {
    Number(u16),
    Text(Vec<u8>),
    Token(String),
}

// --- [FORMATS]

#[derive(Debug, Clone, Copy)]
pub(crate) struct PresentationFormat {
    radix: u32,
}

impl PresentationFormat {
    pub(crate) const ZONE: Self = Self { radix: 10 };
    pub(crate) const OCTAL: Self = Self { radix: 8 };

    // --- [READING]

    pub(crate) fn parse(self, key: &RecordKey, value: &str) -> Result<RData, DnsError> {
        let texts = record_fields(value);
        let divided = Field::of(key.kind).split_last().and_then(|(last, first)| Some((last, first, texts.split_at_checked(first.len())?)));
        let (last, first, (single, rest)) = divided.ok_or_else(|| misshapen(key))?;
        let octets = iter::zip(first, single.chunks(1)).chain([(last, rest)]).map(|(field, texts)| self.octets(key, *field, texts));
        from_wire(key.kind, &octets.collect::<Result<Vec<_>, _>>()?.concat())
    }

    fn octets(self, key: &RecordKey, field: Field, texts: &[&str]) -> Result<Vec<u8>, DnsError> {
        let wire = |value: &dyn BinEncodable| value.to_bytes().map_err(DnsError::protocol(format_args!("encode {key}")));
        match (field, texts) {
            (Field::Address, [text]) => wire(&RData::from(parse_field::<IpAddr>(text)?)),
            (Field::Digest, [_, ..]) => hex::decode(texts.concat()).map_err(|error| DnsError::protocol(format_args!("read {}", texts.concat()))(error.to_string())),
            (Field::Name, [text]) => wire(&self.absolute(text)?),
            (Field::Number, [text]) => wire(&parse_field::<u16>(text)?),
            (Field::Octet, [text]) => Ok(vec![parse_field(text)?]),
            (Field::Parameters, texts) => {
                let parameters = texts.iter().map(|text| self.parameter(text)).collect::<Result<Vec<_>, _>>()?;
                let parameters = parameters.into_iter().sorted_by_key(|(name, _)| *name).map(|(name, value)| Ok([wire(&name)?, wire(&value)?].concat()));
                parameters.collect::<Result<Vec<_>, _>>().map(|parameters| parameters.concat())
            }
            (Field::Property, [text]) => self.string(text),
            (Field::Strings, [_, ..]) => texts.iter().map(|text| counted(&self.string(text)?)).collect::<Result<Vec<_>, _>>().map(|strings| strings.concat()),
            (Field::Tag, [text]) => counted(&self.string(text)?.to_ascii_lowercase()),
            (Field::Text, [text]) => counted(&self.string(text)?),
            (Field::Address | Field::Digest | Field::Name | Field::Number | Field::Octet | Field::Property | Field::Strings | Field::Tag | Field::Text, _) => Err(misshapen(key)),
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
        let name = labels.iter().try_fold(Name::new(), |name, label| name.append_label(read(label)?)).and_then(|relative| relative.append_domain(origin));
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
            SvcParamKey::Mandatory => SvcParamValue::Mandatory(Mandatory(text?.split(',').map(parse_parameter_key).process_results(|keys| keys.sorted().collect())?)),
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

    pub(crate) fn write(self, value: &RData) -> String { self.text(value).unwrap_or_else(|_| value.to_string()) }

    pub(crate) fn text(self, value: &RData) -> Result<String, ProtoError> {
        let text = |part| match part {
            Part::Number(number) => number.to_string(),
            Part::Text(octets) => self.quoted(&octets),
            Part::Token(text) => text,
        };
        let parts = self.parts(value)?;
        Ok(if parts.is_empty() { value.to_string() } else { parts.into_iter().map(text).filter(|text| !text.is_empty()).join(" ") })
    }

    fn parts(self, value: &RData) -> Result<Vec<Part>, ProtoError> {
        let octets = value.to_bytes()?;
        let mut left = BinDecoder::new(&octets);
        let read = |field: &Field| {
            Ok(match (field, value) {
                (Field::Number, _) => Part::Number(left.read_u16()?.unverified()),
                (Field::Octet, _) => Part::Number(left.read_u8()?.unverified().into()),
                (Field::Name, _) => Part::Token(self.name(&Name::read(&mut left)?)),
                (Field::Tag, _) => Part::Token(String::from_utf8_lossy(left.read_character_data()?.unverified()).into_owned()),
                (Field::Text, _) => Part::Text(left.read_character_data()?.unverified().to_vec()),
                (Field::Property, _) => Part::Text(left.read_vec(left.len())?.unverified()),
                (Field::Digest, _) => Part::Token(hex::encode_upper(left.read_vec(left.len())?.unverified())),
                (Field::Strings, RData::TXT(text)) => Part::Token(text.txt_data.iter().map(|string| self.quoted(string)).join(" ")),
                (Field::Parameters, RData::SVCB(binding) | RData::HTTPS(HTTPS(binding))) =>
                    Part::Token(binding.svc_params.iter().map(|(key, parameter)| self.write_parameter(*key, parameter)).join(" ")),
                (Field::Address | Field::Strings | Field::Parameters, _) => Part::Token(value.to_string()),
            })
        };
        Field::of(value.record_type()).iter().map(read).collect()
    }

    pub(crate) fn name(self, name: &Name) -> String {
        let character = |&byte: &u8| if is_reserved(byte) || !byte.is_ascii() { self.escaped(byte) } else { char::from(byte).to_string() };
        format!("{}.", name.iter().map(|label| label.iter().map(character).collect::<String>()).join("."))
    }

    fn quoted(self, bytes: &[u8]) -> String {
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

// --- [FIELDS_OF_PROVIDERS]

pub(crate) fn decode(key: &RecordKey, names: &[&str], stated: &Value) -> Result<RData, DnsError> {
    let quoted = |octets: &[u8]| PresentationFormat::ZONE.quoted(octets);
    let text = |(name, field): (&&str, &Field)| match (field, stated.get(*name)) {
        (Field::Property | Field::Text, Some(Value::String(text))) => Ok(quoted(text.as_bytes())),
        (Field::Strings, Some(Value::String(text))) if !text.starts_with('"') => Ok(text.as_bytes().chunks(u8::MAX.into()).pad_using(1, |_| &[]).map(quoted).join(" ")),
        (Field::Strings, Some(Value::Array(parts))) if let Some(parts) = parts.iter().map(Value::as_str).collect::<Option<Vec<_>>>() =>
            Ok(parts.into_iter().map(|part| quoted(part.as_bytes())).join(" ")),
        (_, Some(Value::String(text))) => Ok(text.clone()),
        (_, Some(Value::Number(number))) => Ok(number.to_string()),
        (Field::Parameters, _) => Ok(String::new()),
        _ => Err(DnsError::refused(key, "the provider does not state each part of its value")),
    };
    PresentationFormat::ZONE.parse(key, &iter::zip(names, Field::of(key.kind)).map(text).collect::<Result<Vec<_>, _>>()?.join(" "))
}

pub(crate) fn encode(set: &RecordSet, names: &[&str]) -> Result<Vec<Map<String, Value>>, DnsError> {
    let encoded = |value| {
        let parts = PresentationFormat::ZONE.parts(value).map_err(DnsError::protocol(format_args!("encode {}", set.key())))?;
        let stated = iter::zip(names, parts).map(|(name, part)| {
            let stated = match part {
                Part::Number(number) => Value::from(number),
                Part::Text(octets) => String::from_utf8(octets).map(Value::from).map_err(|_| DnsError::unsupported(set.key())(Unsupported::Value("the provider takes its text in UTF-8 alone")))?,
                Part::Token(text) => Value::from(text),
            };
            Ok(((*name).to_owned(), stated))
        });
        stated.collect()
    };
    set.values().iter().map(encoded).collect()
}

// --- [WIRE_FORMAT]

fn from_wire(kind: RecordType, data: &[u8]) -> Result<RData, DnsError> {
    let length = u16::try_from(data.len()).map_err(DnsError::protocol("represent the length of the DNS record"))?;
    RData::read(&mut BinDecoder::new(data), kind, Restrict::new(length)).map_err(DnsError::protocol("decode the DNS record"))
}

fn counted(octets: &[u8]) -> Result<Vec<u8>, DnsError> {
    let length = u8::try_from(octets.len()).map_err(DnsError::protocol("represent the length of a character string"))?;
    Ok([[length].as_slice(), octets].concat())
}

// --- [PRESENTATION]

fn misshapen(key: &RecordKey) -> DnsError { DnsError::refused(key, "its value has other fields than its type, or the type is not supported") }

fn parse_field<T: FromStr<Err: Into<Box<dyn Error + Send + Sync>>>>(field: &str) -> Result<T, DnsError> { field.parse().map_err(DnsError::protocol(format_args!("read {field:?} in a DNS record"))) }

const fn is_reserved(byte: u8) -> bool { matches!(byte, 0..=b' ' | b'"' | b'$' | b'(' | b')' | b'.' | b';' | b'@' | b'\\' | 0x7F) }

fn parse_parameter_key(name: &str) -> Result<SvcParamKey, DnsError> { ADDITIONAL_PARAMETERS.iter().find(|(_, later)| *later == name).map_or_else(|| parse_field(name), |(key, _)| Ok(*key)) }

fn parameter_key_name(key: SvcParamKey) -> String {
    let later = ADDITIONAL_PARAMETERS.iter().find(|(additional, _)| *additional == key).map(|(_, name)| (*name).to_owned());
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
