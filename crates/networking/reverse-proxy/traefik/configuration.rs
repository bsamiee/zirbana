use core::time::Duration;
use std::collections::BTreeMap;

use hex::FromHex;
use itertools::{Itertools, chain};
use secrecy::SecretSlice;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use serde_path_to_error::Track;
use sha2::{Digest, Sha256};
use url::Host;
use zirbana_certificates::Domain;

use super::RouteError;
use super::health::{Check, Expected, HealthRequest, Probe};
use super::routes::{Backend, Endpoint, Http, Learned, Route, Routes};
use super::startup::Tls;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Marker {
    Routes(Routes),
    Certificate { name: Option<String>, fingerprint: String },
    Order(Domain),
}

#[derive(Debug)]
pub(super) struct File {
    pub(super) contents: SecretSlice<u8>,
    pub(super) digest: [u8; 32],
}

impl File {
    pub(super) fn new(name: &str, marker: &Marker, sections: impl IntoIterator<Item = (&'static str, Value)>) -> Self {
        let servers = json!([{ "address": json!(marker).to_string() }, { "address": null }]);
        let udp = json!({ "services": { name: { "loadBalancer": { "servers": servers } } } });
        let document = json!(chain!(sections, [("udp", udp)]).collect::<BTreeMap<_, _>>()).to_string().replace('`', r"\u0060");
        let contents = format!(r#"{{{{$document := `{document}`}}}}{{{{replace `"address":null` (sha256sum $document | printf `"address":%q`) $document}}}}"#);
        Self { contents: contents.into_bytes().into(), digest: Sha256::digest(document).into() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTES]

impl Routes {
    pub(super) fn file(&self, name: &str) -> Option<File> { (!self.is_empty()).then(|| self.document(name)) }

    pub(super) fn document(&self, name: &str) -> File {
        let elements = self.iter().flat_map(|(name, route)| {
            let layer = route.http.as_ref().map_or("tcp", |_| "http");
            route.sections(name, self).into_iter().flat_map(move |(section, elements)| elements.into_iter().map(move |element| ((layer, section), element)))
        });
        let sections = elements.into_grouping_map().collect::<BTreeMap<_, _>>();
        let layers = sections.into_iter().map(|((layer, section), elements)| (layer, (section, elements))).into_grouping_map().collect::<BTreeMap<_, _>>();
        File::new(name, &Marker::Routes(self.clone()), layers.into_iter().map(|(layer, sections)| (layer, json!(sections))))
    }
}

impl Route {
    fn sections(&self, name: &str, routes: &Routes) -> [(&'static str, Vec<(String, Value)>); 4] {
        let dial = self.backends().filter_map(|backend| backend.probe.as_ref()).map(|probe| probe.timeout).max().map(nanoseconds);
        let ((rule, priority), middlewares, transport) = match &self.http {
            Some(http) => {
                let answer = http.response_timeout.filter(|limit| !limit.is_zero() && i64::try_from(limit.as_nanos()).is_ok()).map(nanoseconds);
                let timeouts = json!({ "dialTimeout": dial, "responseHeaderTimeout": answer, "idleConnTimeout": "1s" });
                (self.matcher(http), self.middlewares(name, http), json!({ "maxIdleConnsPerHost": u16::MAX, "forwardingTimeouts": timeouts }))
            }
            None => ((r#"HostSNI("*")"#.to_owned(), 1), Vec::new(), json!({ "dialTimeout": dial, "terminationDelay": "-1ns" })),
        };
        let sides = match self.entry_point.tls {
            Tls::Disabled | Tls::Redirect { .. } => vec![("", None)],
            Tls::Optional => vec![("", None), ("/tls", Some(json!({})))],
            Tls::Terminated => vec![("", Some(json!({})))],
        };
        let routers = sides.into_iter().map(|(suffix, tls)| {
            let router = json!({
                "entryPoints": [self.entry_point.name],
                "rule": rule,
                "priority": priority,
                "middlewares": middlewares.iter().map(|(name, _)| format!("{name}@file")).collect::<Vec<_>>(),
                "service": format!("{name}@file"),
                "respondingTimeouts": self.http.as_ref().map(|_| json!({ "readTimeout": "0s" })),
                "tls": tls,
            });
            (format!("{name}{suffix}"), router)
        });
        [("routers", routers.collect()), ("middlewares", middlewares), ("services", self.services(name, routes)), ("serversTransports", vec![(name.to_owned(), transport)])]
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

    fn services(&self, name: &str, routes: &Routes) -> Vec<(String, Value)> {
        let led = self.revisions.iter().filter(|(_, revision)| !revision.backends.is_empty());
        let common = led.clone().map(|(_, revision)| revision.backends.len()).product::<usize>();
        let balancers = led.flat_map(|(label, revision)| {
            let checked = revision.backends.iter().map(|backend| (self.health(backend, routes), self.server(backend)));
            let checked = checked.sorted_by_cached_key(|(check, _)| check.as_ref().map(Value::to_string)).collect::<Vec<_>>();
            let weight = revision.weight.get() as usize * (common / checked.len());
            let groups = checked.chunk_by(|(one, _), (other, _)| one == other).enumerate().map(|(index, group)| {
                let (service, servers) = (format!("{name}/{index}/{label}"), group.iter().map(|(_, server)| server).collect::<Vec<_>>());
                let balancer = json!({ "loadBalancer": { "servers": servers, "serversTransport": format!("{name}@file"), "healthCheck": group.first().and_then(|(check, _)| check.as_ref()) } });
                (json!({ "name": format!("{service}@file"), "weight": weight * group.len() }), (service, balancer))
            });
            groups.collect::<Vec<_>>()
        });
        let (weighted, balancers): (Vec<_>, Vec<_>) = balancers.unzip();
        let is_watched = self.backends().all(|backend| self.health(backend, routes).is_some());
        let split = json!({ "weighted": { "services": weighted, "healthCheck": is_watched.then(|| json!({})) } });
        balancers.into_iter().chain([(name.to_owned(), split)]).collect()
    }

    fn server(&self, Backend { endpoint, protocol, .. }: &Backend) -> Value {
        match self.http {
            Some(_) => json!({ "url": format!("{protocol}://{endpoint}") }),
            None => json!({ "address": endpoint.to_string() }),
        }
    }

    fn health(&self, backend: &Backend, routes: &Routes) -> Option<Value> {
        let request = self.request(backend)?;
        let Learned { is_silent, expected } = routes.learned(&request);
        let HealthRequest { hostname, probe: Probe { check, interval, timeout }, .. } = &request;
        let (mode, path, status) = match (&self.http, check) {
            (Some(_), Check::Http { path, .. }) => (Some("http"), Some(path), if let Expected::Status(status) = expected { Some(status.as_u16()) } else { None }),
            (Some(_), Check::Grpc { .. }) => (Some("grpc"), None, None),
            (Some(_), Check::Connection) => return None,
            (None, Check::Http { .. } | Check::Grpc { .. } | Check::Connection) => (None, None, None),
        };
        Some(json!({
            "mode": mode,
            "path": path,
            "hostname": path.and(hostname.as_ref()),
            "status": status,
            "interval": nanoseconds(if is_silent { *interval / 10 } else { *interval }),
            "unhealthyInterval": is_silent.then(|| nanoseconds(*interval)),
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
