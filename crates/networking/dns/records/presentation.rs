use core::error::Error;
use core::iter;
use core::net::{Ipv4Addr, Ipv6Addr};
use core::str::FromStr;

use hickory_resolver::proto::rr::rdata::svcb::{Alpn, Mandatory, SvcParamKey, SvcParamValue, Unknown};
use hickory_resolver::proto::rr::rdata::{CNAME, HTTPS, MX, NS, PTR, SRV, SVCB, TXT};
use hickory_resolver::proto::rr::{Label, Name, RData, RecordType};
use hickory_resolver::proto::serialize::binary::{BinDecoder, BinEncodable, Restrict};
use itertools::Itertools;

use super::{RecordKey, absolute_data, is_supported};
use crate::errors::DnsError;

// --- [VALUES] --------------------------------------------------------------------------

const LATER_KEYS: [(u16, &str); 2] = [(7, "dohpath"), (8, "ohttp")];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum TextForm {
    Zone,
    #[cfg(feature = "aws")]
    Octal,
    #[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
    Bare,
}

impl TextForm {
    const fn radix(self) -> u32 {
        match self {
            Self::Zone => 10,
            #[cfg(feature = "aws")]
            Self::Octal => 8,
            #[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
            Self::Bare => 10,
        }
    }

    fn octets(self, text: &str) -> Result<Vec<Octet>, DnsError> {
        let invalid = || DnsError::protocol("decode DNS record data")(format!("{text:?} holds an incomplete or unknown escape"));
        let numbered = |digits: [u8; 3]| str::from_utf8(&digits).ok().and_then(|digits| u8::from_str_radix(digits, self.radix()).ok());
        text.bytes()
            .batching(|bytes| match bytes.next()? {
                b'\\' => Some(match bytes.next() {
                    Some(first @ b'0'..=b'9') => iter::once(first).chain(bytes.take(2)).collect_array().and_then(numbered).map(Octet::Escaped).ok_or_else(invalid),
                    escaped => escaped.map(Octet::Escaped).ok_or_else(invalid),
                }),
                byte => Some(Ok(Octet::Plain(byte))),
            })
            .collect()
    }

    fn escaped(self, byte: u8) -> String {
        let (number, radix) = (u32::from(byte), self.radix());
        format!("\\{}{}{}", number / radix / radix, number / radix % radix, number % radix)
    }

    fn quoted(self, bytes: &[u8]) -> String {
        let character = |&byte: &u8| match byte {
            b'"' | b'\\' => format!("\\{}", char::from(byte)),
            b' '..=b'~' => char::from(byte).to_string(),
            _ => self.escaped(byte),
        };
        format!("\"{}\"", bytes.iter().map(character).collect::<String>())
    }

    pub(crate) fn name(self, name: &Name) -> String {
        let character = |&byte: &u8| match (self, byte) {
            (_, b'!'..=b'~') if !is_reserved(byte) => char::from(byte).to_string(),
            #[cfg(feature = "aws")]
            (Self::Octal, _) => self.escaped(byte),
            (_, b'!'..=b'~') => format!("\\{}", char::from(byte)),
            _ => self.escaped(byte),
        };
        let labels = name.iter().map(|label| label.iter().map(character).collect::<String>()).join(".");
        if name.is_fqdn() { format!("{labels}.") } else { labels }
    }

    pub(crate) fn parse_name(self, text: &str) -> Result<Name, DnsError> { self.octets(text).and_then(|octets| self.read_name(&octets)).map_err(DnsError::protocol(format!("read the DNS name {text:?}"))) }

    fn read_name(self, field: &[Octet]) -> Result<Name, DnsError> {
        const SEPARATOR: Octet = Octet::Plain(b'.');
        let (labels, is_absolute) = field.strip_suffix(&[SEPARATOR]).map_or((field, false), |labels| (labels, true));
        let labels = match labels {
            [] if is_absolute => Ok(Vec::new()),
            [Octet::Plain(b'@')] => Err(DnsError::refused("@", "it stands for an origin that the name does not state")),
            labels => labels.split(|octet| *octet == SEPARATOR).map(|label| self.label(label)).collect::<Result<Vec<_>, _>>(),
        }?;
        let mut name = Name::from_labels(labels).map_err(DnsError::protocol("read a DNS name"))?;
        name.set_fqdn(is_absolute);
        Ok(name)
    }

    fn label(self, octets: &[Octet]) -> Result<Label, DnsError> {
        let is_open = octets.iter().any(|octet| matches!(octet, Octet::Plain(byte) if self.reserves(*byte)));
        (!is_open).ok_or_else(|| DnsError::protocol("read a DNS name")("a character with a meaning in zone files needs an escape"))?;
        let bytes = octets.iter().copied().map(Octet::byte).collect::<Vec<_>>();
        let label = match str::from_utf8(&bytes) {
            Ok(text) if octets.iter().any(|octet| matches!(octet, Octet::Plain(128..))) => Label::from_utf8(text),
            _ => Label::from_raw_bytes(&bytes),
        };
        label.map_err(DnsError::protocol("read a label of a DNS name"))
    }

