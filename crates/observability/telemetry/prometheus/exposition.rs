use core::iter;
use std::borrow::Cow;

use itertools::Itertools;
use prometheus_scraper::borrowed::MetricFamily;
use prometheus_scraper::owned::MetricType;
use prometheus_scraper::{Format, ParseError, TextFormat, parse_payload, text_parse_family};
use reqwest::header::HeaderValue;

use super::families::sample_suffixes;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exposition {
    Protobuf,
    OpenMetrics,
    Text,
}

const OFFERS: [(Exposition, &str); 5] = [
    (Exposition::Protobuf, "application/vnd.google.protobuf;proto=io.prometheus.client.MetricFamily;encoding=delimited"),
    (Exposition::OpenMetrics, "application/openmetrics-text;version=1.0.0"),
    (Exposition::OpenMetrics, "application/openmetrics-text;version=0.0.1"),
    (Exposition::Text, "text/plain;version=1.0.0"),
    (Exposition::Text, "text/plain;version=0.0.4"),
];

impl Exposition {
    // --- [NEGOTIATION]

    pub(super) fn accept(is_offered: impl Fn(Self) -> bool) -> String {
        let offers = OFFERS.iter().zip((2..OFFERS.len() + 2).rev()).filter(|((exposition, _), _)| is_offered(*exposition));
        let offers = offers.format_with(",", |((_, media), weight), out| out(&format_args!("{media};escaping=allow-utf-8;q=0.{weight},{media};q=0.{weight}")));
        format!("{offers},*/*;q=0.1")
    }

    #[must_use]
    pub fn announced(content_type: &HeaderValue) -> Option<Self> {
        let content_type = content_type.to_str().ok()?.to_ascii_lowercase();
        match content_type.split(';').next()?.trim() {
            "application/vnd.google.protobuf" => Some(Self::Protobuf),
            "application/openmetrics-text" => Some(Self::OpenMetrics),
            "text/plain" => Some(Self::Text),
            _ => None,
        }
    }

    #[must_use]
    pub fn guessed(exposition: &[u8]) -> Self { if exposition.trim_ascii_end().ends_with(b"# EOF") { Self::OpenMetrics } else { Self::Text } }

    // --- [DECODING]

    pub(super) fn families(self, exposition: &[u8]) -> Vec<Result<MetricFamily<'_>, ParseError>> {
        let dialect = match self {
            Self::Protobuf => return parse_payload(exposition, Format::Protobuf).collect(),
            Self::OpenMetrics => TextFormat::OpenMetrics,
            Self::Text => TextFormat::Prometheus,
        };
        split_families(exposition).map(|family| text_parse_family(str::from_utf8(family).map_err(ParseError::InvalidUtf8)?, dialect)).collect()
    }
}

struct Header<'text> {
    name: Cow<'text, str> = Cow::Borrowed(""),
    kind: MetricType = MetricType::Untyped,
    has_samples: bool = false,
}

impl<'text> Header<'text> {
    fn takes(&mut self, line: &'text [u8]) -> bool {
        let (line, is_first) = (str::from_utf8(line).unwrap_or_default().trim(), self.name.is_empty());
        match line.starts_with('#').then(|| text_parse_family(line, TextFormat::OpenMetrics)) {
            Some(Ok(MetricFamily { name, r#type: kind, .. })) if !name.is_empty() => {
                let is_own = is_first || !self.has_samples && self.name == name;
                (self.name, self.kind) = (name, if kind == MetricType::Untyped { self.kind } else { kind });
                is_own
            }
            Some(_) => true,
            None => {
                let name = sample_name(line);
                let is_own = is_first || name.is_empty() || name.strip_prefix(&*self.name).is_some_and(|suffix| sample_suffixes(self.kind).contains(&suffix));
                if is_first {
                    self.name = name;
                }
                self.has_samples = true;
                is_own
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn split_families(exposition: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = exposition;
    iter::from_fn(move || {
        let mut header = Header { .. };
        let own = rest.split_inclusive(|byte| *byte == b'\n').take_while(|line| header.takes(line));
        let (family, after) = rest.split_at(own.map(<[u8]>::len).sum());
        rest = after;
        (!family.is_empty()).then_some(family)
    })
}

fn sample_name(line: &str) -> Cow<'_, str> {
    let name = match line.split_once('"') {
        Some((opening, quoted)) if matches!(opening.trim_end(), "" | "{") => quoted.split('"').next(),
        _ => line.split([' ', '\t', '{']).next(),
    };
    let escaped = name.filter(|name| name.contains('\\')).and_then(|_| text_parse_family(line, TextFormat::OpenMetrics).ok());
    escaped.map_or_else(|| name.unwrap_or_default().into(), |family| family.name)
}
