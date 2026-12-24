use std::collections::BTreeMap;

use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use url::Url;
use zirbana_accounts::{Observation, Provider, Refusal, Resource, Standing};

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
            Some(routes) if change.iter().all(|(host, origin)| routes.get(&hostname(host)) == origin.as_ref().map(service).as_ref()) => Standing::Settled,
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

pub(crate) fn hostname(name: &str) -> String { name.trim_end_matches('.').to_ascii_lowercase() }

pub(crate) fn service(origin: &Url) -> String { origin.as_str().trim_end_matches('/').to_owned() }