    const fn reserves(self, byte: u8) -> bool {
        match self {
            #[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
            Self::Bare => false,
            _ => is_reserved(byte),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Octet {
    Plain(u8),
    Escaped(u8),
}

impl Octet {
    const fn byte(self) -> u8 {
        match self {
            Self::Plain(byte) | Self::Escaped(byte) => byte,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECODING]

pub(crate) fn parse_value(key: &RecordKey, value: &str, form: TextForm) -> Result<RData, DnsError> {
    match form {
        #[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
        TextForm::Bare if key.kind == RecordType::TXT && !value.starts_with('"') => split_text(value).map(RData::TXT),
        form => parse_fields(key, &fields(&form.octets(value)?), form),
    }
}

fn parse_fields(key: &RecordKey, fields: &[&[Octet]], form: TextForm) -> Result<RData, DnsError> {
    match (key.kind, fields) {
        (RecordType::A, [address]) => typed::<Ipv4Addr>(address).map(RData::from),
        (RecordType::AAAA, [address]) => typed::<Ipv6Addr>(address).map(RData::from),
        (RecordType::CNAME, [target]) => form.read_name(target).map(|target| RData::CNAME(CNAME(target))),
        (RecordType::NS, [target]) => form.read_name(target).map(|target| RData::NS(NS(target))),
        (RecordType::PTR, [target]) => form.read_name(target).map(|target| RData::PTR(PTR(target))),
        (RecordType::MX, [preference, exchange]) => Ok(RData::MX(MX::new(typed(preference)?, form.read_name(exchange)?))),
        (RecordType::SRV, [priority, weight, port, target]) => Ok(RData::SRV(SRV::new(typed(priority)?, typed(weight)?, typed(port)?, form.read_name(target)?))),
        (RecordType::CAA, [flags, tag, value]) => caa(typed(flags)?, &typed::<String>(tag)?, &string(value)?),
        (RecordType::TXT, [_, ..]) => {
            let strings = fields.iter().map(|field| string(field)).collect::<Result<Vec<_>, _>>()?;
            TXT::try_new(strings.into_iter()).map(RData::TXT).map_err(DnsError::protocol("decode a TXT record"))
        }
        (kind @ (RecordType::HTTPS | RecordType::SVCB), [priority, target, parameters @ ..]) => {
            let target = form.read_name(target)?.to_bytes().map_err(DnsError::protocol("encode the target of a service record"))?;
            let parameters = parameters.iter().map(|field| parameter(field)).collect::<Result<Vec<_>, _>>()?;
            let head = [typed::<u16>(priority)?.to_be_bytes().to_vec(), target];
            from_wire(kind, &head.into_iter().chain(parameters.into_iter().sorted_unstable()).concat()).and_then(absolute_data)
        }
        (kind, _) if is_supported(kind) => Err(DnsError::refused(key, "its value has other fields than its type")),
        _ => Err(DnsError::unsupported(key)),
    }
}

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
    is_whole.then(|| text.iter().copied().map(Octet::byte).collect()).ok_or_else(|| DnsError::protocol("decode a character string")("it holds a quotation mark without an escape"))
}

fn typed<T: FromStr<Err: Into<Box<dyn Error + Send + Sync>>>>(field: &[Octet]) -> Result<T, DnsError> {
    let text = String::from_utf8(string(field)?).map_err(DnsError::protocol("read a field of the DNS record as text"))?;
    text.parse().map_err(DnsError::protocol("decode a field of the DNS record"))
}

const fn is_reserved(byte: u8) -> bool { matches!(byte, b'.' | b'\\' | b'"' | b'(' | b')' | b';' | b'@' | b'$') || byte.is_ascii_whitespace() }

fn parameter(field: &[Octet]) -> Result<Vec<u8>, DnsError> {
    let mut parts = field.splitn(2, |octet| *octet == Octet::Plain(b'='));
    let (name, value) = (parts.next().unwrap_or_default(), string(parts.next().unwrap_or_default())?);
    let text = || str::from_utf8(&value).map_err(DnsError::protocol("read a service parameter as text"));
    let encoded = |key: SvcParamKey, data: &[u8]| {
        let length = u16::try_from(data.len()).map_err(DnsError::protocol("represent the length of a service parameter"))?;
        Ok([u16::from(key).to_be_bytes().as_slice(), &length.to_be_bytes(), data].concat())
    };
    match service_key(&typed::<String>(name)?)? {
        key @ (SvcParamKey::Key(_) | SvcParamKey::Key65535 | SvcParamKey::Unknown(_)) => encoded(key, &value),
        SvcParamKey::Mandatory => {
            let keys = text()?.split(',').map(|key| service_key(key).map(u16::from)).collect::<Result<Vec<_>, _>>()?;
            encoded(SvcParamKey::Mandatory, &keys.into_iter().sorted_unstable().flat_map(u16::to_be_bytes).collect::<Vec<_>>())
        }
        SvcParamKey::Alpn => {
            let listed = TextForm::Zone.octets(text()?)?;
            let protocols = listed.split(|octet| *octet == Octet::Plain(b',')).map(protocol).collect::<Result<Vec<_>, _>>()?;
            encoded(SvcParamKey::Alpn, &protocols.concat())
        }
        key => {
            let text = text()?;
            let is_literal = text.bytes().all(|byte| byte.is_ascii_alphanumeric() || b".:,+/=".contains(&byte));
            is_literal.ok_or_else(|| DnsError::protocol("read a service parameter")(format!("{key} does not take {text:?}")))?;
            let assigned = match text {
                "" => format!("0 . {key}"),
                text => format!("0 . {key}={text}"),
            };
            let record = RData::try_from_str(RecordType::SVCB, &assigned).map_err(DnsError::protocol("decode a service parameter"))?;
            let mut data = record.to_bytes().map_err(DnsError::protocol("encode a service parameter"))?;
            Ok(data.split_off(size_of::<u16>() + 1))
        }
    }
}

fn protocol(octets: &[Octet]) -> Result<Vec<u8>, DnsError> {
    let size = u8::try_from(octets.len()).ok().filter(|size| *size > 0);
    let size = size.ok_or_else(|| DnsError::protocol("read an ALPN identifier")("it holds from 1 to 255 octets"))?;
    Ok(iter::once(size).chain(octets.iter().copied().map(Octet::byte)).collect())
}

fn service_key(name: &str) -> Result<SvcParamKey, DnsError> {
    let later = LATER_KEYS.iter().find(|(_, later)| *later == name).map(|(number, _)| SvcParamKey::Key(*number));
    later.map_or_else(|| name.parse().map_err(DnsError::protocol("read the key of a service parameter")), Ok)
}

pub(crate) fn caa(flags: u8, tag: &str, value: &[u8]) -> Result<RData, DnsError> {
    let size = u8::try_from(tag.len()).map_err(DnsError::protocol("encode the CAA tag"))?;
    from_wire(RecordType::CAA, &[[flags, size].as_slice(), tag.as_bytes(), value].concat())
}

fn from_wire(kind: RecordType, data: &[u8]) -> Result<RData, DnsError> {
    let length = u16::try_from(data.len()).map_err(DnsError::protocol("represent the length of the DNS record"))?;
    RData::read(&mut BinDecoder::new(data), kind, Restrict::new(length)).map_err(DnsError::protocol("decode the DNS record"))
}

#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
fn split_text(text: &str) -> Result<TXT, DnsError> {
    let strings = text.as_bytes().chunks(usize::from(u8::MAX)).pad_using(1, |_| &[]);
    TXT::try_new(strings).map_err(DnsError::protocol("decode a TXT record"))
}

// --- [ENCODING]

pub(crate) fn presentation(value: &RData, form: TextForm) -> String {
    match value {
        #[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
        RData::TXT(text) if matches!(form, TextForm::Bare) && let Some(plain) = joined_text(text) => plain,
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
    let name = |key: SvcParamKey| match LATER_KEYS.iter().find(|(number, _)| *number == u16::from(key)) {
        Some((_, name)) => (*name).to_owned(),
        None if let SvcParamKey::Unknown(number) = key => format!("key{number}"),
        None => key.to_string(),
    };
    binding.svc_params.iter().map(move |(key, value)| {
        let octets = match value {
            SvcParamValue::Unknown(Unknown(octets)) => octets.clone(),
            SvcParamValue::Mandatory(Mandatory(keys)) => keys.iter().copied().map(name).join(",").into_bytes(),
            SvcParamValue::Alpn(Alpn(protocols)) => protocols.iter().map(|protocol| protocol.replace('\\', r"\\").replace(',', r"\,")).join(",").into_bytes(),
            value => value.to_string().trim_matches([',', '"']).as_bytes().to_vec(),
        };
        match octets.as_slice() {
            [] => name(*key),
            octets if octets.iter().all(u8::is_ascii_alphanumeric) => format!("{}={}", name(*key), octets.escape_ascii()),
            octets => format!("{}={}", name(*key), form.quoted(octets)),
        }
    })
}

#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
fn joined_text(text: &TXT) -> Option<String> {
    let is_read_back = |joined: &String| !joined.starts_with('"') && split_text(joined).is_ok_and(|read| read == *text);
    String::from_utf8(text.txt_data.concat()).ok().filter(is_read_back)
}
