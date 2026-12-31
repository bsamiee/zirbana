use core::cmp::Reverse;
use core::fmt::Display;
use core::net::IpAddr;
use core::num::NonZero;
use core::ops::ControlFlow;
use std::collections::BTreeMap;

use futures::future::join_all;
use gateway_api::constants::{GatewayConditionType, RouteConditionReason, RouteConditionType};
use gateway_api::gateways::{Gateway, GatewayStatusAddresses};
use gateway_api::httproutes::{
    HttpRoute, HttpRouteParentRefs, HttpRouteRules, HttpRouteRulesBackendRefs, HttpRouteRulesMatches, HttpRouteRulesMatchesPath, HttpRouteRulesMatchesPathType, HttpRouteRulesTimeouts, HttpRouteSpec,
};
use http::uri::Scheme;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::ResourceExt;
use kube::api::ListParams;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use tokio::time::Instant;

use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::proposal::Finding;
use crate::services::{Backend, Origin, StableService};

// --- [VALUES] --------------------------------------------------------------------------

const TRUE: &str = "True";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [GATEWAYS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
#[display("{namespace}/{gateway}:{name}")]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Listener {
    pub namespace: String,
    pub gateway: String,
    pub name: String,
}

impl Listener {
    fn object(&self) -> ObjectName { ObjectName { kind: "Listener".to_owned(), name: self.to_string() } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerStatus {
    pub scheme: Option<Scheme>,
    pub port: i32,
    pub addresses: Vec<Address>,
    pub unready: Option<String>,
}

impl ListenerStatus {
    fn new(gateway: Gateway, listener: &str) -> Option<Self> {
        let declared = gateway.spec.listeners.into_iter().find(|declared| declared.name == listener)?;
        let status = gateway.status.unwrap_or_default();
        let conditions = status.listeners.into_iter().flatten().find(|status| status.name == listener).map(|status| status.conditions);
        let unready = [status.conditions, conditions].iter().find_map(|conditions| unmet(conditions.iter().flatten(), GatewayConditionType::Programmed, gateway.metadata.generation));
        Some(Self { scheme: declared.protocol.to_ascii_lowercase().parse().ok(), port: declared.port, addresses: status.addresses.iter().flatten().filter_map(Address::read).collect(), unready })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Address {
    Ip(IpAddr),
    Hostname(String),
}

impl Address {
    fn read(GatewayStatusAddresses { r#type, value }: &GatewayStatusAddresses) -> Option<Self> {
        match r#type.as_deref() {
            None | Some("IPAddress") => value.parse().ok().map(Self::Ip),
            Some("Hostname") => Some(Self::Hostname(value.clone())),
            Some(_) => None,
        }
    }
}

// --- [ROUTES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Share {
    pub weight: NonZero<u32>,
    pub backend: Backend,
}

impl Share {
    pub fn leading<'split>(split: &'split BTreeMap<String, Self>, former: Option<&Backend>) -> Option<&'split Backend> {
        let leads = |share: &Self| former.is_some_and(|former| former.meets(&share.backend));
        split.iter().max_by_key(|(version, share)| (share.weight, leads(share), Reverse(*version))).map(|(_, share)| &share.backend)
    }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Route {
    pub listener: Listener,
    pub hostname: String,
    pub path: String,
    #[serde_as(as = "Option<DisplayFromStr>")]
    pub timeout: Option<Duration>,
    pub split: BTreeMap<String, Share>,
}

impl Route {
    const EXTERNAL_PORT: NonZero<u16> = NonZero::new(80).unwrap();

    pub(crate) fn object(&self, name: &str) -> HttpRoute {
        let Listener { namespace, gateway, name: section } = self.listener.clone();
        let backends = self.shares(name).map(|(service, port, Share { weight, .. })| HttpRouteRulesBackendRefs {
            name: service,
            port: Some(port.get().into()),
            weight: Some(i32::try_from(weight.get()).unwrap_or(i32::MAX)),
            ..HttpRouteRulesBackendRefs::default()
        });
        let rule = HttpRouteRules {
            backend_refs: Some(backends.collect()),
            matches: Some(vec![self.matches()]),
            timeouts: self.timeout.map(|timeout| HttpRouteRulesTimeouts { backend_request: None, request: Some(timeout.to_string()) }),
            ..HttpRouteRules::default()
        };
        let parent = HttpRouteParentRefs { name: gateway, namespace: Some(namespace), section_name: Some(section), ..HttpRouteParentRefs::default() };
        HttpRoute::new(name, HttpRouteSpec { hostnames: Some(vec![self.hostname.clone()]), parent_refs: Some(vec![parent]), rules: Some(vec![rule]) })
    }

    pub(crate) fn externals(&self, name: &str) -> impl Iterator<Item = (String, StableService)> {
        self.shares(name).filter_map(|(service, port, Share { backend, .. })| match backend {
            Backend::Service { .. } => None,
            Backend::External { .. } => Some((service, StableService { origin: Origin::Created { port }, backend })),
        })
    }

    fn shares(&self, route: &str) -> impl Iterator<Item = (String, NonZero<u16>, Share)> {
        let vacancy = self.split.is_empty().then(|| ("unavailable".to_owned(), Share { weight: NonZero::<u32>::MIN, backend: Backend::NOBODY }));
        self.split.clone().into_iter().chain(vacancy).map(move |(version, share)| match &share.backend {
            Backend::Service { name, port } => (name.clone(), *port, share),
            Backend::External { .. } => (format!("{route}-{version}"), Self::EXTERNAL_PORT, share),
        })
    }

    fn matches(&self) -> HttpRouteRulesMatches {
        let path = HttpRouteRulesMatchesPath { r#type: Some(HttpRouteRulesMatchesPathType::PathPrefix), value: Some(self.path.clone()) };
        HttpRouteRulesMatches { path: Some(path), ..HttpRouteRulesMatches::default() }
    }

    fn rival<'routes>(&self, name: &str, home: &Namespace, routes: &'routes [HttpRoute]) -> Option<&'routes HttpRoute> {
        let Listener { namespace, gateway, name: listener } = &self.listener;
        let matches = self.matches();
        let age = |route: &HttpRoute| (route.metadata.creation_timestamp.clone(), route.name_any());
        let own = routes.iter().find(|route| route.name_any() == name).map(age);
        routes.iter().filter(|other| !home.owner.owns(Some(other.labels())) && own.as_ref().is_none_or(|own| age(other) < *own)).find(|other| {
            let HttpRouteSpec { hostnames, parent_refs, rules } = &other.spec;
            let is_attached = parent_refs.iter().flatten().any(|parent| {
                let is_gateway = parent.name == *gateway && parent.namespace.as_ref().unwrap_or(&home.name) == namespace;
                is_gateway && parent.section_name.as_ref().is_none_or(|section| section == listener)
            });
            let is_same = hostnames.iter().flatten().any(|hostname| *hostname == self.hostname) && rules.iter().flatten().flat_map(|rule| rule.matches.iter().flatten()).any(|other| *other == matches);
            is_attached && is_same
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Namespace {
    pub async fn listener(&self, listener: &Listener) -> Result<ListenerStatus, KubernetesError> {
        let Listener { namespace, gateway, name } = listener;
        let home = self.cluster.namespace(namespace, self.owner.clone());
        let absent = || KubernetesError::Absent { object: ObjectName::of::<Gateway>(format!("{namespace}/{gateway}")) };
        let gateway = home.objects::<Gateway>().get_opt(gateway).await?.ok_or_else(absent)?;
        ListenerStatus::new(gateway, name).ok_or_else(|| KubernetesError::Absent { object: listener.object() })
    }

    pub async fn propose_routes(&self, routes: &BTreeMap<String, Route>) -> Result<BTreeMap<String, Vec<Finding>>, KubernetesError> {
        let current = &self.visible::<HttpRoute>(&ListParams::default()).await?;
        let proposing = routes.iter().map(async |(name, route)| {
            let unready = match self.listener(&route.listener).await {
                Ok(status) => status.unready.map(|reason| KubernetesError::Refused { object: route.listener.object(), reason: format!("its gateway does not serve yet: {reason}") }),
                Err(absent @ KubernetesError::Absent { .. }) => Some(absent),
                Err(failure) => failure.denied().map(|_| None)?,
            };
            let taken = route.rival(name, self, current).map(|rival| format!("{} has the same hostname and path, and came first", ObjectName::of::<HttpRoute>(rival.name_any())));
            let taken = taken.map(|reason| KubernetesError::Refused { object: ObjectName::of::<HttpRoute>(name), reason });
            let refused = self.rehearse(route.object(name)).await.into_iter().map(Finding::of);
            Ok::<_, KubernetesError>((name.clone(), unready.into_iter().chain(taken).map(Finding::Refused).map(Ok).chain(refused).collect::<Result<_, _>>()?))
        });
        join_all(proposing).await.into_iter().collect()
    }

    pub(crate) async fn lead(&self, name: &str, route: &Route, deadline: Instant) -> Result<(), KubernetesError> {
        self.apply(route.object(name)).await?;
        self.settle(name, deadline, |route: Option<HttpRoute>| route.map_or_else(|| ControlFlow::Continue("somebody removed it".to_owned()), |route| acceptance(&route))).await
    }
}

fn acceptance(route: &HttpRoute) -> ControlFlow<Result<(), KubernetesError>, String> {
    let conditions = route.status.iter().flat_map(|status| &status.parents).flat_map(|parent| &parent.conditions);
    let generation = route.metadata.generation;
    let invalid = reported(conditions.clone(), RouteConditionType::PartiallyInvalid, generation).filter(|condition| condition.status == TRUE);
    let refused = reported(conditions.clone(), RouteConditionType::Accepted, generation);
    let refused = refused.filter(|condition| condition.status == "False" && condition.reason != RouteConditionReason::Pending.to_string());
    match invalid.or(refused) {
        Some(refusal) => ControlFlow::Break(Err(KubernetesError::Refused { object: ObjectName::of::<HttpRoute>(route.name_any()), reason: explain(refusal) })),
        None => {
            let mut needed = [RouteConditionType::Accepted, RouteConditionType::ResolvedRefs].into_iter();
            needed.find_map(|kind| unmet(conditions.clone(), kind, generation)).map_or(ControlFlow::Break(Ok(())), ControlFlow::Continue)
        }
    }
}

fn unmet<'status>(conditions: impl IntoIterator<Item = &'status Condition>, kind: impl Display, generation: Option<i64>) -> Option<String> {
    reported(conditions, kind, generation).map_or_else(|| Some("nobody has looked at its newest state".to_owned()), |condition| (condition.status != TRUE).then(|| explain(condition)))
}

fn reported<'status>(conditions: impl IntoIterator<Item = &'status Condition>, kind: impl Display, generation: Option<i64>) -> Option<&'status Condition> {
    let kind = kind.to_string();
    conditions.into_iter().find(|condition| condition.type_ == kind && condition.observed_generation >= generation)
}

fn explain(Condition { message, reason, .. }: &Condition) -> String { format!("{message} ({reason})") }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use gateway_api::Duration;
