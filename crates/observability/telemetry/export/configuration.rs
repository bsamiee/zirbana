use core::{error::Error, iter, time::Duration};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;

use percent_encoding::{percent_decode_str, percent_encode};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, TE, USER_AGENT};
use reqwest::{Certificate, Client, ClientBuilder, Identity, Url, redirect::Policy};
use strum::VariantArray;

use super::requests::Route;
use super::{DeliveryError, Destination, Destinations};
use crate::signals::attributes::RESERVED;
use crate::{Protocol, Signal, protocol::is_loopback};

// --- [VALUES] --------------------------------------------------------------------------

pub const VARIABLE_PREFIX: &str = "OTEL_EXPORTER_OTLP_";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, strum::Display)]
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

impl Setting {
    fn variable(self, signal: Option<Signal>) -> String {
        let scope = signal.map_or_default(|signal| format!("{signal}_").to_ascii_uppercase());
        format!("{VARIABLE_PREFIX}{scope}{self}")
    }
}

pub(super) struct Settings(BTreeMap<String, OsString>);

impl Settings {
    pub(super) fn new(destinations: &Destinations, environment: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        let is_replaced = |name: &str| destinations.base.is_some() && [Setting::Endpoint, Setting::Protocol].iter().any(|setting| name.ends_with(&setting.to_string()));
        let stated = environment.into_iter().filter(|(_, value)| !value.is_empty()).filter_map(|(name, value)| Some((name.into_string().ok()?, value)));
        let inherited = stated.filter(|(name, _)| name.starts_with(VARIABLE_PREFIX) && !is_replaced(name));
        Self(inherited.chain(destinations.addresses().map(|(name, value)| (name, value.into()))).collect())
    }

    fn find(&self, signal: Signal, setting: Setting) -> Option<(String, &OsString)> {
        let mut names = [Some(signal), None].map(|signal| setting.variable(signal)).into_iter();
        names.find_map(|name| self.0.get(&name).map(|value| (name, value)))
    }

    fn read<T>(&self, signal: Signal, setting: Setting, parse: impl FnOnce(Option<&str>) -> Result<T, Box<dyn Error + Send + Sync>>) -> Result<T, DeliveryError> {
        let (name, value) = self.find(signal, setting).unzip();
        let text = value.map(|value| value.to_str().ok_or("the value is not Unicode")).transpose();
        text.map_err(Into::into).and_then(parse).map_err(|source| DeliveryError::Setting { name: name.unwrap_or_else(|| setting.variable(None)), source })
    }

