use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::{env, io};

use percent_encoding::percent_decode_str;
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tonic::codec::CompressionEncoding;

use crate::signals::Signal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, strum::Display, strum::EnumString)]
#[strum(ascii_case_insensitive, parse_err_ty = SettingError, parse_err_fn = invalid)]
pub enum Protocol {
    #[strum(serialize = "grpc")]
    Grpc,
    #[default]
    #[strum(serialize = "http/protobuf")]
    HttpProtobuf,
    #[strum(serialize = "http/json")]
    HttpJson,
}

#[derive(Debug, Clone)]
pub struct Destination {
    pub endpoint: Url,
    pub protocol: Option<Protocol>,
}

#[derive(Debug, Clone, Default)]
pub struct Destinations {
    pub base: Option<Destination>,
    pub signals: BTreeMap<Signal, Destination>,
}

impl From<Destination> for Destinations {
    fn from(base: Destination) -> Self { Self { base: Some(base), signals: BTreeMap::new() } }
}

impl Destinations {
    pub fn variables(&self) -> impl Iterator<Item = (&'static str, String)> {
        let shared = self.base.as_ref().and_then(|base| base.protocol).unwrap_or_default();
        let base = [("OTEL_EXPORTER_OTLP_ENDPOINT", self.base.as_ref().map(|base| base.endpoint.to_string())), ("OTEL_EXPORTER_OTLP_PROTOCOL", Some(shared.to_string()))];
        let signals = self.signals.iter().flat_map(|(signal, target)| {
            let names = match signal {
                Signal::Metrics => ["OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL"],
                Signal::Logs => ["OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL"],
                Signal::Traces => ["OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL"],
            };
            names.into_iter().zip([Some(target.endpoint.to_string()), target.protocol.map(|value| value.to_string())])
        });
        base.into_iter().chain(signals).filter_map(|(name, value)| Some((name, value?)))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SettingError {
    #[error("unsupported value {0}")]
    Value(String),
    #[error("parse endpoint")]
    Url(#[from] url::ParseError),
    #[error("parse timeout in milliseconds")]
    Timeout(#[from] core::num::ParseIntError),
    #[error("parse gRPC endpoint")]
    Endpoint(#[from] tonic::transport::Error),
    #[error("read certificate or client identity")]
    File(#[from] io::Error),
}

#[derive(Clone)]
pub(super) struct Variables(BTreeMap<String, OsString>);

impl From<&Destinations> for Variables {
    fn from(destinations: &Destinations) -> Self { Self(destinations.variables().map(|(name, value)| (name.to_owned(), value.into())).collect()) }
}

impl Variables {
    pub(super) fn extend_from_env(&mut self) {
        self.0.extend(env::vars_os().filter_map(|(name, value)| {
            let name = name.into_string().ok()?;
            (name.starts_with("OTEL_EXPORTER_OTLP_") && !value.is_empty()).then_some((name, value))
        }));
    }

    pub(super) fn is_scoped(&self, signal: Signal, key: &str) -> bool { self.0.contains_key(&scoped(signal, key)) }

    pub(super) fn name(&self, signal: Signal, present: &str, key: &str) -> String { if self.is_scoped(signal, present) { scoped(signal, key) } else { format!("OTEL_EXPORTER_OTLP_{key}") } }

    pub(super) fn read<Value>(&self, signal: Signal, key: &str, parse: impl FnOnce(Option<&str>) -> Result<Value, SettingError>) -> Result<Value, (String, SettingError)> {
        let name = self.name(signal, key, key);
        let text = self.0.get(&name).map(|text| text.to_str().ok_or_else(|| invalid(&text.display().to_string()))).transpose();
        text.and_then(parse).map_err(|source| (name, source))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn scoped(signal: Signal, key: &str) -> String { format!("OTEL_EXPORTER_OTLP_{}_{key}", signal.to_string().to_ascii_uppercase()) }

pub(super) fn invalid(text: &str) -> SettingError { SettingError::Value(text.to_owned()) }

pub(super) fn timeout(text: Option<&str>) -> Result<Option<Duration>, SettingError> { Ok(text.map(str::parse).transpose()?.map(Duration::from_millis)) }

pub(super) fn compression(text: Option<&str>) -> Result<Option<CompressionEncoding>, SettingError> {
    match text.map(str::to_ascii_lowercase).as_deref() {
        None | Some("none") => Ok(None),
        Some("gzip") => Ok(Some(CompressionEncoding::Gzip)),
        Some(other) => Err(invalid(other)),
    }
}

pub(super) fn headers(text: Option<&str>) -> Result<HeaderMap, SettingError> {
    let header = |(key, value): (&str, &str)| {
        let mut value = HeaderValue::try_from(percent_decode_str(value.trim()).collect::<Vec<_>>()).ok()?;
        value.set_sensitive(true);
        Some((key.trim().parse::<HeaderName>().ok()?, value))
    };
    let pairs = text.unwrap_or_default().split(',').filter(|pair| !pair.trim().is_empty());
    pairs.map(|pair| pair.split_once('=').and_then(header).ok_or_else(|| invalid(pair.split('=').next().unwrap_or(pair)))).collect()
}
