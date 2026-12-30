use core::cmp::Reverse;
use core::fmt::Display;
use core::net::IpAddr;
use core::num::NonZero;
use core::ops::ControlFlow;
use std::collections::BTreeMap;
use std::io::ErrorKind;

use futures::future::join_all;
use gateway_api::constants::{GatewayConditionType, RouteConditionReason, RouteConditionType};
use gateway_api::gateways::{Gateway, GatewayStatusAddresses};
use gateway_api::httproutes::{
    HttpRoute, HttpRouteParentRefs, HttpRouteRules, HttpRouteRulesBackendRefs, HttpRouteRulesMatches, HttpRouteRulesMatchesPath, HttpRouteRulesMatchesPathType, HttpRouteRulesTimeouts, HttpRouteSpec,
};
use http::uri::Scheme;
use itertools::Itertools;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kube::ResourceExt;
use kube::api::ListParams;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use tokio::time::Instant;

use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::services::{Backend, Origin, StableService};

// --- [VALUES] --------------------------------------------------------------------------

const TRUE: &str = "True";
const FALSE: &str = "False";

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
        let unready = [status.conditions, conditions].into_iter().find_map(|conditions| {
            let conditions = conditions.unwrap_or_default();
            let programmed = reported(&conditions, GatewayConditionType::Programmed, gateway.metadata.generation);
            programmed.map_or_else(|| Some("nobody has looked at its newest state".to_owned()), |condition| (condition.status != TRUE).then(|| explain(condition)))
        });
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Split(pub BTreeMap<String, Share>);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Share {
    pub weight: NonZero<u32>,
    pub backend: Backend,
}

impl Split {
    #[must_use]
    pub fn leading(&self, former: Option<&Backend>) -> Option<&Backend> {
        let leads = |share: &Share| former.is_some_and(|former| former.meets(&share.backend));
        self.0.iter().max_by_key(|(version, share)| (share.weight, leads(share), Reverse(*version))).map(|(_, share)| &share.backend)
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
    pub split: Split,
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
        let vacancy = self.split.0.is_empty().then(|| ("unavailable".to_owned(), Share { weight: NonZero::<u32>::MIN, backend: Backend::NOBODY }));
        self.split.0.clone().into_iter().chain(vacancy).map(move |(version, share)| match &share.backend {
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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum RouteObstacle {
    #[display("{_0}")]
    Refused(String),
    #[display("{_0} does not exist")]
    Absent(ObjectName),
    #[display("its gateway does not serve yet: {_0}")]
    Unready(String),
    #[display("{_0} has the same hostname and path, and came first")]
    Taken(ObjectName),
}

impl TryFrom<KubernetesError> for RouteObstacle {
    type Error = KubernetesError;

    fn try_from(failure: KubernetesError) -> Result<Self, Self::Error> {
        match (failure.kind(), failure) {
            (_, KubernetesError::Absent { object }) => Ok(Self::Absent(object)),
            (ErrorKind::AlreadyExists | ErrorKind::InvalidInput | ErrorKind::NotFound | ErrorKind::PermissionDenied, failure) => Ok(Self::Refused(failure.to_string())),
            (_, failure) => Err(failure),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("route `{route}`: {obstacle}")]
pub struct RouteRefusal {
    pub route: String,
    pub obstacle: RouteObstacle,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Namespace {
    pub async fn listener(&self, listener: &Listener) -> Result<ListenerStatus, KubernetesError> {
        let Listener { namespace, gateway, name } = listener;
        let home = self.cluster.namespace(namespace, self.owner.clone());
        let absent = || KubernetesError::Absent { object: ObjectName::of::<Gateway>(format!("{namespace}/{gateway}")) };
        let gateway = home.objects::<Gateway>().get_opt(gateway).await?.ok_or_else(absent)?;
        ListenerStatus::new(gateway, name).ok_or_else(|| KubernetesError::Absent { object: ObjectName { kind: "Listener".to_owned(), name: listener.to_string() } })
    }

    pub async fn propose_routes(&self, routes: &BTreeMap<String, Route>) -> Result<Vec<RouteRefusal>, KubernetesError> {
        let current = match self.objects::<HttpRoute>().list(&ListParams::default()).await.map_err(KubernetesError::from) {
            Err(failure) if matches!(failure.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied) => Vec::new(),
            routes => routes?.items,
        };
        let current = &current;
        let refusals = routes.iter().map(async |(name, route)| {
            let listener = match self.listener(&route.listener).await {
                Ok(status) => status.unready.map(RouteObstacle::Unready),
                Err(failure) if failure.kind() == ErrorKind::PermissionDenied => None,
                Err(failure) => Some(failure.try_into()?),
            };
            let rival = route.rival(name, self, current).map(|rival| RouteObstacle::Taken(ObjectName::of::<HttpRoute>(rival.name_any())));
            let refused = self.rehearse(route.object(name)).await.into_iter().map(RouteObstacle::try_from).collect::<Result<Vec<_>, _>>()?;
            let obstacles = [listener, rival].into_iter().flatten().chain(refused);
            Ok::<_, KubernetesError>(obstacles.map(|obstacle| RouteRefusal { route: name.clone(), obstacle }).collect_vec())
        });
        join_all(refusals).await.into_iter().flatten_ok().collect()
    }

    pub(crate) async fn accepted(&self, name: &str, deadline: Instant) -> Result<(), KubernetesError> {
        self.settle(name, deadline, |route: Option<HttpRoute>| route.map_or_else(|| ControlFlow::Continue("somebody removed it".to_owned()), |route| acceptance(&route))).await
    }
}

fn acceptance(route: &HttpRoute) -> ControlFlow<Result<(), KubernetesError>, String> {
    let conditions = route.status.iter().flat_map(|status| &status.parents).flat_map(|parent| &parent.conditions);
    let [accepted, resolved, invalid] =
        [RouteConditionType::Accepted, RouteConditionType::ResolvedRefs, RouteConditionType::PartiallyInvalid].map(|kind| reported(conditions.clone(), kind, route.metadata.generation));
    let is_true = |condition: &&Condition| condition.status == TRUE;
    let refused = accepted.filter(|condition| condition.status == FALSE && condition.reason != RouteConditionReason::Pending.to_string());
    match (invalid.filter(is_true).or(refused), accepted, resolved) {
        (Some(refusal), ..) => ControlFlow::Break(Err(KubernetesError::Refused { object: ObjectName::of::<HttpRoute>(route.name_any()), reason: explain(refusal) })),
        (None, Some(accepted), Some(resolved)) if is_true(&accepted) && is_true(&resolved) => ControlFlow::Break(Ok(())),
        (None, accepted, resolved) => {
            let pending = [accepted, resolved].into_iter().flatten().find(|condition| !is_true(condition));
            ControlFlow::Continue(pending.map_or_else(|| "its gateway has not looked at its newest state".to_owned(), explain))
        }
    }
}

fn reported<'status>(conditions: impl IntoIterator<Item = &'status Condition>, kind: impl Display, generation: Option<i64>) -> Option<&'status Condition> {
    let kind = kind.to_string();
    conditions.into_iter().find(|condition| condition.type_ == kind && condition.observed_generation >= generation)
}

fn explain(Condition { message, reason, .. }: &Condition) -> String { format!("{message} ({reason})") }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use gateway_api::Duration;
