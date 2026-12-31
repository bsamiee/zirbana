use core::{iter, time::Duration};
use std::collections::BTreeMap;

use hex::FromHex;
use itertools::{Itertools, chain};
use jiff::Timestamp;
use secrecy::SecretSlice;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use serde_path_to_error::Track;
use url::Host;
use zirbana_certificates::Domain;

use super::RouteError;
use super::health::{Check, Probe};
use super::routes::{Backend, Endpoint, Http, Route, Routes};
use super::startup::Tls;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FILES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Marker {
    Routes(Routes),
    Certificate { name: Option<String>, fingerprint: String, chain: String },
    Order { host: Domain, at: Option<Timestamp> },
    Unreadable,
}

impl Marker {
    pub(super) const fn routes(&self) -> Option<&Routes> { if let Self::Routes(routes) = self { Some(routes) } else { None } }
}

#[derive(Debug)]
pub(super) struct File {
    pub(super) contents: SecretSlice<u8>,
    pub(super) marker: Marker,
}

impl File {
    pub(super) fn new(name: &str, marker: Marker, contents: impl Serialize) -> Self {
        #[derive(Serialize)]
        struct Marked<T> {
            #[serde(flatten)]
            contents: T,
            udp: Value,
        }
        let udp = json!({ "services": { name: { "loadBalancer": { "servers": [{ "address": json!(marker).to_string() }] } } } });
        Self { contents: json!(Marked { contents, udp }).to_string().replace("{{", r"{\u007b").into_bytes().into(), marker }
    }
}

// --- [DOCUMENTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Configuration {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) http: BTreeMap<String, BTreeMap<String, Value>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) tcp: BTreeMap<String, BTreeMap<String, Value>>,
}

