use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use self::configuration::{ForwardingTimeouts, LoadBalancer, RespondingTimeouts, Router, Server, Service, Tls, Transport, host_name, host_rule, routing_path, segment_rule};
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

const INTERNAL: &str = "@internal";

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
            let identified = |content: &[u8]| format!("{entry_point}_{name}_{}", hex::encode(Sha256::digest(content)));
            let limit = response_timeout.filter(|limit| !limit.is_zero()).and_then(|limit| i64::try_from(limit.as_nanos()).ok());
            let limits = ForwardingTimeouts { response_header: limit.map(|nanos| format!("{nanos}ns")), idle_connection: Some("1000000000ns".to_owned()) };
            let transport = Transport { max_idle_conns_per_host: u16::MAX.into(), forwarding_timeouts: Some(limits) };
            let (id, transport_id) = (identified(&compared), identified(toml::to_string(&transport)?.as_bytes()));
            let specificity = 2 * name.trim_start_matches('*').len() + usize::from(name.starts_with("*."));
            let earlier = held.routers.insert(id.clone(), Router {
                entry_points: BTreeSet::from([entry_point.to_owned()]),
                rule: format!("{}{scope}", host_rule(host)),
                priority: specificity * LONGEST_PATH + compared.len(),
                service: id.clone(),
                middlewares: Vec::new(),
                tls,
                responding_timeouts: Some(RespondingTimeouts { read_timeout: Some("0ns".to_owned()) }),
            });
            earlier.is_none().ok_or_else(|| RouteError::Duplicate { host: host.to_owned(), path: path.to_owned(), entry_point: entry_point.to_owned() })?;
            let servers = backends.iter().map(|endpoint| Server { url: format!("http://{endpoint}") }).collect();
            let service = Service { load_balancer: LoadBalancer { servers, servers_transport: Some(transport_id.clone()) } };
            held.services.insert(id, service);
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
        self.services.values_mut().flat_map(|service| &mut service.load_balancer.servers).try_for_each(|server| server.replace_address(addresses))?;
        Ok(self)
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.services.values().flat_map(|service| service.load_balancer.upstreams()) }
}
