use core::{error::Error, fmt, iter, str::FromStr, time::Duration};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;

use percent_encoding::{percent_decode_str, percent_encode};
use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, TE, USER_AGENT};
use reqwest::{Certificate, Client, ClientBuilder, Identity, Url, redirect::Policy};

use super::{DeliveryError, Destinations, Route};
use crate::signals::attributes::RESERVED;
use crate::{Protocol, Signal, protocol::is_loopback};

// --- [VALUES] --------------------------------------------------------------------------

const PREFIX: &str = "OTEL_EXPORTER_OTLP_";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, strum::EnumString)]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
enum Setting {
    Endpoint,
    Protocol,
    Insecure,
    Headers,
    Timeout,
    Compression,
    Certificate,
    ClientCertificate,
    ClientKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Variable {
    signal: Option<Signal>,
    setting: Setting,
}

impl fmt::Display for Variable {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(PREFIX)?;
        self.signal.iter().try_for_each(|signal| write!(out, "{}_", signal.to_string().to_ascii_uppercase()))?;
        write!(out, "{}", self.setting)
    }
}

impl FromStr for Variable {
    type Err = strum::ParseError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let name = name.strip_prefix(PREFIX).ok_or(strum::ParseError::VariantNotFound)?;
        let scoped = name.split_once('_').and_then(|(signal, setting)| Some((Some(signal.to_ascii_lowercase().parse().ok()?), setting)));
        let (signal, setting) = scoped.unwrap_or((None, name));
        Ok(Self { signal, setting: setting.parse()? })
    }
}

pub(super) struct Settings(BTreeMap<Variable, OsString>);

impl Settings {
    pub(super) fn new(environment: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        Self(environment.into_iter().filter(|(_, value)| !value.is_empty()).filter_map(|(name, value)| Some((name.to_str()?.parse().ok()?, value))).collect())
    }

    fn find(&self, signal: Signal, setting: Setting) -> Option<(&Variable, &OsString)> { [Some(signal), None].into_iter().find_map(|signal| self.0.get_key_value(&Variable { signal, setting })) }

