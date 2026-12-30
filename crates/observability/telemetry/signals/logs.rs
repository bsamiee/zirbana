use core::iter;

use hex::FromHex;
use jiff::Timestamp;
#[cfg(feature = "storage")]
use opentelemetry_proto::tonic::common::v1::any_value;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use opentelemetry_proto::transform::common::tonic::Attributes;
use opentelemetry_semantic_conventions::attribute::{EXCEPTION_MESSAGE, EXCEPTION_STACKTRACE, EXCEPTION_TYPE, LOG_IOSTREAM};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use strum::VariantArray;

use super::attributes::key_value;
use super::unix_nanos;
#[cfg(feature = "storage")]
use super::{attributes::text, stack_traces::goes_on};
use crate::protocol::encoding::read_json;

// --- [VALUES] --------------------------------------------------------------------------

const LEVELS: &[&str] = &["/severity", "/severity_text", "/severity_number", "/level", "/levelname", "/lvl", "/log.level", "/log/level", "/LogLevel", "/@l"];
const MESSAGES: &[&str] = &["/message", "/msg", "/fields/message", "/event", "/Message", "/@m", "/@mt", "/body"];
const TRACES: &[&str] = &["/trace_id", "/traceId", "/trace.id", "/trace/id", "/otelTraceID", "/TraceId", "/Scopes/0/TraceId", "/@tr"];
const SPANS: &[&str] = &["/span_id", "/spanId", "/span.id", "/span/id", "/otelSpanID", "/SpanId", "/Scopes/0/SpanId", "/@sp"];
const EXCEPTIONS: [(&str, &[&str]); 3] = [
    (EXCEPTION_TYPE, &["/err/type", "/error/type", "/exception/type", "/error.type"]),
    (EXCEPTION_MESSAGE, &["/err/message", "/error/message", "/exception/message", "/error.message"]),
    (EXCEPTION_STACKTRACE, &["/err/stack", "/error/stack", "/error/stack_trace", "/exception/stacktrace", "/error.stack_trace", "/exception", "/stack", "/Exception", "/@x"]),
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display, strum::EnumString, strum::IntoStaticStr, strum::VariantArray)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "LogSeverity"))]
#[serde(rename_all = "lowercase")]
#[strum(ascii_case_insensitive)]
pub enum Severity {
    #[strum(to_string = "trace", serialize = "trce", serialize = "verbose")]
    Trace = 1,
    #[strum(to_string = "debug", serialize = "dbug")]
    Debug = 5,
    #[strum(to_string = "info", serialize = "information", serialize = "log", serialize = "notice")]
    Info = 9,
    #[strum(to_string = "warn", serialize = "warning")]
    Warn = 13,
    #[strum(to_string = "error", serialize = "err", serialize = "fail")]
    Error = 17,
    #[strum(to_string = "fatal", serialize = "critical", serialize = "crit", serialize = "alert", serialize = "emerg", serialize = "emergency", serialize = "panic")]
    Fatal = 21,
}

impl Severity {
    fn read(level: &Value) -> Option<Self> {
        match level {
            Value::String(name) => name.parse().ok(),
            Value::Number(rank) => match rank.as_i64()? {
                pino @ (10 | 20 | 30 | 40 | 50 | 60) => Self::VARIANTS.get(usize::try_from(pino / 10).ok()?.checked_sub(1)?).copied(),
                number @ 1..=24 => Self::VARIANTS.iter().rfind(|severity| **severity as i64 <= number).copied(),
                _ => None,
            },
            Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => None,
        }
    }

