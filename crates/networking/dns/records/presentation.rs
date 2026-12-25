use core::error::Error;
use core::iter;
use core::net::{Ipv4Addr, Ipv6Addr};
use core::str::FromStr;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hickory_resolver::proto::ProtoError;
use hickory_resolver::proto::rr::rdata::svcb::{Alpn, EchConfigList, IpHint, Mandatory, SvcParamKey, SvcParamValue, Unknown};
use hickory_resolver::proto::rr::rdata::{CNAME, HTTPS, MX, NS, PTR, SRV, SVCB, TXT};
use hickory_resolver::proto::rr::{Label, Name, RData, RecordType};
use hickory_resolver::proto::serialize::binary::{BinDecoder, Restrict};
use itertools::Itertools;

use super::{RecordKey, is_supported};
use crate::errors::DnsError;

// --- [VALUES] --------------------------------------------------------------------------

const LATER_KEYS: [(u16, &str); 2] = [(7, "dohpath"), (8, "ohttp")];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) struct TextForm {
    radix: u32,
    is_bare: bool,
}

impl TextForm {
    pub(crate) const ZONE: Self = Self { radix: 10, is_bare: false };
    #[cfg(feature = "aws")]
    pub(crate) const OCTAL: Self = Self { radix: 8, is_bare: false };
    #[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
    pub(crate) const BARE: Self = Self { radix: 10, is_bare: true };

    // --- [READING]

    fn octets(self, text: &[u8]) -> Result<Vec<Octet>, DnsError> {
        let invalid = || DnsError::protocol("decode DNS record data")(format!("\"{}\" holds an incomplete or unknown escape", text.escape_ascii()));
        let numbered = |digits: [u8; 3]| str::from_utf8(&digits).ok().and_then(|digits| u8::from_str_radix(digits, self.radix).ok());
        text.iter()
            .copied()
            .batching(|bytes| match bytes.next()? {
                b'\\' => Some(match bytes.next() {
                    Some(first @ b'0'..=b'9') => iter::once(first).chain(bytes.take(2)).collect_array().and_then(numbered).map(Octet::Escaped).ok_or_else(invalid),
                    escaped => escaped.map(Octet::Escaped).ok_or_else(invalid),
                }),
                byte => Some(Ok(Octet::Plain(byte))),
            })
            .collect()
    }

    pub(crate) fn parse_name(self, text: &str) -> Result<Name, DnsError> {
        let octets = self.octets(text.as_bytes())?;
        self.read_name(&octets).map_err(|source| DnsError::protocol(format!("read the DNS name {text:?}"))(source))
    }

    fn read_name(self, field: &[Octet]) -> Result<Name, ProtoError> {
        const SEPARATOR: Octet = Octet::Plain(b'.');
        let (labels, is_absolute) = field.strip_suffix(&[SEPARATOR]).map_or((field, false), |labels| (labels, true));
        let mut name = match labels {
            [] if is_absolute => Name::root(),
            labels => labels.split(|octet| *octet == SEPARATOR).try_fold(Name::new(), |name, label| name.append_label(self.read_label(label)?))?,
        };
        name.set_fqdn(is_absolute);
        Ok(name)
    }

    fn read_label(self, octets: &[Octet]) -> Result<Label, ProtoError> {
        let has_plain = |is_sought: fn(u8) -> bool| octets.iter().any(|octet| matches!(octet, Octet::Plain(byte) if is_sought(*byte)));
        let label = bytes(octets);
        match str::from_utf8(&label) {
            _ if !self.is_bare && has_plain(is_reserved) => Err("a character with a meaning in zone files needs an escape".into()),
            Ok(text) if has_plain(|byte| !byte.is_ascii()) => Label::from_utf8(text),
            Ok(_) | Err(_) => Label::from_raw_bytes(&label),
        }
    }

    fn read_binding(self, priority: &[Octet], target: &[Octet], parameters: &[&[Octet]]) -> Result<SVCB, DnsError> {
        let target = self.read_name(target).map_err(DnsError::protocol("read the target of a service binding"))?;
        let parameters = parameters.iter().map(|field| parameter(field)).collect::<Result<Vec<_>, _>>()?;
        Ok(SVCB::new(typed(priority)?, target, parameters))
    }

    // --- [WRITING]

    pub(crate) fn name(self, name: &Name) -> String {
        let character = |&byte: &u8| if is_reserved(byte) || !byte.is_ascii() { self.escaped(byte) } else { char::from(byte).to_string() };
        let labels = name.iter().map(|label| label.iter().map(character).collect::<String>()).join(".");
        if name.is_fqdn() { format!("{labels}.") } else { labels }
    }

    fn quoted(self, bytes: &[u8]) -> String {
        let character = |&byte: &u8| match byte {
            b'"' | b'\\' => format!("\\{}", char::from(byte)),
            b' '..=b'~' => char::from(byte).to_string(),
            _ => self.escaped(byte),
        };
        format!("\"{}\"", bytes.iter().map(character).collect::<String>())
    }

