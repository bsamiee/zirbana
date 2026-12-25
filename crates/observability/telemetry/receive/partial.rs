use core::error::Error;
use core::{iter, mem};
use std::borrow::Cow;

use prost::bytes::Bytes;
use prost::encoding::{DecodeContext, WireType, decode_key, decode_varint, encode_key, encode_varint, skip_field};
use prost::{DecodeError, Message};
use regex::{Captures, Regex};
use serde_json::{Value, json};

use crate::Protocol;
use crate::export::{Receipt, Reply};
use crate::signals::{Batch, Signal, excerpt, read_json};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Signal {
    const fn records(self) -> (&'static [&'static str], &'static [&'static [u32]], &'static str) {
        match self {
            Self::Metrics => (&["resourceMetrics", "scopeMetrics", "metrics", "dataPoints"], &[&[1], &[2], &[2], &[5, 7, 9, 10, 11], &[1]], "rejectedDataPoints"),
            Self::Logs => (&["resourceLogs", "scopeLogs", "logRecords"], &[&[1], &[2], &[2]], "rejectedLogRecords"),
            Self::Traces => (&["resourceSpans", "scopeSpans", "spans"], &[&[1], &[2], &[2]], "rejectedSpans"),
        }
    }
}

pub(super) fn received(signal: Signal, protocol: Protocol, payload: Bytes) -> Result<(Batch, Bytes, Option<Receipt>), Box<dyn Error + Send + Sync>> {
    let decode = |bytes: &[u8]| Batch::decode(signal, protocol, bytes);
    let (batch, readable, partial) = match decode(&payload) {
        Ok(batch) => (batch, payload, None),
        Err(refusal) => {
            let (members, tags, _) = signal.records();
            let (sent, readable, reason) = match protocol {
                Protocol::HttpJson => {
                    let text = without_lone_surrogates(&String::from_utf8_lossy(&payload))?;
                    let mut held = read_json::<Value>(text.as_bytes())?;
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
            let rejected = sent.saturating_sub(batch.record_count() as u64).cast_signed();
            (batch, readable.into(), Some(Receipt { rejected, error_message: excerpt(&reason.to_string()).unwrap_or_default() }))
        }
    };
    let message = if protocol == Protocol::HttpJson { batch.encode(Protocol::HttpProtobuf)?.into() } else { readable };
    Ok((batch, message, partial))
}

pub(super) fn reply(signal: Signal, protocol: Protocol, partial_success: Option<Receipt>) -> Bytes {
    match (protocol, partial_success, signal.records()) {
        (Protocol::HttpJson, None, _) => "{}".into(),
        (Protocol::HttpJson, Some(Receipt { rejected, error_message }), (.., counted)) =>
            json!({ "partialSuccess": { counted: rejected.to_string(), "errorMessage": error_message } }).to_string().into(),
        (Protocol::Grpc | Protocol::HttpProtobuf, partial_success, _) => Reply { partial_success }.encode_to_vec().into(),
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
