use core::net::{Ipv4Addr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;

// --- [MODULES] -------------------------------------------------------------------------

mod certificates;
pub mod configuration;
mod proxy;
mod runtime;
pub mod startup;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Administration {
    pub port: NonZero<u16>,
}

impl Administration {
    const ENTRY_POINT: &str = "traefik";

    fn address(self) -> SocketAddr { (Ipv4Addr::LOCALHOST, self.port.get()).into() }
}

#[derive(Debug, Clone, Copy)]
pub struct Route<'route, T = SocketAddr> {
    pub host: &'route str,
    pub path: Option<&'route str>,
    pub entry_point: &'route str,
    pub terminates_tls: bool,
    pub backends: &'route NEBTreeSet<T>,
    pub response_timeout: Option<Duration>,
    pub health: Option<&'route BTreeMap<T, configuration::Health>>,
}

#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("a route of {host} cannot match the path {path:?}, which has to start with `/` and hold neither a query nor a fragment")]
    Path { host: String, path: String },
    #[error("HTTP route for {host}{path} appears more than once on {entry_point}")]
    Duplicate { host: String, path: String, entry_point: String },
    #[error("Traefik upstream {0} has no replacement address")]
    Upstream(String),
    #[error("Traefik upstream {0} has no health check in a monitored group")]
    MissingHealth(String),
    #[error("could not resolve Traefik upstream {host}")]
    Resolve {
        host: String,
        #[source]
        source: std::io::Error,
    },
    #[error("could not write a Traefik configuration as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("could not read the JSON of a Traefik file or answer")]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("Traefik has not loaded {file}{}", reasons.iter().format_with("", |reason, written| written(&format_args!("; {reason}"))))]
    Unloaded { file: String, reasons: Vec<String> },
    #[error("no certificate covers {}{}", names.iter().format(", "), reasons.iter().format_with("", |reason, written| written(&format_args!("; {reason}"))))]
    Uncertified { names: BTreeSet<String>, reasons: Vec<String> },
    #[error("the proxy gave no answer within {within:?}")]
    Unanswered { within: Duration },
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::certificates::CertificateMetadata;
pub use self::proxy::{Drain, HandOverError, Host, Proxy, Switch};
pub use self::runtime::LoadedConfiguration;
