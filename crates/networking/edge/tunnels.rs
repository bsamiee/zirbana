use std::collections::BTreeMap;

use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use url::{Host, Url};
use zirbana_accounts::{Observation, Provider, ProviderError, Refusal, Resource, Standing};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Inactive,
    Down,
    Degraded,
    Healthy,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    pub status: Status,
    pub hostname: String,
    pub routes: Option<BTreeMap<String, String>>,
}

impl Resource for Tunnel {
    type Change<'input> = BTreeMap<String, Option<Url>>;
    type Request<'input> = ();

    fn compare(found: &Observation<Self>, change: &Self::Change<'_>, _: Provider) -> Standing {
        match &found.observed.routes {
            None => Standing::Refused(Refusal::State("its routes are configured where its connector runs")),
            Some(routes) if holds(routes, change) => Standing::Settled,
            Some(_) => Standing::Differs,
        }
    }
}

#[derive(Debug)]
pub struct Connector {
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, SecretString>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn hostname(name: &str) -> Result<String, ProviderError> {
    let (wildcard, domain) = name.strip_prefix("*.").map_or(("", name), |domain| ("*.", domain));
    match Host::parse(domain.strip_suffix('.').unwrap_or(domain)) {
        Ok(Host::Domain(domain)) if !domain.contains('*') => Ok(format!("{wildcard}{domain}")),
        _ => Err(Provider::Cloudflare.refuse(name, "a hostname is a domain name, with `*` as its first label alone")),
    }
}

pub(crate) fn holds(routes: &BTreeMap<String, String>, change: &BTreeMap<String, Option<Url>>) -> bool {
    change.iter().all(|(host, origin)| hostname(host).is_ok_and(|host| routes.get(&host) == origin.as_ref().map(service).as_ref()))
}

pub(crate) fn service(origin: &Url) -> String { origin.as_str().trim_end_matches('/').to_owned() }
