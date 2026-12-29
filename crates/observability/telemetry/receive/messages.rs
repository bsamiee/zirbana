use core::{error::Error, iter, mem};
use std::borrow::Cow;

use prost::bytes::Bytes;
use prost::encoding::{DecodeContext, WireType, decode_key, decode_varint, encode_key, encode_varint, skip_field};
use prost::{DecodeError, Message};
use regex::{Captures, Regex};
use serde_json::{Value, json};

use crate::protocol::encoding::{excerpt, read_json};
use crate::protocol::messages::{ExportResponse, PartialSuccess};
use crate::{Batch, Protocol, Signal};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Signal {
    const fn record_fields(self) -> (&'static [&'static str], &'static [&'static [u32]], &'static str) {
        match self {
            Self::Metrics => (&["resourceMetrics", "scopeMetrics", "metrics", "dataPoints"], &[&[1], &[2], &[2], &[5, 7, 9, 10, 11], &[1]], "rejectedDataPoints"),
            Self::Logs => (&["resourceLogs", "scopeLogs", "logRecords"], &[&[1], &[2], &[2]], "rejectedLogRecords"),
            Self::Traces => (&["resourceSpans", "scopeSpans", "spans"], &[&[1], &[2], &[2]], "rejectedSpans"),
        }
    }
}

pub(super) fn decode_batch(signal: Signal, protocol: Protocol, payload: Bytes) -> Result<(Batch, Bytes, Option<PartialSuccess>), Box<dyn Error + Send + Sync>> {
    let decode = |bytes: &[u8]| Batch::decode(signal, protocol, bytes);
    let (batch, readable, partial) = match decode(&payload) {
        Ok(batch) => (batch, payload, None),
        Err(refusal) => {
            let (members, tags, _) = signal.record_fields();
            let (sent, readable, reason) = match protocol {
                Protocol::HttpJson => {
                    let text = without_lone_surrogates(&String::from_utf8_lossy(&payload))?;
                    let mut held = read_json::<Value>(text.as_bytes())?;
                    let sent = count_json_records(members.last().copied().unwrap_or_default(), &held);
                    retain_decodable_json(&mut held, members, &|part| decode(part.to_string().as_bytes()).is_ok());
                    (sent, held.to_string().into_bytes(), decode(text.as_bytes()).err().unwrap_or(refusal))
                }
                Protocol::Grpc | Protocol::HttpProtobuf => {
                    let mut dropped = None;
                    let readable = repair_protobuf(&payload, tags, &|part| decode(part).map(drop), &mut dropped)?;
                    (count_protobuf_records(tags, &payload), readable, dropped.unwrap_or(refusal))
                }
            };
            let batch = decode(&readable)?;
            let rejected = sent.saturating_sub(batch.record_count() as u64).cast_signed();
            (batch, readable.into(), Some(PartialSuccess { rejected, error_message: excerpt(&reason.to_string()).unwrap_or_default() }))
        }
    };
    let message = if protocol == Protocol::HttpJson { batch.encode(Protocol::HttpProtobuf)?.into() } else { readable };
    Ok((batch, message, partial))
}

pub(super) fn encode_response(signal: Signal, protocol: Protocol, partial_success: Option<PartialSuccess>) -> Bytes {
    match (protocol, partial_success, signal.record_fields()) {
        (Protocol::HttpJson, None, _) => "{}".into(),
        (Protocol::HttpJson, Some(PartialSuccess { rejected, error_message }), (.., counted)) =>
            json!({ "partialSuccess": { counted: rejected.to_string(), "errorMessage": error_message } }).to_string().into(),
        (Protocol::Grpc | Protocol::HttpProtobuf, partial_success, _) => ExportResponse { partial_success }.encode_to_vec().into(),
    }
}

// --- [PROTOBUF]

fn repair_protobuf<E: From<DecodeError>>(message: &[u8], lists: &[&[u32]], read: &dyn Fn(&[u8]) -> Result<(), E>, dropped: &mut Option<E>) -> Result<Vec<u8>, E> {
    let nested_message_probe = encode_field(1000, &[0; 5]);
    let mut readable = Vec::with_capacity(message.len());
    for field in protobuf_fields(message) {
        let (tag, field, content) = field?;
        let element = lists.split_first().filter(|(tags, _)| tags.contains(&tag)).map(|(_, below)| below);
        let read_within = |part: &[u8]| read(&encode_field(tag, part));
        let outcome = read(field).map(|()| Cow::Borrowed(field)).or_else(|refusal| {
            let content = content.ok_or(refusal)?;
            let content = match read_within(&nested_message_probe) {
                Ok(()) => repair_protobuf(content, element.unwrap_or_default(), &read_within, dropped)?,
                Err(_) => String::from_utf8_lossy(content).into_owned().into_bytes(),
            };
            read_within(&content).map(|()| Cow::Owned(encode_field(tag, &content)))
        });
        match (outcome, element) {
            (Ok(sound), _) => readable.extend_from_slice(&sound),
            (Err(refusal), Some(_)) => *dropped = dropped.take().or(Some(refusal)),
            (Err(refusal), None) => return Err(refusal),
        }
    }
    Ok(readable)
}

fn count_protobuf_records(tags: &[&[u32]], message: &[u8]) -> u64 {
    match tags {
        [] => 1,
        [listed, below @ ..] => protobuf_fields(message).filter_map(|field| field.ok().filter(|(tag, ..)| listed.contains(tag))?.2).map(|content| count_protobuf_records(below, content)).sum(),
    }
}

fn protobuf_fields(message: &[u8]) -> impl Iterator<Item = Result<(u32, &[u8], Option<&[u8]>), DecodeError>> {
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

fn encode_field(tag: u32, content: &[u8]) -> Vec<u8> {
    let mut field = Vec::with_capacity(content.len() + 15);
    encode_key(tag, WireType::LengthDelimited, &mut field);
    encode_varint(content.len() as u64, &mut field);
    field.extend_from_slice(content);
    field
}

// --- [JSON]

fn retain_decodable_json(held: &mut Value, lists: &[&str], is_read: &dyn Fn(Value) -> bool) {
    let Some((list, below)) = lists.split_first() else { return };
    for (name, member) in held.as_object_mut().into_iter().flatten() {
        let is_read_within = |part: Value| is_read(json!({ name: part }));
        match member {
            Value::Array(items) if name == list => items.retain_mut(|item| {
                is_read_within(json!([item])) || {
                    retain_decodable_json(item, below, &|part| is_read_within(json!([part])));
                    is_read_within(json!([item]))
                }
            }),
            _ => retain_decodable_json(member, lists, &is_read_within),
        }
    }
}

fn count_json_records(list: &str, held: &Value) -> u64 {
    match held {
        Value::Object(members) => members.iter().map(|(name, member)| member.as_array().filter(|_| name == list).map_or_else(|| count_json_records(list, member), |items| items.len() as u64)).sum(),
        Value::Array(items) => items.iter().map(|item| count_json_records(list, item)).sum(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => 0,
    }
}

fn without_lone_surrogates(text: &str) -> Result<String, regex::Error> {
    let escapes = Regex::new(r"\\(?:u[dD][89abAB]..\\u[dD][c-fC-F]..|(u[dD][89a-fA-F]..)|.)")?;
    let kept = |escape: &Captures<'_>| escape.get(1).map_or_else(|| escape.get_match().as_str().to_owned(), |_| r"\ufffd".to_owned());
    Ok(escapes.replace_all(text, kept).into_owned())
}
