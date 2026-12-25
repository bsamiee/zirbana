use core::error::Error;
use core::{iter, mem};
use std::borrow::Cow;

use prost::DecodeError;
use prost::bytes::Bytes;
use prost::encoding::{DecodeContext, WireType, decode_key, decode_varint, encode_key, encode_varint, int64, skip_field, string};
use regex::{Captures, Regex};
use serde_json::{Value, json};

use super::excerpt;
use crate::protocol::Protocol;
use crate::signals::{Batch, Signal, decode_json};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Partial {
    pub(super) rejected: u64,
    signal: Signal,
    reason: String,
}

struct Form {
    members: &'static [&'static str],
    tags: &'static [&'static [u32]],
    rejected: &'static str,
}

impl Form {
    const fn of(signal: Signal) -> Self {
        match signal {
            Signal::Metrics => Self { members: &["resourceMetrics", "scopeMetrics", "metrics", "dataPoints"], tags: &[&[1], &[2], &[2], &[5, 7, 9, 10, 11], &[1]], rejected: "rejectedDataPoints" },
            Signal::Logs => Self { members: &["resourceLogs", "scopeLogs", "logRecords"], tags: &[&[1], &[2], &[2]], rejected: "rejectedLogRecords" },
            Signal::Traces => Self { members: &["resourceSpans", "scopeSpans", "spans"], tags: &[&[1], &[2], &[2]], rejected: "rejectedSpans" },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn received(signal: Signal, protocol: Protocol, payload: Bytes) -> Result<(Batch, Bytes, Option<Partial>), Box<dyn Error + Send + Sync>> {
    let decode = |bytes: &[u8]| Batch::decode(signal, protocol, bytes);
    let (batch, readable, partial) = match decode(&payload) {
        Ok(batch) => (batch, payload, None),
        Err(refusal) => {
            let Form { members, tags, .. } = Form::of(signal);
            let (sent, readable, reason) = match protocol {
                Protocol::HttpJson => {
                    let text = without_lone_surrogates(&String::from_utf8_lossy(&payload))?;
                    let mut held = decode_json::<Value>(text.as_bytes())?;
                    let sent = members_named(members.last().copied().unwrap_or_default(), &held);
                    retain_readable(&mut held, members, &|part| decode(part.to_string().as_bytes()).is_ok());
                    (sent, held.to_string().into_bytes(), decode(text.as_bytes()).err().unwrap_or(refusal))
                }
                Protocol::Grpc | Protocol::HttpProtobuf => {
                    let mut dropped = None;
                    let readable = repaired(&payload, tags, &|part| decode(part).map(drop), &mut dropped)?;
                    (fields_at(tags, &payload), readable, dropped.unwrap_or(refusal))
                }
            };
            let batch = decode(&readable)?;
            let rejected = sent.saturating_sub(batch.record_count() as u64);
            (batch, readable.into(), Some(Partial { rejected, signal, reason: excerpt(reason) }))
        }
    };
    let message = if protocol == Protocol::HttpJson { batch.encode(Protocol::HttpProtobuf)?.into() } else { readable };
    Ok((batch, message, partial))
}

pub(super) fn reply(protocol: Protocol, partial: Option<Partial>) -> Bytes {
    match (protocol, partial) {
        (Protocol::HttpJson, None) => "{}".into(),
        (Protocol::HttpJson, Some(Partial { rejected, signal, reason })) => {
            let member = Form::of(signal).rejected;
            json!({ "partialSuccess": { member: rejected.to_string(), "errorMessage": reason } }).to_string().into()
        }
        (Protocol::Grpc | Protocol::HttpProtobuf, None) => Bytes::new(),
        (Protocol::Grpc | Protocol::HttpProtobuf, Some(Partial { rejected, reason, .. })) => {
            let mut partial_success = Vec::new();
            int64::encode(1, &rejected.cast_signed(), &mut partial_success);
            string::encode(2, &reason, &mut partial_success);
            framed(1, &partial_success).into()
        }
    }
}

// --- [PROTOBUF]

fn repaired<E: From<DecodeError>>(message: &[u8], lists: &[&[u32]], read: &dyn Fn(&[u8]) -> Result<(), E>, dropped: &mut Option<E>) -> Result<Vec<u8>, E> {
    let message_that_is_no_text = framed(1000, &[0; 5]);
    let mut readable = Vec::with_capacity(message.len());
    for field in fields(message) {
        let (tag, field, content) = field?;
        let element = lists.split_first().filter(|(tags, _)| tags.contains(&tag)).map(|(_, below)| below);
        let read_within = |part: &[u8]| read(&framed(tag, part));
        let outcome = read(field).map(|()| Cow::Borrowed(field)).or_else(|refusal| {
            let content = content.ok_or(refusal)?;
            let content = match read_within(&message_that_is_no_text) {
                Ok(()) => repaired(content, element.unwrap_or_default(), &read_within, dropped)?,
                Err(_) => String::from_utf8_lossy(content).into_owned().into_bytes(),
            };
            read_within(&content).map(|()| Cow::Owned(framed(tag, &content)))
        });
        match (outcome, element) {
            (Ok(sound), _) => readable.extend_from_slice(&sound),
            (Err(refusal), Some(_)) => *dropped = dropped.take().or(Some(refusal)),
            (Err(refusal), None) => return Err(refusal),
        }
    }
    Ok(readable)
}

fn fields_at(tags: &[&[u32]], message: &[u8]) -> u64 {
    match tags {
        [] => 1,
        [listed, below @ ..] => fields(message).filter_map(|field| field.ok().filter(|(tag, ..)| listed.contains(tag))?.2).map(|content| fields_at(below, content)).sum(),
    }
}

fn fields(message: &[u8]) -> impl Iterator<Item = Result<(u32, &[u8], Option<&[u8]>), DecodeError>> {
    let mut rest = message;
    iter::from_fn(move || {
        let start = mem::take(&mut rest);
        (!start.is_empty()).then(|| {
            let mut after = start;
            let (tag, kind) = decode_key(&mut after)?;
            let value = after;
            skip_field(kind, tag, &mut after, DecodeContext::default())?;
            rest = after;
            let (field, _) = start.split_at(start.len() - after.len());
            let (mut content, _) = value.split_at(value.len() - after.len());
            let content = (kind == WireType::LengthDelimited).then(|| decode_varint(&mut content).map(|_| content)).transpose()?;
            Ok::<_, DecodeError>((tag, field, content))
        })
    })
}

fn framed(tag: u32, content: &[u8]) -> Vec<u8> {
    let mut field = Vec::with_capacity(content.len() + 15);
    encode_key(tag, WireType::LengthDelimited, &mut field);
    encode_varint(content.len() as u64, &mut field);
    field.extend_from_slice(content);
    field
}

// --- [JSON]

fn retain_readable(held: &mut Value, lists: &[&str], is_read: &dyn Fn(Value) -> bool) {
    let Some((list, below)) = lists.split_first() else { return };
    for (name, member) in held.as_object_mut().into_iter().flatten() {
        let is_read_within = |part: Value| is_read(json!({ name: part }));
        match member {
            Value::Array(items) if name == list => items.retain_mut(|item| {
                is_read_within(json!([item])) || {
                    retain_readable(item, below, &|part| is_read_within(json!([part])));
                    is_read_within(json!([item]))
                }
            }),
            _ => retain_readable(member, lists, &is_read_within),
        }
    }
}

fn members_named(list: &str, held: &Value) -> u64 {
    match held {
        Value::Object(members) => members.iter().map(|(name, member)| member.as_array().filter(|_| name == list).map_or_else(|| members_named(list, member), |items| items.len() as u64)).sum(),
        Value::Array(items) => items.iter().map(|item| members_named(list, item)).sum(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => 0,
    }
}

fn without_lone_surrogates(text: &str) -> Result<String, regex::Error> {
    let escapes = Regex::new(r"\\(?:u[dD][89abAB]..\\u[dD][c-fC-F]..|(u[dD][89a-fA-F]..)|.)")?;
    let kept = |escape: &Captures<'_>| escape.get(1).map_or_else(|| escape.get_match().as_str().to_owned(), |_| r"\ufffd".to_owned());
    Ok(escapes.replace_all(text, kept).into_owned())
}
