use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use jiff::SignedDuration;

use self::configuration::{Http, LoadBalancer, Router, Server, Service, Timeouts, Tls, Transport, literal, segment_rule};
use self::runtime::LoadedConfiguration;
use crate::routes::{Listener, Route, RouteError};

// --- [MODULES] -------------------------------------------------------------------------

pub mod certificates;
pub mod configuration;
pub mod proxy;
pub mod runtime;
pub mod startup;

pub use self::proxy::{Host, Proxy};

// --- [VALUES] --------------------------------------------------------------------------

const FILE_PROVIDER: &str = "@file";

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
    pub fn certificates_url(self) -> String { format!("http://{}/api/certificates?per_page={}", self.address(), isize::MAX) }

    fn address(self) -> SocketAddr { (Ipv4Addr::LOCALHOST, self.port.get()).into() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routes(Http);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Routes {
    pub fn new<'routes>(routes: impl IntoIterator<Item = Route<'routes>>) -> Result<Self, RouteError> {
        let mut http = Http::default();
        for Route { host, path, listener, backends, response_timeout } in routes {
            let (entry_point, tls) = match listener {
                Listener::Http { entry_point } => (entry_point, None),
                Listener::Https { entry_point, resolver } => (entry_point, Some(Tls { cert_resolver: resolver.to_owned() })),
            };
            let path = path.unwrap_or("/");
            (!path.contains('?')).ok_or_else(|| RouteError::Query { host: host.to_owned(), path: path.to_owned() })?;
            let scope = match path {
                "/" => String::new(),
                path if path.ends_with('/') => format!(" && PathPrefix({})", literal(path)),
                path => format!(" && ({})", segment_rule(path)),
            };
            let id = format!("{}{}", router_prefix(entry_point, host), hex::encode(hmac_sha256::Hash::hash(path.as_bytes())));
            let limit = response_timeout
                .filter(|timeout| !timeout.is_zero())
                .map(|timeout| i64::try_from(timeout.as_nanos()).map(|nanos| format!("{nanos}ns")).map_err(|_| RouteError::Timeout { host: host.to_owned(), path: path.to_owned(), timeout }))
                .transpose()?;
            let transport = format!("{}response-{}", router_prefix(entry_point, host), limit.as_deref().unwrap_or("unlimited"));
            let rule = Router {
                entry_points: BTreeSet::from([entry_point.to_owned()]),
                rule: format!("Host({}){scope}", literal(host)),
                priority: path.len(),
                service: id.clone(),
                middlewares: Vec::new(),
                tls,
            };
            let duplicate = || RouteError::Duplicate { host: host.to_owned(), path: path.to_owned(), entry_point: entry_point.to_owned() };
            http.routers.insert(id.clone(), rule).is_none().ok_or_else(duplicate)?;
            let servers = backends.iter().map(|endpoint| Server { url: format!("http://{endpoint}") }).collect();
            http.services.insert(id, Service { load_balancer: LoadBalancer { servers, servers_transport: Some(transport.clone()) } });
            http.transports.insert(transport, Transport { max_idle_conns_per_host: -1, forwarding_timeouts: limit.map(|response_header_timeout| Timeouts { response_header_timeout }) });
        }
        Ok(Self(http))
    }

    pub fn read(file: &[u8]) -> Result<Self, RouteError> { Http::read(file).map(Self) }

    pub fn render(&self) -> Result<Vec<u8>, RouteError> { self.0.render() }

    pub fn with_upstreams(mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<Self, RouteError> {
        self.0.services.values_mut().flat_map(|service| &mut service.load_balancer.servers).try_for_each(|server| server.replace_address(addresses))?;
        Ok(self)
    }

    #[must_use]
    pub fn are_loaded(&self, loaded: &LoadedConfiguration) -> bool { loaded.has(&self.0, |_, _| true) }

    #[must_use]
    pub fn response_timeout(&self) -> Option<Duration> {
        let timeouts = self.0.transports.values().filter_map(|transport| transport.forwarding_timeouts.as_ref());
        timeouts.filter_map(|timeouts| Duration::try_from(timeouts.response_header_timeout.parse::<SignedDuration>().ok()?).ok()).filter(|timeout| !timeout.is_zero()).max()
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.0.services.values().flat_map(|service| service.load_balancer.upstreams()) }
}

fn router_prefix(entry_point: &str, host: &str) -> String { format!("{entry_point}_{host}_") }
