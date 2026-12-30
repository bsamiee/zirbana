use core::{error::Error, iter, mem};
use std::sync::LazyLock;

use prost::encoding::{DecodeContext, WireType, decode_key, decode_varint, encode_key, encode_varint, skip_field};
use prost::{DecodeError, bytes::Bytes};
use regex::{Captures, Regex};
use serde_json::{Value, json};

use crate::protocol::encoding::{excerpt, read_json};
use crate::{Acceptance, Batch, Protocol, Signal};

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The pattern is fixed")]
static ESCAPES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\(?:u[dD][89abAB]..\\u[dD][c-fC-F]..|(u[dD][89a-fA-F]..)|.)").expect("pattern of JSON escapes"));

// --- [TYPES] ---------------------------------------------------------------------------

trait Message: Sized {
    type List: 'static;

    fn decode(&self, signal: Signal) -> Result<Batch, Box<dyn Error + Send + Sync>>;

    fn retain_elements(&mut self, list: &Self::List, keep: &mut dyn FnMut(&mut Self, &dyn Fn(&Self) -> Self) -> bool);
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Signal {
    const fn record_lists(self) -> (&'static [&'static str], &'static [&'static [u32]]) {
        match self {
            Self::Metrics => (&["resourceMetrics", "scopeMetrics", "metrics", "dataPoints"], &[&[1], &[2], &[2], &[5, 7, 9, 10, 11], &[1]]),
            Self::Logs => (&["resourceLogs", "scopeLogs", "logRecords"], &[&[1], &[2], &[2]]),
            Self::Traces => (&["resourceSpans", "scopeSpans", "spans"], &[&[1], &[2], &[2]]),
        }
    }
}

pub(super) fn decode_batch(signal: Signal, protocol: Protocol, payload: Bytes) -> Result<(Batch, Bytes, Acceptance), Box<dyn Error + Send + Sync>> {
    let (members, tags) = signal.record_lists();
    let (batch, readable, acceptance) = match (Batch::decode(signal, protocol, &payload), protocol) {
        (Ok(batch), _) => (batch, payload, Acceptance::default()),
        (Err(refusal), Protocol::HttpJson) => {
            let text = without_lone_surrogates(&String::from_utf8_lossy(&payload));
            let (batch, acceptance) = decode_readable(&mut read_json::<Value>(text.as_bytes())?, members, signal, refusal)?;
            (batch, payload, acceptance)
        }
        (Err(refusal), Protocol::Grpc | Protocol::HttpProtobuf) => {
            let mut message = with_valid_text(&payload, &|part| Batch::decode(signal, protocol, part).is_ok());
            let (batch, acceptance) = decode_readable(&mut message, tags, signal, refusal)?;
            (batch, message.into(), acceptance)
        }
    };
    let protobuf = if protocol == Protocol::HttpJson { batch.to_protobuf().into() } else { readable };
    Ok((batch, protobuf, acceptance))
}

fn decode_readable<M: Message>(message: &mut M, lists: &[M::List], signal: Signal, refusal: Box<dyn Error + Send + Sync>) -> Result<(Batch, Acceptance), Box<dyn Error + Send + Sync>> {
    let reason = message.decode(signal).err().unwrap_or(refusal);
    let sent = count_records(message, lists);
    retain_readable(message, lists, &|part| part.decode(signal).is_ok());
    let batch = message.decode(signal)?;
    let rejected = sent.saturating_sub(batch.record_count() as u64);
    Ok((batch, Acceptance { store: None, rejected, message: excerpt(&reason.to_string()) }))
}

fn retain_readable<M: Message>(message: &mut M, lists: &[M::List], is_read: &dyn Fn(&M) -> bool) {
    let Some((list, below)) = lists.split_first() else { return };
    message.retain_elements(list, &mut |element, within| {
        let is_element_read = |part: &M| is_read(&within(part));
        is_element_read(element) || {
            retain_readable(element, below, &is_element_read);
            is_element_read(element)
        }
    });
}

fn count_records<M: Message>(message: &mut M, lists: &[M::List]) -> u64 {
    let Some((list, below)) = lists.split_first() else { return 1 };
    let mut records = 0;
    message.retain_elements(list, &mut |element, _| {
        records += count_records(element, below);
        true
    });
    records
}

// --- [JSON]

impl Message for Value {
    type List = &'static str;

    fn decode(&self, signal: Signal) -> Result<Batch, Box<dyn Error + Send + Sync>> { Batch::decode(signal, Protocol::HttpJson, self.to_string().as_bytes()) }

    fn retain_elements(&mut self, list: &&'static str, keep: &mut dyn FnMut(&mut Self, &dyn Fn(&Self) -> Self) -> bool) {
        for (name, member) in self.as_object_mut().into_iter().flatten() {
            match member {
                Self::Array(items) if name == list => items.retain_mut(|item| keep(item, &|part| json!({ name: [part] }))),
                _ => member.retain_elements(list, &mut |item, within| keep(item, &|part| json!({ name: within(part) }))),
            }
        }
    }
}

fn without_lone_surrogates(text: &str) -> String {
    let replacement = |escape: &Captures<'_>| escape.get(1).map_or_else(|| escape.get_match().as_str().to_owned(), |_| r"\ufffd".to_owned());
    ESCAPES.replace_all(text, replacement).into_owned()
}

// --- [PROTOBUF]

impl Message for Vec<u8> {
    type List = &'static [u32];

    fn decode(&self, signal: Signal) -> Result<Batch, Box<dyn Error + Send + Sync>> { Batch::decode(signal, Protocol::HttpProtobuf, self) }

    fn retain_elements(&mut self, tags: &&'static [u32], keep: &mut dyn FnMut(&mut Self, &dyn Fn(&Self) -> Self) -> bool) {
        let fields = fields(self).filter_map(|(tag, field, content)| match content.filter(|_| tags.contains(&tag)) {
            Some(content) => {
                let mut element = content.to_vec();
                keep(&mut element, &|part| encode_field(tag, part)).then(|| encode_field(tag, &element))
            }
            None => Some(field.to_vec()),
        });
        *self = fields.collect::<Vec<_>>().concat();
    }
}

fn with_valid_text(message: &[u8], is_read: &dyn Fn(&[u8]) -> bool) -> Vec<u8> {
    let nested_message = encode_field(1000, &[0; 5]);
    let fields = fields(message).map(|(tag, field, content)| {
        let is_field_read = |part: &[u8]| is_read(&encode_field(tag, part));
        match content.filter(|_| !is_read(field)) {
            Some(content) if is_field_read(&nested_message) => encode_field(tag, &with_valid_text(content, &is_field_read)),
            Some(content) => encode_field(tag, String::from_utf8_lossy(content).as_bytes()),
            None => field.to_vec(),
        }
    });
    fields.collect::<Vec<_>>().concat()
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
