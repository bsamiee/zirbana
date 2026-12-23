use core::iter;
use core::net::{Ipv4Addr, Ipv6Addr};

use hickory_resolver::proto::rr::rdata::{CNAME, TXT};
use hickory_resolver::proto::rr::{RData, RecordType};
use hickory_resolver::proto::serialize::binary::{BinDecoder, Restrict};

use super::{RecordKey, absolute, absolute_data, supported};
use crate::errors::DnsError;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECODING]

pub(crate) fn parse_value(key: &RecordKey, value: &str, bare_txt: bool) -> Result<RData, DnsError> {
    match key.kind {
        RecordType::A => value.parse::<Ipv4Addr>().map(RData::from).map_err(DnsError::protocol("decode an A record")),
        RecordType::AAAA => value.parse::<Ipv6Addr>().map(RData::from).map_err(DnsError::protocol("decode an AAAA record")),
        RecordType::CNAME => absolute(value).map(|target| RData::CNAME(CNAME(target.to_lowercase()))).map_err(DnsError::protocol("decode a CNAME record")),
        RecordType::TXT if bare_txt && !value.starts_with('"') => TXT::try_from(value.to_owned()).map(RData::TXT).map_err(DnsError::protocol("decode a TXT record")),
        RecordType::TXT => txt(value).map(RData::TXT),
        RecordType::CAA => parse_caa(value),
        kind if supported(kind) => RData::try_from_str(kind, value).map_err(DnsError::protocol("decode DNS record data")).and_then(absolute_data),
        _ => Err(DnsError::Unsupported(key.clone())),
    }
}

fn txt(value: &str) -> Result<TXT, DnsError> {
    let mut bytes = value.bytes().peekable();
    let skip = || DnsError::protocol("decode DNS TXT presentation")("invalid character-string or numeric escape");
    let parts = iter::from_fn(|| {
        while bytes.next_if(u8::is_ascii_whitespace).is_some() {}
        bytes.peek()?;
        let quoted = bytes.next_if_eq(&b'"').is_some();
        let part = iter::from_fn(|| match bytes.peek().copied() {
            Some(b'"') if quoted => {
                bytes.next();
                None
            }
            Some(byte) if !quoted && byte.is_ascii_whitespace() => None,
            Some(b'\\') => {
                bytes.next();
                Some(match bytes.next() {
                    Some(digit) if digit.is_ascii_digit() => bytes
                        .next()
                        .zip(bytes.next())
                        .and_then(|(tens, ones)| [digit, tens, ones].into_iter().try_fold(0_u16, |number, digit| digit.is_ascii_digit().then(|| number * 10 + u16::from(digit - b'0'))))
                        .and_then(|number| u8::try_from(number).ok())
                        .ok_or_else(skip),
                    Some(byte) => Ok(byte),
                    None => Err(skip()),
                })
            }
            Some(_) => bytes.next().map(Ok),
            None if quoted => Some(Err(skip())),
            None => None,
        })
        .collect::<Result<Vec<_>, _>>();
        Some(part.and_then(|part| bytes.peek().is_none_or(u8::is_ascii_whitespace).then_some(part).ok_or_else(skip)))
    })
    .collect::<Result<Vec<_>, _>>()?;
    TXT::try_new(parts.into_iter()).map_err(DnsError::protocol("decode DNS TXT presentation"))
}

fn parse_caa(value: &str) -> Result<RData, DnsError> {
    let invalid = || DnsError::protocol("decode CAA presentation")("expected flags, tag and a character string");
    let (flags, record) = value.trim_start().split_once(char::is_whitespace).ok_or_else(invalid)?;
    let (tag, record) = record.trim_start().split_once(char::is_whitespace).ok_or_else(invalid)?;
    let flags = flags.parse::<u8>().map_err(DnsError::protocol("decode CAA flags"))?;
    let text_record = txt(record.trim_start())?;
    let [chunk] = text_record.txt_data.as_ref() else { return Err(invalid()) };
    caa_bytes(flags, tag, chunk)
}

#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
pub(crate) fn caa(flags: u8, tag: &str, value: &str) -> Result<RData, DnsError> { caa_bytes(flags, tag, value.as_bytes()) }

fn caa_bytes(flags: u8, tag: &str, value: &[u8]) -> Result<RData, DnsError> {
    let size = u8::try_from(tag.len()).map_err(DnsError::protocol("encode the CAA tag"))?;
    let data = [flags, size].into_iter().chain(tag.bytes()).chain(value.iter().copied()).collect::<Vec<_>>();
    let length = u16::try_from(data.len()).map_err(DnsError::protocol("represent the CAA record length"))?;
    RData::read(&mut BinDecoder::new(&data), RecordType::CAA, Restrict::new(length)).map_err(DnsError::protocol("decode the CAA record"))
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
pub(crate) fn read_set<'record>(key: &RecordKey, ttl: super::Ttl, proxied: bool, values: impl IntoIterator<Item = &'record str>, bare_txt: bool) -> Result<super::RecordSet, DnsError> {
    let values = values.into_iter().map(|value| parse_value(key, value, bare_txt)).collect::<Result<Vec<_>, _>>()?;
    let result = super::RecordSet::new(key.name.clone(), ttl, values)?;
    if proxied { result.proxied() } else { Ok(result) }
}

#[cfg(any(feature = "aws", feature = "google"))]
pub(crate) fn exact_set<'record>(key: &RecordKey, simple: bool, ttl: Option<u32>, data: impl IntoIterator<Item = &'record str>) -> Result<Option<super::RecordSet>, DnsError> {
    (simple && supported(key.kind))
        .then(|| {
            let ttl = ttl.ok_or_else(|| DnsError::Incomplete(key.clone()))?;
            read_set(key, super::Ttl::Seconds(ttl), false, data, false)
        })
        .transpose()
}

// --- [ENCODING]

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
pub(crate) fn presentation(value: &RData) -> String {
    use itertools::Itertools;

    let quoted = |bytes: &[u8]| {
        let text = bytes
            .iter()
            .map(|&byte| match byte {
                b'"' | b'\\' => format!("\\{}", char::from(byte)),
                b' '..=b'~' => char::from(byte).to_string(),
                _ => format!("\\{byte:03}"),
            })
            .collect::<String>();
        format!("\"{text}\"")
    };
    match value {
        RData::TXT(txt) => txt.txt_data.iter().map(|part| quoted(part)).join(" "),
        RData::CAA(value) => format!("{} {} {}", value.flags(), value.tag, quoted(&value.value)),
        _ => value.to_string(),
    }
}

#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
pub(crate) fn caa_text(value: &hickory_resolver::proto::rr::rdata::CAA) -> Result<(u8, &str, &str), DnsError> {
    let flags = value.flags();
    core::str::from_utf8(&value.value).map(|text| (flags, value.tag.as_str(), text)).map_err(DnsError::protocol("encode the CAA record value"))
}
