use core::ptr;
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::{Position, Url};
use zirbana_accounts::{Difference, ProviderError};

use crate::PROVIDER;
use crate::hostnames::Hostname;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Routes(BTreeMap<Hostname, Option<String>>);

impl Routes {
    pub fn new<Host: AsRef<str>>(changes: impl IntoIterator<Item = (Host, Option<Url>)>) -> Result<Self, ProviderError> {
        let changes = changes.into_iter().map(|(host, origin)| Ok((Hostname::parse(host.as_ref())?, origin.as_ref().map(service).transpose()?))).collect::<Result<Vec<_>, ProviderError>>()?;
        let repeated = changes.iter().map(|(host, _)| host).duplicates().next();
        repeated.map_or(Ok(()), |host| Err(PROVIDER.refuse(host, "a hostname can have only one change")))?;
        Ok(Self(changes.into_iter().collect()))
    }

    pub(super) fn differences(&self, current: &BTreeMap<String, String>) -> Vec<Difference> {
        let routes = self.0.iter().map(|(host, origin)| (host, origin.as_ref(), current.get::<str>(host.as_ref())));
        routes.filter(|(_, origin, now)| origin != now).map(|(host, origin, now)| Difference::new(format!("routes.{host}"), origin, now)).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("{hostname} at {path}")]
pub struct PathRoute {
    pub hostname: String,
    pub path: String,
    pub origin: String,
}

// --- [RULES]

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Configuration {
    #[serde(default)]
    ingress: Vec<Rule>,
    #[serde(flatten)]
    settings: Map<String, Value>,
}

impl Configuration {
    pub(super) fn routes(&self) -> BTreeMap<String, String> {
        let hosts = self.ingress.iter().filter(|rule| rule.is_whole() && !rule.is_unrouted()).map(|rule| &rule.hostname);
        hosts.filter_map(|host| Some((host.to_string(), self.ingress.iter().find(|rule| rule.covers(host))?.service.clone()))).collect()
    }

    pub(super) fn path_routes(&self) -> Vec<PathRoute> {
        let first = |rule: &Rule| self.ingress.iter().find(|other| ptr::eq(*other, rule) || other.covers(&rule.hostname));
        let reached = self.ingress.iter().filter(|rule| !rule.is_whole() && first(rule).is_some_and(|first| ptr::eq(first, *rule)));
        reached.map(|Rule { hostname, path, service, .. }| PathRoute { hostname: hostname.to_string(), path: path.clone().unwrap_or_default(), origin: service.clone() }).collect()
    }

    pub(super) fn with(self, Routes(changes): &Routes) -> Self {
        let withdrawals_first = changes.iter().sorted_by_key(|(_, origin)| origin.is_some());
        let ingress = withdrawals_first.fold(self.ingress, |rules, (host, origin)| replace(rules, host, origin.as_deref()));
        let is_closed = ingress.last().is_some_and(|rule| rule.covers(&Hostname::default()));
        let last = (!is_closed).then(|| Rule { service: Rule::UNROUTED.to_owned(), ..Rule::default() });
        Self { ingress: ingress.into_iter().chain(last).collect(), ..self }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Rule {
    #[serde(default, skip_serializing_if = "Hostname::is_every")]
    hostname: Hostname,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    service: String,
    #[serde(flatten)]
    options: Map<String, Value>,
}

impl Rule {
    const UNROUTED: &str = "http_status:404";

    fn is_whole(&self) -> bool { self.path.as_deref().is_none_or(str::is_empty) }

    fn is_unrouted(&self) -> bool { self.hostname.is_every() && self.service == Self::UNROUTED }

    fn covers(&self, host: &Hostname) -> bool { self.is_whole() && self.hostname.covers(host) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn service(origin: &Url) -> Result<String, ProviderError> {
    let is_connectable = matches!(origin.scheme(), "unix" | "unix+tls") || origin.has_host() && matches!(&origin[Position::BeforePath..], "" | "/");
    is_connectable.then(|| origin.as_str().trim_end_matches('/').to_owned()).ok_or_else(|| PROVIDER.refuse(origin, "an origin is a scheme, a host and a port. The path of the request is passed on"))
}

fn replace(mut rules: Vec<Rule>, host: &Hostname, origin: Option<&str>) -> Vec<Rule> {
    let first = rules.iter().position(|rule| rule.covers(host)).unwrap_or(rules.len());
    let (replaced, later): (Vec<_>, Vec<_>) = rules.split_off(first).into_iter().partition(|rule| rule.is_whole() && rule.hostname == *host);
    let options = replaced.into_iter().next().map_or_default(|rule| rule.options);
    let route = origin.map(|service| Rule { hostname: host.clone(), path: None, service: service.to_owned(), options });
    rules.into_iter().chain(route).chain(later).collect()
}
