use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::SignedDuration;

use self::configuration::{ForwardingTimeouts, LoadBalancer, RespondingTimeouts, Router, Server, Service, Timeout, Tls, Transport, literal, routing_path, segment_rule};
use self::runtime::LoadedConfiguration;
use crate::routes::{Listener, Route, RouteError};

// --- [MODULES] -------------------------------------------------------------------------

pub mod certificates;
pub mod configuration;
pub mod proxy;
pub mod runtime;
pub mod startup;

pub use self::configuration::Routes;
pub use self::proxy::{Host, Proxy};

// --- [VALUES] --------------------------------------------------------------------------

const FILE_PROVIDER: &str = "@file";

const LONGEST_PATH: usize = 1 << 20;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Administration {
    pub port: NonZero<u16>,
}

impl Administration {
    const ENTRY_POINT: &str = "traefik";

    #[must_use]
    pub fn arguments(self) -> [String; 3] { ["--api.insecure=true".to_owned(), "--api.dashboard=false".to_owned(), format!("--entryPoints.{}.address={}", Self::ENTRY_POINT, self.address())] }

    #[must_use]
    pub fn configuration_url(self) -> String { format!("http://{}/api/rawdata", self.address()) }

    #[must_use]
    pub fn certificates_url(self) -> String { format!("http://{}/api/certificates?per_page={}", self.address(), i32::MAX) }

    fn address(self) -> SocketAddr { (Ipv4Addr::LOCALHOST, self.port.get()).into() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Routes {
    pub fn new<'routes>(routes: impl IntoIterator<Item = Route<'routes>>) -> Result<Self, RouteError> {
        routes.into_iter().try_fold(Self::default(), |mut held, Route { host, path, listener, backends, response_timeout }| {
            let (entry_point, tls) = match listener {
                Listener::Http { entry_point } => (entry_point, None),
                Listener::Https { entry_point } => (entry_point, Some(Tls { cert_resolver: None })),
            };
            let path = path.unwrap_or("/");
            let scope = match path {
                "/" => Ok(String::new()),
                path if path.starts_with('/') && !path.contains(['?', '#']) => Ok(format!(" && ({})", segment_rule(path))),
                path => Err(RouteError::Path { host: host.to_owned(), path: path.to_owned() }),
            }?;
            let (name, compared) = (host_name(host), routing_path(path));
            let digested = |content: &[u8]| format!("{}{}", router_prefix(entry_point, host), hex::encode(hmac_sha256::Hash::hash(content)));
            let limit = response_timeout.filter(|limit| !limit.is_zero()).and_then(|limit| i64::try_from(limit.as_nanos()).ok());
            let response_header = limit.map(|nanos| Timeout(SignedDuration::from_nanos(nanos)));
            let limits = ForwardingTimeouts { response_header, idle_connection: Some(Timeout(SignedDuration::from_secs(1))) };
            let transport = Transport { max_idle_conns_per_host: u16::MAX.into(), forwarding_timeouts: Some(limits) };
            let (id, transport_name) = (digested(&compared), digested(toml::to_string(&transport)?.as_bytes()));
            let specificity = 2 * name.trim_start_matches('*').len() + usize::from(name.starts_with("*."));
            let rule = Router {
                entry_points: BTreeSet::from([entry_point.to_owned()]),
                rule: format!("Host({}){scope}", literal(name.as_bytes())),
                priority: specificity * LONGEST_PATH + compared.len(),
                service: id.clone(),
                middlewares: Vec::new(),
                tls,
                responding_timeouts: Some(RespondingTimeouts { read_timeout: Some(Timeout(SignedDuration::ZERO)) }),
            };
            let servers = backends.iter().map(|endpoint| Server { url: format!("http://{endpoint}") }).collect();
            let service = Service { load_balancer: LoadBalancer { servers, servers_transport: Some(transport_name.clone()) } };
            let duplicate = || RouteError::Duplicate { host: host.to_owned(), path: path.to_owned(), entry_point: entry_point.to_owned() };
            held.routers.insert(id.clone(), rule).is_none().ok_or_else(duplicate)?;
            held.services.insert(id, service);
            held.transports.insert(transport_name, transport);
            Ok(held)
        })
    }

    pub fn with_upstreams(mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<Self, RouteError> {
        self.services.values_mut().flat_map(|service| &mut service.load_balancer.servers).try_for_each(|server| server.replace_address(addresses))?;
        Ok(self)
    }

    #[must_use]
    pub fn are_loaded(&self, loaded: &LoadedConfiguration) -> bool { loaded.has(self) }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.services.values().flat_map(|service| service.load_balancer.upstreams()) }
}

fn router_prefix(entry_point: &str, host: &str) -> String { format!("{entry_point}_{}_", host_name(host)) }

fn host_name(host: &str) -> String {
    match url::Host::parse(host) {
        Ok(url::Host::Ipv6(address)) => address.to_string(),
        Ok(host) => host.to_string(),
        Err(_) => host.to_owned(),
    }
}
