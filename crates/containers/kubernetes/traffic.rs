use std::collections::{BTreeMap, BTreeSet};

use futures::TryFutureExt;
use futures::future::join_all;
use gateway_api::httproutes::HttpRoute;
use itertools::Itertools;
use k8s_openapi::api::core::v1::Service;
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::ResourceExt;
use kube::api::ListParams;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::objects::each;
use crate::routes::Route;
use crate::services::{Backend, Origin, SERVICE, StableService, sockets};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Traffic {
    pub routes: BTreeMap<String, Route>,
    pub services: BTreeMap<String, StableService>,
}

impl Traffic {
    pub const fn is_empty(&self) -> bool { self.routes.is_empty() && self.services.is_empty() }

    fn versions(&self) -> BTreeSet<&str> {
        let routed = self.routes.values().flat_map(|route| route.split.values()).map(|share| &share.backend);
        routed.chain(self.services.values().map(|service| &service.backend)).filter_map(Backend::service).collect()
    }

    fn services(&self) -> BTreeMap<String, StableService> {
        let externals = self.routes.iter().flat_map(|(name, route)| route.externals(name));
        externals.chain(self.services.clone()).collect()
    }
}

impl FromIterator<Self> for Traffic {
    fn from_iter<T: IntoIterator<Item = Self>>(parts: T) -> Self {
        let (routes, services): (Vec<_>, Vec<_>) = parts.into_iter().map(|Self { routes, services }| (routes, services)).unzip();
        Self { routes: routes.into_iter().flatten().collect(), services: services.into_iter().flatten().collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Namespace {
    pub async fn publish(&self, former: &Traffic, next: &Traffic, deadline: Instant) -> Result<(), KubernetesError> {
        let (services, mut left) = (next.services(), former.services());
        each(&next.versions() - &former.versions(), |version| self.answering(version, deadline)).await?;

        let present = self.objects::<Service>().list(&ListParams::default()).await?.into_iter().map(|service| (service.name_any(), service)).collect::<BTreeMap<_, _>>();
        let changes = join_all(services.iter().map(|(name, service)| self.change(&present, name, service))).await;
        each(changes.into_iter().collect::<Result<Vec<_>, _>>()?, |change| self.point(change).map_ok(drop)).await?;

        left.retain(|name, _| !services.contains_key(name));
        each(&left, |(name, service)| self.give_back(&present, name, &service.origin, deadline)).await?;
        each(&next.routes, |(name, route)| self.lead(name, route, deadline)).await?;
        each(former.routes.keys().filter(|name| !next.routes.contains_key(*name)), |name| self.remove::<HttpRoute>(name)).await?;
        each(left.iter().filter(|(_, service)| matches!(service.origin, Origin::Created { .. })), |(name, _)| self.remove::<Service>(name)).await?;
        each(services.iter().filter(|(_, service)| service.backend.service().is_some()), |(name, _)| self.answering(name, deadline)).await?;
        self.detach(&left, &services).await
    }

    pub async fn leading(&self, backend: &Backend) -> Result<BTreeSet<ObjectName>, KubernetesError> {
        let slices = self.objects::<EndpointSlice>().list(&ListParams::default()).await?;
        let endpoints = slices.iter().filter_map(|slice| Some((slice.labels().get(SERVICE)?.as_str(), slice))).flat_map(|(service, slice)| sockets(slice).map(move |socket| (service, socket)));
        let endpoints = endpoints.into_grouping_map().collect::<BTreeSet<_>>();
        let version = backend.service();
        let reached = version.map_or(Some(backend.sockets()), |version| endpoints.get(version));
        let services = endpoints.iter().filter(|&(&service, sockets)| Some(service) != version && reached.is_some_and(|reached| !reached.is_disjoint(sockets)));
        let services = services.map(|(&service, _)| service).collect::<BTreeSet<_>>();
        let routes = self.visible::<HttpRoute>(&ListParams::default()).await?;
        let is_leading = |route: &&HttpRoute| {
            let mut backends = route.spec.rules.iter().flatten().flat_map(|rule| rule.backend_refs.iter().flatten()).map(|backend| backend.name.as_str());
            backends.any(|service| Some(service) == version || services.contains(service))
        };
        let routed = routes.iter().filter(is_leading).map(|route| ObjectName::of::<HttpRoute>(route.name_any()));
        Ok(routed.chain(services.iter().map(|service| ObjectName::of::<Service>(*service))).collect())
    }
}
