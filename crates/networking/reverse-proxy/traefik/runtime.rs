use core::net::SocketAddr;
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use super::configuration::{LoadBalancer, Router, Routes};
use super::{FILE_PROVIDER, router_prefix};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct LoadedConfiguration {
    #[serde(default)]
    routers: BTreeMap<String, LoadedRouter>,
    #[serde(default)]
    services: BTreeMap<String, LoadedService>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadedRouter {
    #[serde(flatten)]
    router: Router,
    #[serde(default)]
    using: BTreeSet<String>,
    #[serde(default)]
    status: Status,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadedService {
    load_balancer: Option<LoadBalancer>,
    #[serde(default)]
    status: Status,
}

#[derive(Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Status {
    Enabled,
    #[default]
    #[serde(other)]
    Unavailable,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl LoadedConfiguration {
    #[must_use]
    pub fn routes_host(&self, entry_point: &str, host: &str) -> bool {
        let prefix = router_prefix(entry_point, host);
        self.routers.iter().any(|(id, active)| id.ends_with(FILE_PROVIDER) && id.starts_with(&prefix) && active.status == Status::Enabled)
    }

    pub fn has(&self, Routes { routers, services, .. }: &Routes, owns: impl Fn(&str, &Router) -> bool) -> bool {
        self.owned(owns).count() == routers.len()
            && routers.iter().all(|(id, router)| self.routers.get(&format!("{id}{FILE_PROVIDER}")).is_some_and(|active| active.serves(router)))
            && services.iter().all(|(id, service)| {
                self.services.get(&format!("{id}{FILE_PROVIDER}")).is_some_and(|active| {
                    active.status == Status::Enabled
                        && active.load_balancer.as_ref().is_some_and(|pool| {
                            pool.servers == service.load_balancer.servers && pool.servers_transport.as_deref().map(local_name) == service.load_balancer.servers_transport.as_deref()
                        })
                })
            })
    }

    pub(super) fn upstreams_of(&self, owns: impl Fn(&str, &Router) -> bool) -> impl Iterator<Item = SocketAddr> {
        let pools = self.owned(owns).filter_map(|(_, router)| self.services.get(&format!("{}{FILE_PROVIDER}", local_name(&router.service)))?.load_balancer.as_ref());
        pools.flat_map(LoadBalancer::upstreams)
    }

    fn owned(&self, owns: impl Fn(&str, &Router) -> bool) -> impl Iterator<Item = (&str, &Router)> {
        self.routers.iter().filter_map(move |(id, active)| Some((id.strip_suffix(FILE_PROVIDER)?, &active.router)).filter(|(id, router)| owns(id, router)))
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.services.iter().filter(|(id, _)| id.ends_with(FILE_PROVIDER)).filter_map(|(_, active)| active.load_balancer.as_ref()).flat_map(LoadBalancer::upstreams)
    }
}

impl LoadedRouter {
    fn serves(&self, declared: &Router) -> bool {
        let live = &self.router;
        self.status == Status::Enabled
            && self.using == declared.entry_points
            && live.rule == declared.rule
            && live.priority == declared.priority
            && live.tls == declared.tls
            && live.middlewares.iter().map(|name| local_name(name)).eq(declared.middlewares.iter().map(String::as_str))
            && local_name(&live.service) == declared.service
    }
}

fn local_name(name: &str) -> &str { name.strip_suffix(FILE_PROVIDER).unwrap_or(name) }
