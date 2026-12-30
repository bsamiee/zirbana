use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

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
use crate::routes::Route;
use crate::services::{Backend, Origin, SERVICE, StableService, sockets};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Traffic {
    pub routes: BTreeMap<String, Route>,
    pub services: BTreeMap<String, StableService>,
}

impl FromIterator<Self> for Traffic {
    fn from_iter<T: IntoIterator<Item = Self>>(parts: T) -> Self {
        let (routes, services): (Vec<_>, Vec<_>) = parts.into_iter().map(|Self { routes, services }| (routes, services)).unzip();
        Self { routes: routes.into_iter().flatten().collect(), services: services.into_iter().flatten().collect() }
    }
}

impl Traffic {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.routes.is_empty() && self.services.is_empty() }

    fn versions(&self) -> BTreeSet<&str> {
        let routed = self.routes.values().flat_map(|route| route.split.0.values()).map(|share| &share.backend);
        routed.chain(self.services.values().map(|service| &service.backend)).filter_map(Backend::service).collect()
    }

    fn services(&self) -> BTreeMap<String, StableService> {
        let externals = self.routes.iter().flat_map(|(name, route)| route.externals(name));
        externals.chain(self.services.clone()).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Namespace {
    pub async fn publish(&self, former: &Traffic, next: &Traffic, deadline: Instant) -> Result<(), KubernetesError> {
        let services = next.services();
        let left = former.services().into_iter().filter(|(name, _)| !services.contains_key(name));
        let (adopted, created) = left.partition::<Vec<_>, _>(|(_, service)| matches!(service.origin, Origin::Adopted(_)));
        let answering = (&next.versions() - &former.versions()).into_iter().map(|version| self.answering(version, deadline));
        join_all(answering).await.into_iter().collect::<Result<(), _>>()?;
        for (name, service) in &services {
            self.require_ports(name, service).await?;
        }
        for (name, service) in &services {
            self.point(name, service).await?;
        }
        for (name, service) in &adopted {
            self.withdraw(name, &service.origin, deadline).await?;
        }
        for (name, route) in &next.routes {
            self.apply(route.object(name)).await?;
        }
        join_all(next.routes.keys().map(|name| self.accepted(name, deadline))).await.into_iter().collect::<Result<(), _>>()?;
        for name in former.routes.keys().filter(|name| !next.routes.contains_key(*name)) {
            self.remove::<HttpRoute>(name).await?;
        }
        for (name, service) in &created {
            self.withdraw(name, &service.origin, deadline).await?;
        }
        for (name, service) in &services {
            self.detach(name, &service.backend, deadline).await?;
        }
        Ok(())
    }

    pub async fn leading(&self, backend: &Backend) -> Result<BTreeSet<ObjectName>, KubernetesError> {
        let slices = self.objects::<EndpointSlice>().list(&ListParams::default()).await?;
        let endpoints = slices.iter().filter_map(|slice| Some((slice.labels().get(SERVICE)?.as_str(), slice))).flat_map(|(service, slice)| sockets(slice).map(move |socket| (service, socket)));
        let endpoints = endpoints.into_grouping_map().collect::<BTreeSet<_>>();
        let version = backend.service();
        let reached = match backend {
            Backend::Service { name, .. } => endpoints.get(name.as_str()),
            Backend::External { sockets, .. } => Some(sockets),
        };
        let services = endpoints.iter().filter(|&(&service, sockets)| Some(service) != version && reached.is_some_and(|reached| !reached.is_disjoint(sockets)));
        let services = services.map(|(&service, _)| service).collect::<BTreeSet<_>>();
        let routes = match self.objects::<HttpRoute>().list(&ListParams::default()).await.map_err(KubernetesError::from) {
            Err(failure) if matches!(failure.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied) => Vec::new(),
            routes => routes?.items,
        };
        let is_leading = |route: &&HttpRoute| {
            let mut backends = route.spec.rules.iter().flatten().flat_map(|rule| rule.backend_refs.iter().flatten()).map(|backend| backend.name.as_str());
            backends.any(|service| Some(service) == version || services.contains(service))
        };
        let routed = routes.iter().filter(is_leading).map(|route| ObjectName::of::<HttpRoute>(route.name_any()));
        Ok(routed.chain(services.iter().map(|service| ObjectName::of::<Service>(*service))).collect())
    }
}