    fn escaped(self, byte: u8) -> String {
        let (number, radix) = (u32::from(byte), self.radix);
        format!("\\{}{}{}", number / radix / radix, number / radix % radix, number % radix)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Octet {
    Plain(u8),
    Escaped(u8),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECODING]

pub(crate) fn parse_value(key: &RecordKey, value: &str, form: TextForm) -> Result<RData, DnsError> {
    match key.kind {
        RecordType::TXT if form.is_bare && !value.starts_with('"') => split_text(value).map(RData::TXT),
        _ => parse_fields(key, &fields(&form.octets(value.as_bytes())?), form),
    }
}

fn parse_fields(key: &RecordKey, fields: &[&[Octet]], form: TextForm) -> Result<RData, DnsError> {
    let name = |field: &[Octet]| form.read_name(field).map_err(DnsError::protocol("read the target of a DNS record"));
    match (key.kind, fields) {
        (RecordType::A, [address]) => typed::<Ipv4Addr>(address).map(RData::from),
        (RecordType::AAAA, [address]) => typed::<Ipv6Addr>(address).map(RData::from),
        (RecordType::CNAME, [target]) => Ok(RData::CNAME(CNAME(name(target)?))),
        (RecordType::NS, [target]) => Ok(RData::NS(NS(name(target)?))),
        (RecordType::PTR, [target]) => Ok(RData::PTR(PTR(name(target)?))),
        (RecordType::MX, [preference, exchange]) => Ok(RData::MX(MX::new(typed(preference)?, name(exchange)?))),
        (RecordType::SRV, [priority, weight, port, target]) => Ok(RData::SRV(SRV::new(typed(priority)?, typed(weight)?, typed(port)?, name(target)?))),
        (RecordType::CAA, [flags, tag, value]) => caa(typed(flags)?, &typed::<String>(tag)?, &string(value)?),
        (RecordType::SVCB, [priority, target, parameters @ ..]) => form.read_binding(priority, target, parameters).map(RData::SVCB),
        (RecordType::HTTPS, [priority, target, parameters @ ..]) => form.read_binding(priority, target, parameters).map(|binding| RData::HTTPS(HTTPS(binding))),
        (RecordType::TXT, [_, ..]) => {
            let strings = fields.iter().map(|field| string(field)).collect::<Result<Vec<_>, _>>()?;
            TXT::try_new(strings.into_iter()).map(RData::TXT).map_err(DnsError::protocol("decode a TXT record"))
        }
        (kind, _) if is_supported(kind) => Err(DnsError::refused(key, "its value has other fields than its type")),
        _ => Err(DnsError::unsupported(key)),
    }
}

fn parameter(field: &[Octet]) -> Result<(SvcParamKey, SvcParamValue), DnsError> {
    let mut parts = field.splitn(2, |octet| *octet == Octet::Plain(b'='));
    let (name, value) = (string(parts.next().unwrap_or_default())?, string(parts.next().unwrap_or_default())?);
    let items = value.split(|byte| *byte == b',');
    let key = service_key(&name)?;
    let parameter = match key {
        SvcParamKey::Mandatory => SvcParamValue::Mandatory(Mandatory(items.map(service_key).collect::<Result<_, _>>()?)),
        SvcParamKey::Alpn => SvcParamValue::Alpn(Alpn(protocols(&value)?)),
        SvcParamKey::Port => SvcParamValue::Port(parsed(&value)?),
        SvcParamKey::Ipv4Hint => SvcParamValue::Ipv4Hint(IpHint(items.map(parsed).collect::<Result<_, _>>()?)),
        SvcParamKey::EchConfigList => SvcParamValue::EchConfigList(EchConfigList(STANDARD.decode(&value).map_err(DnsError::protocol("decode the ECH configurations"))?)),
        SvcParamKey::Ipv6Hint => SvcParamValue::Ipv6Hint(IpHint(items.map(parsed).collect::<Result<_, _>>()?)),
        SvcParamKey::NoDefaultAlpn | SvcParamKey::Key(_) | SvcParamKey::Key65535 | SvcParamKey::Unknown(_) => SvcParamValue::Unknown(Unknown(value)),
    };
    Ok((key, parameter))
}

fn protocols(listed: &[u8]) -> Result<Vec<String>, DnsError> {
    let octets = TextForm::ZONE.octets(listed)?;
    let protocols = octets.split(|octet| *octet == Octet::Plain(b',')).map(|protocol| String::from_utf8(bytes(protocol)));
    protocols.collect::<Result<_, _>>().map_err(DnsError::protocol("read an ALPN identifier as text"))
}

fn service_key(name: &[u8]) -> Result<SvcParamKey, DnsError> {
    let later = LATER_KEYS.iter().find(|(_, later)| later.as_bytes() == name).map(|(number, _)| SvcParamKey::Key(*number));
    later.map_or_else(|| parsed(name), Ok)
}

pub(crate) fn caa(flags: u8, tag: &str, value: &[u8]) -> Result<RData, DnsError> {
    let size = u8::try_from(tag.len()).map_err(DnsError::protocol("encode the CAA tag"))?;
    from_wire(RecordType::CAA, &[[flags, size].as_slice(), tag.as_bytes(), value].concat())
}

pub(super) fn from_wire(kind: RecordType, data: &[u8]) -> Result<RData, DnsError> {
    let length = u16::try_from(data.len()).map_err(DnsError::protocol("represent the length of the DNS record"))?;
    RData::read(&mut BinDecoder::new(data), kind, Restrict::new(length)).map_err(DnsError::protocol("decode the DNS record"))
}

fn split_text(text: &str) -> Result<TXT, DnsError> {
    let strings = text.as_bytes().chunks(usize::from(u8::MAX)).pad_using(1, |_| &[]);
    TXT::try_new(strings).map_err(DnsError::protocol("decode a TXT record"))
}

// --- [FIELDS]

fn fields(octets: &[Octet]) -> Vec<&[Octet]> {
    let mut is_quoted = false;
    let is_separator = |octet: &Octet| {
        is_quoted ^= *octet == Octet::Plain(b'"');
        !is_quoted && matches!(octet, Octet::Plain(byte) if byte.is_ascii_whitespace())
    };
    octets.split(is_separator).filter(|field| !field.is_empty()).collect()
}

fn string(field: &[Octet]) -> Result<Vec<u8>, DnsError> {
    let text = match field {
        [Octet::Plain(b'"'), text @ .., Octet::Plain(b'"')] => text,
        _ => field,
    };
    let is_whole = !text.contains(&Octet::Plain(b'"'));
    is_whole.then(|| bytes(text)).ok_or_else(|| DnsError::protocol("decode a character string")("it holds a quotation mark without an escape"))
}

fn typed<T: FromStr<Err: Into<Box<dyn Error + Send + Sync>>>>(field: &[Octet]) -> Result<T, DnsError> { parsed(&string(field)?) }

fn parsed<T: FromStr<Err: Into<Box<dyn Error + Send + Sync>>>>(text: &[u8]) -> Result<T, DnsError> {
    let text = str::from_utf8(text).map_err(DnsError::protocol("read a field of the DNS record as text"))?;
    text.parse().map_err(DnsError::protocol("decode a field of the DNS record"))
}

fn bytes(octets: &[Octet]) -> Vec<u8> {
    let byte = |octet: &Octet| match octet {
        Octet::Plain(byte) | Octet::Escaped(byte) => *byte,
    };
    octets.iter().map(byte).collect()
}

const fn is_reserved(byte: u8) -> bool { matches!(byte, 0..=b' ' | b'"' | b'$' | b'(' | b')' | b'.' | b';' | b'@' | b'\\' | 0x7F) }

// --- [ENCODING]

pub(crate) fn presentation(value: &RData, form: TextForm) -> String {
    match value {
        RData::TXT(text)
            if form.is_bare
                && let Some(plain) = joined_text(text) =>
            plain,
        RData::TXT(text) => text.txt_data.iter().map(|part| form.quoted(part)).join(" "),
        RData::CAA(value) => format!("{} {} {}", value.flags(), value.tag, form.quoted(&value.value)),
        RData::CNAME(CNAME(target)) | RData::NS(NS(target)) | RData::PTR(PTR(target)) => form.name(target),
        RData::MX(mail) => format!("{} {}", mail.preference, form.name(&mail.exchange)),
        RData::SRV(service) => format!("{} {} {} {}", service.priority, service.weight, service.port, form.name(&service.target)),
        RData::SVCB(binding) | RData::HTTPS(HTTPS(binding)) => [binding.svc_priority.to_string(), form.name(&binding.target_name)].into_iter().chain(parameters(binding, form)).join(" "),
        _ => value.to_string(),
    }
}

pub(crate) fn parameters(binding: &SVCB, form: TextForm) -> impl Iterator<Item = String> {
    binding.svc_params.iter().map(move |(key, value)| {
        let octets = match value {
            SvcParamValue::Unknown(Unknown(octets)) => octets.clone(),
            SvcParamValue::Mandatory(Mandatory(keys)) => keys.iter().copied().map(key_name).join(",").into_bytes(),
            SvcParamValue::Alpn(Alpn(protocols)) => protocols.iter().map(|protocol| protocol.replace('\\', r"\\").replace(',', r"\,")).join(",").into_bytes(),
            value => value.to_string().trim_matches([',', '"']).as_bytes().to_vec(),
        };
        match octets.as_slice() {
            [] => key_name(*key),
            octets if octets.iter().all(u8::is_ascii_alphanumeric) => format!("{}={}", key_name(*key), octets.escape_ascii()),
            octets => format!("{}={}", key_name(*key), form.quoted(octets)),
        }
    })
}

fn key_name(key: SvcParamKey) -> String {
    match LATER_KEYS.iter().find(|(number, _)| *number == u16::from(key)) {
        Some((_, name)) => (*name).to_owned(),
        None if let SvcParamKey::Unknown(number) = key => format!("key{number}"),
        None => key.to_string(),
    }
}

fn joined_text(text: &TXT) -> Option<String> {
    let is_read_back = |joined: &String| !joined.starts_with('"') && split_text(joined).is_ok_and(|read| read == *text);
    String::from_utf8(text.txt_data.concat()).ok().filter(is_read_back)
}