impl Configuration {
    pub(super) fn elements(&self) -> impl Iterator<Item = ((&str, &str), &Value)> {
        iter::chain(&self.http, &self.tcp).flat_map(|(section, elements)| elements.iter().map(move |(name, element)| ((section.as_str(), name.as_str()), element)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTES]

impl Routes {
    pub fn configuration(&self) -> Configuration {
        let [http, tcp] = <[Vec<_>; 2]>::from(self.iter().partition(|(_, route)| route.http.is_some())).map(|routes| {
            let elements = routes.into_iter().flat_map(|(name, route)| route.elements(name)).map(|(section, name, element)| (section.to_owned(), (name, element)));
            elements.into_grouping_map().collect::<BTreeMap<_, _>>().into_iter().collect()
        });
        Configuration { http, tcp }
    }

    pub(super) fn file(&self, name: &str) -> File { File::new(name, Marker::Routes(self.clone()), self.configuration()) }

    pub fn render(&self, file: &str) -> SecretSlice<u8> { self.file(file).contents }
}

impl Route {
    fn elements(&self, name: &str) -> Vec<(&'static str, String, Value)> {
        let dial = self.backends().filter_map(|backend| backend.probe.as_ref()).map(|probe| probe.timeout).max().map(nanoseconds);
        let (rule, priority, middlewares, transport) = match &self.http {
            Some(http) => {
                let (rule, priority) = self.matcher(http);
                let answer = http.response_timeout.filter(|limit| !limit.is_zero() && i64::try_from(limit.as_nanos()).is_ok()).map(nanoseconds);
                let timeouts = json!({ "dialTimeout": dial, "responseHeaderTimeout": answer, "idleConnTimeout": "1s" });
                (rule, priority, self.middlewares(name, http), json!({ "maxIdleConnsPerHost": u16::MAX, "forwardingTimeouts": timeouts }))
            }
            None => (r#"HostSNI("*")"#.to_owned(), 1, Vec::new(), json!({ "dialTimeout": dial, "terminationDelay": "-1ns" })),
        };
        let secured = || Some(json!({}));
        let sides = match self.entry_point.tls {
            Tls::Disabled | Tls::Redirect { .. } => vec![("", None)],
            Tls::Optional => vec![("", None), ("/tls", secured())],
            Tls::Terminated => vec![("", secured())],
        };
        let applied = (!middlewares.is_empty()).then(|| middlewares.iter().map(|(name, _)| format!("{name}@file")).collect::<Vec<_>>());
        let unlimited = self.http.as_ref().map(|_| json!({ "readTimeout": "0s" }));
        let routers = sides.into_iter().map(|(suffix, tls)| {
            let router = json!({
                "entryPoints": [self.entry_point.name],
                "rule": rule,
                "priority": priority,
                "middlewares": applied,
                "service": format!("{name}@file"),
                "respondingTimeouts": unlimited,
                "tls": tls,
            });
            ("routers", format!("{name}{suffix}"), router)
        });
        let named = |section: &'static str| move |(name, element): (String, Value)| (section, name, element);
        chain!(routers, middlewares.into_iter().map(named("middlewares")), self.services(name).into_iter().map(named("services")), [("serversTransports", name.to_owned(), transport)]).collect()
    }

    fn middlewares(&self, name: &str, http: &Http) -> Vec<(String, Value)> {
        let removed = self.entry_point.removed_headers.iter().map(|header| (header, "")).collect::<BTreeMap<_, _>>();
        let stated = http.request_headers.iter().map(|(header, value)| (header, value.as_deref().unwrap_or_default())).collect::<BTreeMap<_, _>>();
        let headers = [("removed", removed), ("headers", stated)].into_iter().filter(|(_, headers)| !headers.is_empty());
        let headers = headers.map(|(kind, headers)| (format!("{name}/{kind}"), json!({ "headers": { "customRequestHeaders": headers } })));
        let attempts = self.backends().count();
        headers.chain((attempts > 1).then(|| (format!("{name}/retry"), json!({ "retry": { "attempts": attempts } })))).collect()
    }

    fn matcher(&self, http: &Http) -> (String, usize) {
        let (path, host, methods) = (http.prefix(), http.host.as_deref().map(normalize_hostname), http.methods.as_slice());
        let prefix = normalize_path(path);
        let specificity = host.as_deref().map_or(0, |name| 2 * name.trim_start_matches('*').len() + usize::from(name.starts_with("*.")));
        let matchers = [
            host.as_deref().map(host_rule),
            (path != "/" || host.is_none() && methods.is_empty()).then(|| path_rule(&prefix)),
            (!methods.is_empty()).then(|| format!("({})", methods.iter().map(|method| format!("Method({})", literal(method.as_str().as_bytes()))).join(" || "))),
            self.entry_point.requires_proxy.then(|| "(HeaderRegexp(`X-Forwarded-For`, `.`) || Header(`X-Forwarded-Proto`, `https`))".to_owned()),
        ];
        (matchers.iter().flatten().join(" && "), 2 * ((specificity << 20) + prefix.len()) + usize::from(!methods.is_empty()))
    }

    // --- [SERVICES]

    fn services(&self, name: &str) -> Vec<(String, Value)> {
        let led = self.revisions.iter().filter(|(_, revision)| !revision.backends.is_empty());
        let common = led.clone().map(|(_, revision)| revision.backends.len()).product::<usize>();
        let balancers = led.flat_map(|(label, revision)| {
            let backends = revision.backends.iter().sorted_by_key(|backend| (!backend.is_silent, &backend.probe)).collect::<Vec<_>>();
            let weight = revision.weight.get() as usize * (common / backends.len());
            let groups = backends.chunk_by(|one, other| (one.is_silent, &one.probe) == (other.is_silent, &other.probe)).enumerate().map(|(index, group)| {
                let (service, servers) = (format!("{name}/{index}/{label}"), group.iter().map(|backend| self.server(backend)).collect::<Vec<_>>());
                let health = group.first().and_then(|backend| self.health(backend));
                let balancer = json!({ "loadBalancer": { "servers": servers, "serversTransport": format!("{name}@file"), "healthCheck": health } });
                (json!({ "name": format!("{service}@file"), "weight": weight * group.len() }), (service, balancer))
            });
            groups.collect::<Vec<_>>()
        });
        let (weighted, balancers): (Vec<_>, Vec<_>) = balancers.unzip();
        let is_watched = self.backends().all(|backend| self.health(backend).is_some());
        let split = json!({ "weighted": { "services": weighted, "healthCheck": is_watched.then(|| json!({})) } });
        balancers.into_iter().chain([(name.to_owned(), split)]).collect()
    }

    fn server(&self, Backend { endpoint, protocol, .. }: &Backend) -> Value {
        match self.http {
            Some(_) => json!({ "url": format!("{protocol}://{endpoint}") }),
            None => json!({ "address": endpoint.to_string() }),
        }
    }

    fn health(&self, backend: &Backend) -> Option<Value> {
        let Probe { check, interval, timeout } = backend.probe.as_ref()?;
        let (mode, path, status) = match (&self.http, check) {
            (Some(_), Check::Http { path, expected }) => (Some("http"), Some(path), expected.status()),
            (Some(_), Check::Grpc { .. }) => (Some("grpc"), None, None),
            (Some(_), Check::Connection) => return None,
            (None, Check::Http { .. } | Check::Grpc { .. } | Check::Connection) => (None, None, None),
        };
        Some(json!({
            "mode": mode,
            "path": path,
            "hostname": self.http.as_ref().and_then(Http::hostname).filter(|_| path.is_some()),
            "status": status,
            "interval": nanoseconds(if backend.is_silent { *interval / 10 } else { *interval }),
            "unhealthyInterval": backend.is_silent.then(|| nanoseconds(*interval)),
            "timeout": nanoseconds(*timeout),
            "followRedirects": mode.map(|_| false),
        }))
    }
}

fn nanoseconds(duration: Duration) -> String { format!("{}ns", duration.as_nanos()) }

// --- [NAMES]

pub(super) fn owner(name: &str) -> &str { name.split_once('/').map_or(name, |(route, _)| route) }

pub(super) fn endpoint(server: &str) -> Option<Endpoint> { server.split_once("://").map_or(server, |(_, authority)| authority).parse().ok() }

// --- [RULES]

fn literal(value: &[u8]) -> String { format!("\"{}\"", value.escape_ascii()).replace(r"\'", "'") }

pub(super) fn normalize_hostname(host: &str) -> String {
    match Host::parse(host) {
        Ok(Host::Ipv6(address)) => address.to_string(),
        Ok(host) => host.to_string(),
        Err(_) => host.to_owned(),
    }
}

pub(super) fn host_rule(host: &str) -> String { format!("Host({})", literal(host.as_bytes())) }

pub(super) fn normalize_path(path: &str) -> Vec<u8> {
    let mut components = path.split('%');
    let first = components.next().unwrap_or_default();
    let decoded = components.flat_map(|part| match part.split_at_checked(2).and_then(|(digits, rest)| Some((<[u8; 1]>::from_hex(digits).ok()?, rest))) {
        Some(([byte], rest)) if b":/?#[]@!$&'()*+,;=%".contains(&byte) => format!("%{byte:02X}{rest}").into_bytes(),
        Some((byte, rest)) => [byte.as_slice(), rest.as_bytes()].concat(),
        None => format!("%25{part}").into_bytes(),
    });
    first.bytes().chain(decoded).collect()
}

fn path_rule(prefix: &[u8]) -> String {
    match prefix {
        [.., b'/'] => format!("PathPrefix({})", literal(prefix)),
        exact => format!("(Path({}) || PathPrefix({}))", literal(exact), literal(&[exact, b"/"].concat())),
    }
}

// --- [ANSWERS]

pub(super) fn decode<T: DeserializeOwned>(answer: &[u8]) -> Result<T, RouteError> {
    let mut json = serde_json::Deserializer::from_slice(answer);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}
