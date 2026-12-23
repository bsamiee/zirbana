use core::iter;
use core::net::{Ipv4Addr, Ipv6Addr};

use hickory_resolver::proto::rr::rdata::{CNAME, TXT};
use hickory_resolver::proto::rr::{RData, RecordType};
use hickory_resolver::proto::serialize::binary::{BinDecoder, Restrict};
use serde::Deserialize;

use super::{RecordKey, RecordSet, Ttl, absolute, absolute_data, is_supported};
use crate::changes::{ObservedRecord, RecordChange};
use crate::errors::DnsError;

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "google"))]
pub(crate) struct NativeSet {
    pub key: RecordKey,
    pub ttl: u32,
    pub data: Vec<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECODING]

pub(crate) fn parse_value(key: &RecordKey, value: &str, bare_txt: bool) -> Result<RData, DnsError> {
    match key.kind {
        RecordType::A => value.parse::<Ipv4Addr>().map(RData::from).map_err(DnsError::protocol("decode an A record")),
        RecordType::AAAA => value.parse::<Ipv6Addr>().map(RData::from).map_err(DnsError::protocol("decode an AAAA record")),
        RecordType::CNAME => absolute(value).map(|target| RData::CNAME(CNAME(target))),
        RecordType::TXT if bare_txt && !value.starts_with('"') => TXT::try_from(value.to_owned()).map(RData::TXT).map_err(DnsError::protocol("decode a TXT record")),
        RecordType::TXT => txt(value).map(RData::TXT),
        RecordType::CAA => parse_caa(value),
        kind if is_supported(kind) => RData::try_from_str(kind, value).map_err(DnsError::protocol("decode DNS record data")).and_then(absolute_data),
        _ => Err(DnsError::unsupported(key)),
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
    caa(flags, tag, chunk)
}

pub(crate) fn caa(flags: u8, tag: &str, value: &[u8]) -> Result<RData, DnsError> {
    let size = u8::try_from(tag.len()).map_err(DnsError::protocol("encode the CAA tag"))?;
    let data = [flags, size].into_iter().chain(tag.bytes()).chain(value.iter().copied()).collect::<Vec<_>>();
    let length = u16::try_from(data.len()).map_err(DnsError::protocol("represent the CAA record length"))?;
    RData::read(&mut BinDecoder::new(&data), RecordType::CAA, Restrict::new(length)).map_err(DnsError::protocol("decode the CAA record"))
}

pub(crate) fn parse_set<'text>(key: &RecordKey, ttl: Ttl, values: impl IntoIterator<Item = &'text str>) -> Result<RecordSet, DnsError> {
    let values = values.into_iter().map(|value| parse_value(key, value, false)).collect::<Result<Vec<_>, _>>()?;
    RecordSet::new(key.name.clone(), ttl, values)
}

#[cfg(any(feature = "aws", feature = "google"))]
pub(crate) fn parse_native<'text>(key: &RecordKey, ttl: u32, values: impl IntoIterator<Item = &'text str>) -> Result<Option<RecordSet>, DnsError> {
    is_supported(key.kind).then(|| parse_set(key, Ttl::Seconds(ttl), values)).transpose()
}

// --- [ENCODING]

#[cfg(any(feature = "aws", feature = "google"))]
pub(crate) fn native_sets(changes: &[RecordChange], held: &[ObservedRecord]) -> Result<(Vec<NativeSet>, Vec<NativeSet>), DnsError> {
    let replaced = held.iter().filter(|row| changes.iter().any(|change| *change.key() == row.key)).filter_map(|row| Some((row, row.value.as_ref()?)));
    let deleted = replaced.map(|(row, set)| {
        let data = Vec::<String>::deserialize(&row.native).map_err(DnsError::protocol("read the held record data"))?;
        Ok(NativeSet { key: row.key.clone(), ttl: set.ttl().seconds(&row.key)?, data })
    });
    let created = changes.iter().filter_map(RecordChange::desired).map(|set| {
        let key = set.key();
        Ok(NativeSet { key: key.clone(), ttl: set.ttl().seconds(key)?, data: set.values().iter().map(presentation).collect() })
    });
    Ok((deleted.collect::<Result<_, DnsError>>()?, created.collect::<Result<_, DnsError>>()?))
}

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
pub(crate) fn presentation(value: &RData) -> String {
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
        RData::TXT(txt) => txt.txt_data.iter().map(|part| quoted(part)).collect::<Vec<_>>().join(" "),
        RData::CAA(value) => format!("{} {} {}", value.flags(), value.tag, quoted(&value.value)),
        _ => value.to_string(),
    }
}
