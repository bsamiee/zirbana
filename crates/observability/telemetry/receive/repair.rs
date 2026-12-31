use core::{error::Error, iter, mem};
use std::{borrow::Cow, sync::LazyLock};

use prost::encoding::{DecodeContext, WireType, decode_key, decode_varint, encode_key, encode_varint, skip_field};
use prost::{DecodeError, bytes::Bytes};
use regex::{Captures, Regex};
use serde_json::{Value, json};

use crate::protocol::encoding::{excerpt, read_json};
use crate::{Acceptance, Batch, Protocol, Signal};

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The pattern is fixed")]
static ESCAPES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\(?:u[dD][89abAB]..\\u[dD][c-fC-F]..|(u[dD][89a-fA-F]..)|.)").expect("pattern of JSON escapes"));

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn decode_batch(signal: Signal, protocol: Protocol, payload: Bytes) -> Result<(Batch, Bytes, Acceptance), Box<dyn Error + Send + Sync>> {
    let (members, tags): (&[&str], &[&[u32]]) = match signal {
        Signal::Metrics => (&["resourceMetrics", "scopeMetrics", "metrics", "dataPoints"], &[&[1], &[2], &[2], &[5, 7, 9, 10, 11], &[1]]),
        Signal::Logs => (&["resourceLogs", "scopeLogs", "logRecords"], &[&[1], &[2], &[2]]),
        Signal::Traces => (&["resourceSpans", "scopeSpans", "spans"], &[&[1], &[2], &[2]]),
    };
    let decode = |message: &[u8]| Batch::decode(signal, protocol, message);
    let (batch, readable, damage) = match (decode(&payload), protocol) {
        (Ok(batch), _) => (batch, payload, None),
        (Err(refusal), Protocol::HttpJson) => {
            let mut message = read_json::<Value>(without_lone_surrogates(&String::from_utf8_lossy(&payload)).as_bytes())?;
            let sent = retain_readable(&mut message, members, &|part| decode(part.to_string().as_bytes()).is_ok());
            (decode(message.to_string().as_bytes())?, payload, Some((sent, refusal)))
        }
        (Err(refusal), Protocol::Grpc | Protocol::HttpProtobuf) => {
            let (message, sent) = repaired(&payload, tags, &|part| decode(part).is_ok());
            (decode(&message)?, message.into(), Some((sent, refusal)))
        }
    };
    let acceptance = damage.map_or_default(|(sent, refusal)| Acceptance { store: None, rejected: sent.saturating_sub(batch.record_count() as u64), message: excerpt(&refusal.to_string()) });
    let protobuf = if protocol == Protocol::HttpJson { batch.to_protobuf().into() } else { readable };
    Ok((batch, protobuf, acceptance))
}

// --- [JSON]

fn without_lone_surrogates(text: &str) -> Cow<'_, str> {
    ESCAPES.replace_all(text, |escape: &Captures<'_>| escape.get(1).map_or_else(|| escape.get_match().as_str().to_owned(), |_| r"\ufffd".to_owned()))
}

fn retain_readable(message: &mut Value, lists: &[&str], is_read: &dyn Fn(&Value) -> bool) -> u64 {
    let Some((list, below)) = lists.split_first() else { return 1 };
    let sent = message.as_object_mut().into_iter().flatten().map(|(name, member)| match member {
        Value::Array(items) if name == list => {
            let is_item_read = |part: &Value| is_read(&json!({ name: [part] }));
            let mut sent = 0;
            items.retain_mut(|item| {
                let is_whole = is_item_read(item);
                sent += retain_readable(item, below, if is_whole { &|_| true } else { &is_item_read });
                is_whole || is_item_read(item)
            });
            sent
        }
        _ => retain_readable(member, lists, &|part| is_read(&json!({ name: part }))),
    });
    sent.sum()
}

// --- [PROTOBUF]

fn repaired(message: &[u8], lists: &[&[u32]], is_read: &dyn Fn(&[u8]) -> bool) -> (Vec<u8>, u64) {
    let nested_message = encode_field(1000, &[0; 5]);
    let mut sent = 0;
    let fields = fields(message).filter_map(|(tag, field, content)| {
        let below = lists.split_first().filter(|(tags, _)| tags.contains(&tag)).map(|(_, below)| below);
        let Some(content) = content.filter(|_| below.is_some() || !is_read(field)) else { return Some(field.to_vec()) };
        let is_part_read = |part: &[u8]| is_read(&encode_field(tag, part));
        let is_whole = below.is_some() && is_part_read(content);
        let (part, records) = if is_part_read(&nested_message) {
            repaired(content, below.unwrap_or_default(), if is_whole { &|_| true } else { &is_part_read })
        } else {
            (String::from_utf8_lossy(content).into_owned().into_bytes(), 0)
        };
        sent += if below.is_some_and(<[_]>::is_empty) { 1 } else { records };
        (below.is_none() || is_part_read(&part)).then(|| encode_field(tag, &part))
    });
    let fields = fields.collect::<Vec<_>>();
    (fields.concat(), sent)
}

fn fields(message: &[u8]) -> impl Iterator<Item = (u32, &[u8], Option<&[u8]>)> {
    let mut rest = message;
    iter::from_fn(move || {
        let start = mem::take(&mut rest);
        (!start.is_empty()).then(|| {
            let (tag, content, after) = split_field(start).unwrap_or_default();
            rest = after;
            (tag, start.split_at(start.len() - after.len()).0, content)
        })
    })
}

fn split_field(message: &[u8]) -> Result<(u32, Option<&[u8]>, &[u8]), DecodeError> {
    let mut after = message;
    let (tag, kind) = decode_key(&mut after)?;
    let value = after;
    skip_field(kind, tag, &mut after, DecodeContext::default())?;
    let (mut content, _) = value.split_at(value.len() - after.len());
    let content = (kind == WireType::LengthDelimited).then(|| decode_varint(&mut content).map(|_| content)).transpose()?;
    Ok((tag, content, after))
}

fn encode_field(tag: u32, content: &[u8]) -> Vec<u8> {
    let mut field = Vec::new();
    encode_key(tag, WireType::LengthDelimited, &mut field);
    encode_varint(content.len() as u64, &mut field);
    field.extend_from_slice(content);
    field
}
