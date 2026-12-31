use core::ptr;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use url::{Position, Url};
use zirbana_accounts::{Difference, ProviderError};

use crate::PROVIDER;
use crate::zones::{EVERY, hostname};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROUTES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
#[display("{hostname}{}", path.iter().format_with("", |path, line| line(&format_args!(" at {path}"))))]
pub struct Route {
    pub hostname: String,
    pub path: Option<String>,
    pub origin: String,
}

impl Route {
    pub fn overlaps(&self, hostname: &str) -> bool { covers(&self.hostname, hostname) || covers(hostname, &self.hostname) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Routes(BTreeMap<String, Option<String>>);

impl Routes {
    pub fn new<Host: AsRef<str>>(changes: impl IntoIterator<Item = (Host, Option<Url>)>) -> Result<Self, ProviderError> {
        let changes = changes.into_iter().map(|(host, origin)| Ok((hostname(host.as_ref())?, origin.as_ref().map(service).transpose()?))).collect::<Result<Vec<_>, ProviderError>>()?;
        let repeated = changes.iter().map(|(host, _)| host).duplicates().next();
        repeated.map_or(Ok(()), |host| Err(PROVIDER.refuse(host, "a hostname can have only one change")))?;
        Ok(Self(changes.into_iter().collect()))
    }

    pub(super) fn differences(&self, routes: &BTreeSet<Route>) -> Vec<Difference> {
        let whole = routes.iter().filter(|route| route.path.is_none()).map(|route| (&route.hostname, route.origin.as_str())).collect::<BTreeMap<_, _>>();
        let changes = self.0.iter().map(|(host, origin)| (host, origin.as_deref(), whole.get(host).copied()));
        changes.filter(|(_, origin, current)| origin != current).map(|(host, origin, current)| Difference::new(format!("routes.{host}"), origin, current)).collect()
    }
}

// --- [RULES]

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub(super) struct Configuration {
    #[serde(default)]
    ingress: Vec<Rule>,
    #[serde(flatten)]
    settings: Map<String, Value>,
}

impl Configuration {
    pub(super) fn routes(&self) -> BTreeSet<Route> {
        let routed = self.ingress.iter().filter(|rule| !(rule.covers(EVERY) && rule.service == Rule::UNROUTED));
        let reached = routed.filter_map(|rule| {
            let first = self.ingress.iter().find(|other| ptr::eq(*other, rule) || other.covers(&rule.hostname))?;
            let is_reached = rule.is_whole() || ptr::eq(first, rule);
            is_reached.then(|| Route { hostname: rule.hostname.clone(), path: rule.path.clone().filter(|path| !path.is_empty()), origin: first.service.clone() })
        });
        reached.collect()
    }

    pub(super) fn with(self, Routes(changes): &Routes) -> Self {
        let withdrawals_first = changes.iter().sorted_by_key(|(_, origin)| origin.is_some());
        let ingress = withdrawals_first.fold(self.ingress, |rules, (host, origin)| replace(rules, host, origin.as_deref()));
        let is_closed = ingress.last().is_some_and(|rule| rule.covers(EVERY));
        let last = (!is_closed).then(|| Rule { hostname: every(), path: None, service: Rule::UNROUTED.to_owned(), options: Map::new() });
        Self { ingress: ingress.into_iter().chain(last).collect(), ..self }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Rule {
    #[serde(default = "every", deserialize_with = "normalized", skip_serializing_if = "is_every")]
    hostname: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    service: String,
    #[serde(flatten)]
    options: Map<String, Value>,
}

impl Rule {
    const UNROUTED: &str = "http_status:404";

    fn is_whole(&self) -> bool { self.path.as_deref().is_none_or(str::is_empty) }

    fn covers(&self, host: &str) -> bool { self.is_whole() && covers(&self.hostname, host) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [HOSTNAMES]

fn every() -> String { EVERY.to_owned() }

fn is_every(hostname: &str) -> bool { hostname == EVERY }

fn normalized<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let name = Option::<String>::deserialize(deserializer)?.filter(|name| !name.is_empty());
    Ok(name.map_or_else(every, |name| hostname(&name).unwrap_or(name)))
}

fn covers(wide: &str, host: &str) -> bool { wide.strip_prefix(EVERY).map_or(wide == host, |suffix| host.ends_with(suffix)) }

// --- [CHANGES]

fn service(origin: &Url) -> Result<String, ProviderError> {
    let is_connectable = matches!(origin.scheme(), "unix" | "unix+tls") || origin.has_host() && matches!(&origin[Position::BeforePath..], "" | "/");
    is_connectable.then(|| origin.as_str().trim_end_matches('/').to_owned()).ok_or_else(|| PROVIDER.refuse(origin, "an origin is a scheme, a host and a port. The path of the request is passed on"))
}

fn replace(mut rules: Vec<Rule>, host: &str, origin: Option<&str>) -> Vec<Rule> {
    let first = rules.iter().position(|rule| rule.covers(host)).unwrap_or(rules.len());
    let (replaced, later): (Vec<_>, Vec<_>) = rules.split_off(first).into_iter().partition(|rule| rule.is_whole() && rule.hostname == host);
    let options = replaced.into_iter().next().map_or_default(|rule| rule.options);
    let route = origin.map(|service| Rule { hostname: host.to_owned(), path: None, service: service.to_owned(), options });
    rules.into_iter().chain(route).chain(later).collect()
}
