use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use sha2::{Digest, Sha256};

use self::configuration::{ForwardingTimeouts, RespondingTimeouts, Router, Server, Service, Tls, Transport, host_name, host_rule, routing_path, segment_rule};

// --- [MODULES] -------------------------------------------------------------------------

pub mod certificates;
pub mod configuration;
pub mod proxy;
pub mod runtime;
pub mod startup;

pub use self::configuration::Routes;
pub use self::proxy::{Host, Proxy};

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
pub struct Route<'route> {
    pub host: &'route str,
    pub path: Option<&'route str>,
    pub entry_point: &'route str,
    pub terminates_tls: bool,
    pub backends: &'route NEBTreeSet<SocketAddr>,
    pub response_timeout: Option<Duration>,
}

#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("a route of {host} cannot match the path {path:?}, which has to start with `/` and hold neither a query nor a fragment")]
    Path { host: String, path: String },
    #[error("HTTP route for {host}{path} appears more than once on {entry_point}")]
    Duplicate { host: String, path: String, entry_point: String },
    #[error("Traefik upstream {0} has no replacement address")]
    Upstream(String),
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Routes {
    pub fn new<'routes>(routes: impl IntoIterator<Item = Route<'routes>>) -> Result<Self, RouteError> {
        routes.into_iter().try_fold(Self::default(), |mut held, Route { host, path, entry_point, terminates_tls, backends, response_timeout }| {
            let path = path.unwrap_or("/");
            (path.starts_with('/') && !path.contains(['?', '#'])).ok_or_else(|| RouteError::Path { host: host.to_owned(), path: path.to_owned() })?;
            let scope = if path == "/" { String::new() } else { format!(" && ({})", segment_rule(path)) };
            let (name, compared) = (host_name(host), routing_path(path));
            let identified = |content: &[u8]| format!("{entry_point}_{name}_{}", hex::encode(Sha256::digest(content)));
            let limit = response_timeout.filter(|limit| !limit.is_zero()).and_then(|limit| i64::try_from(limit.as_nanos()).ok());
            let limits = ForwardingTimeouts { response_header: limit.map(|nanos| format!("{nanos}ns")), idle_connection: Some("1000000000ns".to_owned()) };
            let transport = Transport { max_idle_conns_per_host: u16::MAX.into(), forwarding_timeouts: Some(limits) };
            let (id, transport_id) = (identified(&compared), identified(&serde_json::to_vec(&transport)?));
            let specificity = 2 * name.trim_start_matches('*').len() + usize::from(name.starts_with("*."));
            let earlier = held.routers.insert(id.clone(), Router {
                entry_points: BTreeSet::from([entry_point.to_owned()]),
                rule: format!("{}{scope}", host_rule(host)),
                priority: (specificity << 20) + compared.len(),
                service: id.clone(),
                middlewares: Vec::new(),
                tls: terminates_tls.then_some(Tls { cert_resolver: None }),
                responding_timeouts: Some(RespondingTimeouts { read_timeout: Some("0ns".to_owned()) }),
            });
            earlier.is_none().ok_or_else(|| RouteError::Duplicate { host: host.to_owned(), path: path.to_owned(), entry_point: entry_point.to_owned() })?;
            let servers = backends.iter().map(|endpoint| Server { url: format!("http://{endpoint}") }).collect();
            held.services.insert(id, Service::LoadBalancer { servers, servers_transport: Some(transport_id.clone()) });
            held.transports.insert(transport_id, transport);
            Ok(held)
        })
    }

    #[must_use]
    pub fn entered_as(mut self, next: &Self) -> Self {
        let entering = next.routers.iter().filter(|(id, _)| !self.routers.contains_key(*id)).filter_map(|(id, router)| {
            let standing = self.routers.values().find(|standing| standing.rule == router.rule)?;
            Some((id.clone(), Router { service: standing.service.clone(), ..router.clone() }))
        });
        let entering = entering.collect::<Vec<_>>();
        self.routers.extend(entering);
        self
    }

    pub fn with_upstreams(mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<Self, RouteError> {
        self.services.values_mut().flat_map(|Service::LoadBalancer { servers, .. }| servers).try_for_each(|server| server.replace_address(addresses))?;
        Ok(self)
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.services.values().flat_map(Service::upstreams) }
}