    fn of_line(line: &str) -> Option<Self> {
        let mut words = line.split(|character: char| character.is_whitespace() || "[|<(".contains(character)).filter(|word| !word.is_empty()).take(10);
        words.find_map(|word| {
            let keyed = ["level=", "lvl=", "severity="].iter().find_map(|key| word.strip_prefix(key));
            let word = keyed.map_or(word, |value| value.trim_matches('"'));
            let (name, rest) = word.split_at(word.find(|character: char| !character.is_ascii_alphabetic()).unwrap_or(word.len()));
            let is_marked = keyed.is_some() || rest.starts_with([':', ']', '>']);
            let level = name.parse::<Self>().ok().filter(|_| is_marked || name.chars().all(|character| character.is_ascii_uppercase()));
            level.or_else(|| (is_marked && name.ends_with("Warning")).then_some(Self::Warn))
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum OutputStream {
    Stdout,
    Stderr,
}

impl From<OutputStream> for Severity {
    fn from(stream: OutputStream) -> Self {
        match stream {
            OutputStream::Stdout => Self::Info,
            OutputStream::Stderr => Self::Error,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn log_record(at: Timestamp, severity: SeverityNumber, event: &str, body: String, attributes: impl IntoIterator<Item = opentelemetry::KeyValue>) -> LogRecord {
    LogRecord {
        time_unix_nano: unix_nanos(at),
        severity_number: severity.into(),
        severity_text: severity.as_str_name().trim_start_matches("SEVERITY_NUMBER_").trim_start_matches("UNSPECIFIED").to_owned(),
        event_name: event.to_owned(),
        body: Some(opentelemetry::Value::from(body).into()),
        attributes: Attributes::from(attributes).0,
        ..LogRecord::default()
    }
}

#[must_use]
pub fn output_record(at: Timestamp, stream: OutputStream, line: &str) -> LogRecord {
    let plain = uncolored(line);
    let document = Some(plain.trim()).filter(|line| line.starts_with('{')).and_then(|line| read_json::<Value>(line.as_bytes()).ok()).unwrap_or_default();
    let find = |names: &[&str]| names.iter().find_map(|name| document.pointer(name));
    let severity = if document.is_null() { Severity::of_line(&plain) } else { find(LEVELS).and_then(Severity::read) };
    let severity = severity.and_then(|severity| SeverityNumber::try_from(severity as i32).ok()).unwrap_or_default();
    let body = find(MESSAGES).and_then(Value::as_str).unwrap_or(line).to_owned();
    let trace_id = find(TRACES).and_then(|id| <[u8; 16]>::from_hex(id.as_str()?).ok()).map_or_default(Vec::from);
    let span_id = find(SPANS).and_then(|id| <[u8; 8]>::from_hex(id.as_str()?).ok()).map_or_default(Vec::from);
    let exception = EXCEPTIONS.into_iter().filter_map(|(key, names)| Some((key, names.iter().find_map(|name| document.pointer(name)?.as_str())?)));
    let exception = exception.map(|(key, value)| opentelemetry::KeyValue::new(key, value.to_owned()));
    let conventional = Attributes::from(iter::once(opentelemetry::KeyValue::new(LOG_IOSTREAM, <&str>::from(stream))).chain(exception));
    let members = if let Value::Object(members) = document { members } else { Map::new() };
    let is_read = |key: &str| [LEVELS, MESSAGES, TRACES, SPANS].into_iter().flatten().any(|name| name.strip_prefix('/') == Some(key));
    let attributes = conventional.0.into_iter().chain(members.into_iter().filter(|(key, _)| !is_read(key)).map(key_value)).collect();
    LogRecord { attributes, trace_id, span_id, ..log_record(at, severity, "", body, []) }
}

#[cfg(feature = "storage")]
pub(crate) fn with_severity(record: LogRecord) -> LogRecord {
    let stream = text(&record.attributes, LOG_IOSTREAM).and_then(|name| name.parse::<OutputStream>().ok());
    match (record.severity_number(), stream) {
        (SeverityNumber::Unspecified, Some(stream)) => LogRecord { severity_number: Severity::from(stream) as i32, ..record },
        _ => record,
    }
}

#[cfg(feature = "storage")]
pub(crate) fn append(record: &mut LogRecord, next: &LogRecord) -> bool {
    let body = record.body.as_mut().and_then(|body| body.value.as_mut());
    let (Some(any_value::Value::StringValue(text)), Some(any_value::Value::StringValue(line))) = (body, next.body.as_ref().and_then(|body| body.value.as_ref())) else { return false };
    let is_joined = goes_on(record.severity_number, text, line);
    if is_joined && !line.trim().is_empty() {
        text.push('\n');
        text.push_str(line);
    }
    is_joined
}

fn uncolored(line: &str) -> String {
    let mut parts = line.split("\u{1b}[");
    let first = parts.next().unwrap_or_default();
    iter::once(first).chain(parts.map(|part| part.split_once(char::is_alphabetic).map_or("", |(_, text)| text))).collect()
}
