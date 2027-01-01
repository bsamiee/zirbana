use core::iter;
use std::borrow::Cow;

use itertools::Itertools;
use prometheus_scraper::borrowed::MetricFamily;
use prometheus_scraper::owned::MetricType;
use prometheus_scraper::{Format, ParseError, TextFormat, parse_payload, text_parse_family};
use reqwest::header::HeaderValue;

use super::families::conventions;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const OFFERS: [(Format, &str); 5] = [
    (Format::Protobuf, "application/vnd.google.protobuf;proto=io.prometheus.client.MetricFamily;encoding=delimited"),
    (Format::Text(TextFormat::OpenMetrics), "application/openmetrics-text;version=1.0.0"),
    (Format::Text(TextFormat::OpenMetrics), "application/openmetrics-text;version=0.0.1"),
    (Format::Text(TextFormat::Prometheus), "text/plain;version=1.0.0"),
    (Format::Text(TextFormat::Prometheus), "text/plain;version=0.0.4"),
];

// --- [TYPES] ---------------------------------------------------------------------------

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
                let is_own = is_first || name.is_empty() || name.strip_prefix(&*self.name).is_some_and(|suffix| conventions(self.kind).1.contains(&suffix));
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

// --- [NEGOTIATION]

pub fn announced(content_type: &HeaderValue) -> Option<Format> {
    let stated = content_type.to_str().ok()?.split(';').next()?.trim();
    let is_stated = |media: &str| media.split(';').next().is_some_and(|media| media.eq_ignore_ascii_case(stated));
    OFFERS.iter().find(|(_, media)| is_stated(media)).map(|(format, _)| *format)
}

pub(super) fn accept(offers: &[(Format, &str)]) -> String {
    let offers = offers.iter().zip((2..offers.len() + 2).rev());
    let offers = offers.format_with(",", |((_, media), weight), out| out(&format_args!("{media};escaping=allow-utf-8;q=0.{weight},{media};q=0.{weight}")));
    format!("{offers},*/*;q=0.1")
}

// --- [DECODING]

pub(super) fn families(exposition: &[u8], format: Format) -> Vec<Result<MetricFamily<'_>, ParseError>> {
    let Format::Text(dialect) = format else { return parse_payload(exposition, format).collect() };
    split_families(exposition).map(|family| text_parse_family(str::from_utf8(family).map_err(ParseError::InvalidUtf8)?, dialect)).collect()
}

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