    fn endpoint(&self, signal: Signal, protocol: Protocol) -> Result<Url, DeliveryError> {
        let is_insecure = self.read(signal, Setting::Insecure, |text| Ok(text.is_some_and(|text| text.eq_ignore_ascii_case("true"))))?;
        let mut endpoint = self.read(signal, Setting::Endpoint, |text| {
            let endpoint = match (text, protocol) {
                (None, _) => format!("http://localhost:{}", protocol.port()).parse::<Url>()?,
                (Some(text), Protocol::Grpc) if !text.contains("://") => format!("{}://{text}", if is_insecure { "http" } else { "https" }).parse()?,
                (Some(text), _) => text.parse()?,
            };
            matches!(endpoint.scheme(), "http" | "https").ok_or_else(|| unsupported(endpoint.scheme())).map(|()| endpoint)
        })?;
        if protocol == Protocol::Grpc || !self.0.contains_key(&Setting::Endpoint.variable(Some(signal))) {
            endpoint.set_path(&format!("{}{}", endpoint.path().trim_end_matches('/'), protocol.path(signal)));
        }
        Ok(endpoint)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Destinations {
    pub fn beside<'name>(receiver: Url, variables: impl IntoIterator<Item = &'name str>) -> Self {
        let named = variables.into_iter().collect::<BTreeSet<_>>();
        let is_unnamed = |signal| !named.contains(Setting::Endpoint.variable(signal).as_str());
        let unnamed = Signal::VARIANTS.iter().copied().filter(|signal| is_unnamed(None) && is_unnamed(Some(*signal))).collect::<Vec<_>>();
        if unnamed.len() == Signal::VARIANTS.len() {
            return Destination { endpoint: receiver, protocol: None }.into();
        }
        let signals = unnamed.into_iter().map(|signal| {
            let (mut endpoint, protocol) = (receiver.clone(), Protocol::default());
            endpoint.set_path(&protocol.path(signal));
            (signal, Destination { endpoint, protocol: Some(protocol) })
        });
        Self { signals: signals.collect(), ..Self::default() }
    }

    pub fn variables(&self) -> impl Iterator<Item = (String, String)> {
        let headers = self.headers.iter().map(|(name, value)| format!("{name}={}", percent_encode(value.as_bytes(), RESERVED))).collect::<Vec<_>>().join(",");
        self.addresses().chain(Some((Setting::Headers.variable(None), headers)).filter(|(_, headers)| !headers.is_empty()))
    }

    fn addresses(&self) -> impl Iterator<Item = (String, String)> {
        let base = self.base.iter().map(|base| (None, base.endpoint.as_str().trim_end_matches('/'), Some(base.protocol.unwrap_or_default())));
        let targets = base.chain(self.signals.iter().map(|(&signal, target)| (Some(signal), target.endpoint.as_str(), target.protocol)));
        targets.flat_map(|(signal, endpoint, protocol)| {
            let protocol = protocol.map(|protocol| (Setting::Protocol.variable(signal), protocol.to_string()));
            iter::once((Setting::Endpoint.variable(signal), endpoint.to_owned())).chain(protocol)
        })
    }
}

impl Route {
    pub(super) fn new(signal: Signal, destinations: &Destinations, settings: &Settings, clients: &mut HashMap<(bool, String, [Option<OsString>; 3]), Client>) -> Result<Self, DeliveryError> {
        let protocol = settings.read(signal, Setting::Protocol, |text| text.map_or(Ok(Protocol::default()), |text| text.parse().map_err(|_| unsupported(text))))?;
        let endpoint = settings.endpoint(signal, protocol)?;
        let files = [Setting::Certificate, Setting::ClientCertificate, Setting::ClientKey].map(|setting| settings.find(signal, setting).map(|(_, file)| file.clone()));
        let client = match clients.entry((protocol == Protocol::Grpc, endpoint.origin().ascii_serialization(), files)) {
            Entry::Occupied(entry) => entry.get().clone(),
            Entry::Vacant(entry) => entry.insert(connect(signal, settings, protocol, &endpoint)?).clone(),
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
        if protocol == Protocol::Grpc {
            headers.insert(TE, HeaderValue::from_static("trailers"));
            headers.insert("grpc-accept-encoding", HeaderValue::from_static("gzip"));
        }
        headers.extend(is_compressed.then(|| (protocol.encoding(), HeaderValue::from_static("gzip"))));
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

fn connect(signal: Signal, settings: &Settings, protocol: Protocol, endpoint: &Url) -> Result<Client, DeliveryError> {
    let authority = settings.read(signal, Setting::Certificate, |file| match file.map(fs_err::read).transpose()? {
        None => Ok(Vec::new()),
        Some(pem) => Some(Certificate::from_pem_bundle(&pem)?).filter(|certificates| !certificates.is_empty()).ok_or_else(|| "the file holds no certificate".into()),
    })?;
    let key = settings.read(signal, Setting::ClientKey, |file| Ok(file.map(fs_err::read).transpose()?))?;
    let identity = settings.read(signal, Setting::ClientCertificate, |file| match (file, key) {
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
    let trusting = client().tls_certs_merge(authority.iter().cloned()).build();
    Ok(if endpoint.scheme() == "http" { trusting.or_else(|_| client().tls_certs_only(authority).build()) } else { trusting }?)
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