    fn read<T>(&self, signal: Signal, setting: Setting, parse: impl FnOnce(Option<&str>) -> Result<T, Box<dyn Error + Send + Sync>>) -> Result<T, DeliveryError> {
        let (variable, value) = self.find(signal, setting).unzip();
        let text = value.map(|value| value.to_str().ok_or("the value is not Unicode")).transpose();
        text.map_err(Into::into).and_then(parse).map_err(|source| DeliveryError::Setting { name: variable.unwrap_or(&Variable { signal: None, setting }).to_string(), source })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Destinations {
    pub fn variables(&self) -> impl Iterator<Item = (String, String)> {
        let base = self.base.iter().map(|base| (None, base.endpoint.as_str().trim_end_matches('/'), Some(base.protocol.unwrap_or_default())));
        let targets = base.chain(self.signals.iter().map(|(&signal, target)| (Some(signal), target.endpoint.as_str(), target.protocol)));
        let addresses = targets.flat_map(|(signal, endpoint, protocol)| {
            let protocol = protocol.map(|protocol| (Variable { signal, setting: Setting::Protocol }, protocol.to_string()));
            iter::once((Variable { signal, setting: Setting::Endpoint }, endpoint.to_owned())).chain(protocol)
        });
        let headers = self.headers.iter().map(|(name, value)| format!("{name}={}", percent_encode(value.as_bytes(), RESERVED))).collect::<Vec<_>>().join(",");
        let headers = Some((Variable { signal: None, setting: Setting::Headers }, headers)).filter(|(_, headers)| !headers.is_empty());
        addresses.chain(headers).map(|(variable, value)| (variable.to_string(), value))
    }
}

impl Route {
    pub(super) fn new(signal: Signal, destinations: &Destinations, settings: &Settings, clients: &mut HashMap<(bool, String, [Option<OsString>; 3]), Client>) -> Result<Self, DeliveryError> {
        let (protocol, endpoint) = address(signal, destinations, settings)?;
        let files = [Setting::Certificate, Setting::ClientCertificate, Setting::ClientKey].map(|setting| settings.find(signal, setting).map(|(_, file)| file.clone()));
        let client = match clients.entry((protocol == Protocol::Grpc, endpoint.origin().ascii_serialization(), files)) {
            Entry::Occupied(shared) => shared.get().clone(),
            Entry::Vacant(missing) => missing.insert(connect(signal, settings, protocol, &endpoint)?).clone(),
        };
        let is_compressed = settings.read(signal, Setting::Compression, |text| match text.map(str::to_ascii_lowercase).as_deref() {
            None | Some("none") => Ok(false),
            Some("gzip") => Ok(true),
            Some(other) => Err(unsupported(other)),
        })?;
        let timeout = settings.read(signal, Setting::Timeout, |text| Ok(text.map_or(Ok(destinations.timeout), |millis| millis.parse::<u64>().map(Duration::from_millis))?))?;
        let mut headers = HeaderMap::from_iter([(USER_AGENT, HeaderValue::from_static(concat!(env!("CARGO_PKG_NAME"), "-rust/", env!("CARGO_PKG_VERSION"))))]);
        headers.extend(settings.read(signal, Setting::Headers, |text| header_list(text.unwrap_or_default()))?);
        let mut declared = destinations.headers.clone();
        declared.values_mut().for_each(|value| value.set_sensitive(true));
        headers.extend(declared);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(protocol.content_type()));
        let encoding = if protocol == Protocol::Grpc {
            headers.insert(TE, HeaderValue::from_static("trailers"));
            headers.insert("grpc-accept-encoding", HeaderValue::from_static("gzip"));
            HeaderName::from_static("grpc-encoding")
        } else {
            CONTENT_ENCODING
        };
        headers.extend(is_compressed.then(|| (encoding, HeaderValue::from_static("gzip"))));
        Ok(Self {
            client,
            endpoint,
            protocol,
            headers,
            timeout: if timeout.is_zero() { Duration::MAX } else { timeout },
            request_bytes: destinations.request_bytes.get(),
            response_bytes: destinations.response_bytes.get(),
            is_compressed,
            identify_batches: destinations.identify_batches,
        })
    }
}

fn address(signal: Signal, Destinations { base, signals, .. }: &Destinations, settings: &Settings) -> Result<(Protocol, Url), DeliveryError> {
    let own = signals.get(&signal);
    let declared = own.and_then(|target| target.protocol).or_else(|| base.as_ref().map(|base| base.protocol.unwrap_or_default()));
    let configured = || settings.read(signal, Setting::Protocol, |text| text.map_or(Ok(Protocol::default()), |text| text.parse().map_err(|_| unsupported(text))));
    let protocol = declared.map_or_else(configured, Ok)?;
    let standard = match protocol {
        Protocol::Grpc => "http://localhost:4317",
        Protocol::HttpProtobuf | Protocol::HttpJson => "http://localhost:4318",
    };
    let is_insecure = settings.read(signal, Setting::Insecure, |text| Ok(text.is_some_and(|text| text.eq_ignore_ascii_case("true"))))?;
    let inherited = || {
        settings.read(signal, Setting::Endpoint, |text| match (text.unwrap_or(standard), protocol) {
            (text, Protocol::Grpc) if !text.contains("://") => Ok(format!("{}://{text}", if is_insecure { "http" } else { "https" }).parse::<Url>()?),
            (text, _) => Ok(text.parse()?),
        })
    };
    let (scope, mut endpoint) = match (own, base) {
        (Some(target), _) => (Some(signal), target.endpoint.clone()),
        (None, Some(target)) => (None, target.endpoint.clone()),
        (None, None) => (settings.find(signal, Setting::Endpoint).and_then(|(variable, _)| variable.signal), inherited()?),
    };
    let refused = || DeliveryError::Setting { name: Variable { signal: scope, setting: Setting::Endpoint }.to_string(), source: unsupported(endpoint.scheme()) };
    matches!(endpoint.scheme(), "http" | "https").ok_or_else(refused)?;
    let path = match (protocol, scope) {
        (Protocol::Grpc, _) => Some(signal.grpc_path().to_owned()),
        (Protocol::HttpProtobuf | Protocol::HttpJson, None) => Some(format!("/v1/{signal}")),
        (Protocol::HttpProtobuf | Protocol::HttpJson, Some(_)) => None,
    };
    if let Some(path) = path {
        endpoint.set_path(&format!("{}{path}", endpoint.path().trim_end_matches('/')));
    }
    Ok((protocol, endpoint))
}

fn connect(signal: Signal, settings: &Settings, protocol: Protocol, endpoint: &Url) -> Result<Client, DeliveryError> {
    let authority = settings.read(signal, Setting::Certificate, |stated| match stated.map(fs_err::read).transpose()? {
        None => Ok(Vec::new()),
        Some(pem) => Some(Certificate::from_pem_bundle(&pem)?).filter(|certificates| !certificates.is_empty()).ok_or_else(|| "the file holds no certificate".into()),
    })?;
    let key = settings.read(signal, Setting::ClientKey, |stated| Ok(stated.map(fs_err::read).transpose()?))?;
    let identity = settings.read(signal, Setting::ClientCertificate, |stated| match (stated, key) {
        (None, None) => Ok(None),
        (Some(certificate), Some(key)) => Ok(Some(Identity::from_pem(&[fs_err::read(certificate)?, key].join(&b'\n'))?)),
        (Some(_), None) | (None, Some(_)) => Err("a client certificate and its key are stated together".into()),
    })?;
    let is_near = is_loopback(endpoint);
    let client = || {
        let client = identity.iter().cloned().fold(Client::builder().redirect(Policy::none()), ClientBuilder::identity);
        let client = if protocol == Protocol::Grpc { client.http2_prior_knowledge() } else { client };
        if is_near { client.no_proxy() } else { client }
    };
    let trusting = || client().tls_certs_merge(authority.iter().cloned()).build();
    Ok(match (is_near, endpoint.scheme()) {
        (true, "http") => client().tls_certs_only([]).build(),
        (false, "http") => trusting().or_else(|_| client().tls_certs_only(authority.iter().cloned()).build()),
        _ => trusting(),
    }?)
}

fn unsupported(text: &str) -> Box<dyn Error + Send + Sync> { format!("unsupported value {text}").into() }

fn header_list(text: &str) -> Result<HeaderMap, Box<dyn Error + Send + Sync>> {
    let header = |(key, value): (&str, &str)| {
        let mut value = HeaderValue::try_from(percent_decode_str(value.trim()).collect::<Vec<_>>()).ok()?;
        value.set_sensitive(true);
        Some((key.trim().parse::<HeaderName>().ok()?, value))
    };
    let pairs = text.split(',').filter(|pair| !pair.trim().is_empty());
    pairs.map(|pair| pair.split_once('=').and_then(header).ok_or_else(|| "expected headers written as name=value".into())).collect()
}
