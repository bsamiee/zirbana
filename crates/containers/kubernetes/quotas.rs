use std::collections::BTreeMap;

use itertools::Itertools;
use k8s_openapi::api::core::v1::{Container, PodSpec, ResourceQuota, ResourceRequirements, ScopedResourceSelectorRequirement};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement;
use kube::ResourceExt;
use kube::api::ListParams;
use kube::core::{Expression, SelectorExt};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{copies} copies fit, as {object} {reason}")]
pub struct Room {
    pub copies: usize,
    pub object: ObjectName,
    pub reason: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LIMITS]

impl Namespace {
    pub(crate) async fn quotas(&self, pod: &PodSpec, left: fn(Decimal, Decimal) -> Decimal) -> Result<Vec<Room>, KubernetesError> {
        let (demand, scopes) = (demand(pod)?, scopes(pod));
        let quotas = self.objects::<ResourceQuota>().list(&ListParams::default()).await?;
        let rooms = quotas.iter().filter(|quota| covers(quota, &scopes)).map(|quota| {
            let status = quota.status.clone().unwrap_or_default();
            let (hard, used) = (amounts(status.hard.as_ref())?, amounts(status.used.as_ref())?);
            let limited = hard.into_iter().filter_map(|(resource, limit)| {
                let needed = *demand.get(&resource)?;
                let left = left(limit, used.get(&resource).copied().unwrap_or_default());
                let copies = left.checked_div(needed).map_or(usize::MAX, |copies| copies.max(Decimal::ZERO).to_usize().unwrap_or(usize::MAX));
                let reason = format!("has {} {resource} for them, and each copy needs {}", left.normalize(), needed.normalize());
                Some(Room { copies, object: ObjectName::of::<ResourceQuota>(quota.name_any()), reason })
            });
            Ok::<_, KubernetesError>(limited.collect::<Vec<_>>())
        });
        rooms.flatten_ok().collect()
    }
}

// --- [DEMAND]

pub(crate) fn quantity(text: &str) -> Result<Decimal, KubernetesError> {
    const DECIMAL: [&str; 10] = ["n", "u", "m", "", "k", "M", "G", "T", "P", "E"];
    const BINARY: [&str; 7] = ["", "Ki", "Mi", "Gi", "Ti", "Pi", "Ei"];
    let parsed = || {
        let (number, suffix) = text.split_at_checked(text.find(|character: char| character.is_ascii_alphabetic()).unwrap_or(text.len()))?;
        let rank = |units: &[&str]| units.iter().position(|&unit| unit == suffix).and_then(|rank| u32::try_from(rank).ok());
        let decimal = || Decimal::try_from_i128_with_scale(1000_i128.checked_pow(rank(&DECIMAL)?)?, 9).ok();
        let unit = decimal().or_else(|| 1024_u64.checked_pow(rank(&BINARY)?).map(Decimal::from));
        unit.map_or_else(|| Decimal::from_scientific(text).ok(), |unit| number.parse::<Decimal>().ok()?.checked_mul(unit))
    };
    parsed().ok_or_else(|| KubernetesError::Unreadable { value: text.to_owned(), expected: "quantity of a resource" })
}

pub(crate) fn requests(pod: &PodSpec) -> Result<BTreeMap<String, Decimal>, KubernetesError> {
    let requests = total(pod, |resources| resources.requests.as_ref())?;
    Ok(requests.into_iter().chain([("pods".to_owned(), Decimal::ONE)]).collect())
}

pub(crate) fn amounts(quantities: Option<&BTreeMap<String, Quantity>>) -> Result<BTreeMap<String, Decimal>, KubernetesError> {
    quantities.into_iter().flatten().map(|(resource, Quantity(amount))| Ok((resource.clone(), quantity(amount)?))).collect()
}

fn demand(pod: &PodSpec) -> Result<BTreeMap<String, Decimal>, KubernetesError> {
    let requested = requests(pod)?.into_iter().flat_map(|(resource, amount)| [(format!("requests.{resource}"), amount), (resource, amount)]);
    let limited = total(pod, |resources| resources.limits.as_ref())?.into_iter().map(|(resource, amount)| (format!("limits.{resource}"), amount));
    Ok(requested.chain(limited).chain([("count/pods".to_owned(), Decimal::ONE)]).collect())
}

fn total(pod: &PodSpec, part: impl Fn(&ResourceRequirements) -> Option<&BTreeMap<String, Quantity>>) -> Result<BTreeMap<String, Decimal>, KubernetesError> {
    let read = |container: &Container| amounts(container.resources.as_ref().and_then(&part));
    let (sidecars, preparing) = pod.init_containers.iter().flatten().partition::<Vec<_>, _>(|container| container.restart_policy.as_deref() == Some("Always"));
    let running = pod.containers.iter().chain(sidecars).map(read).collect::<Result<Vec<_>, _>>()?;
    let preparing = preparing.into_iter().map(read).collect::<Result<Vec<_>, _>>()?;
    let peak = running.into_iter().flatten().into_grouping_map().sum().into_iter().chain(preparing.into_iter().flatten()).into_grouping_map().max();
    Ok(peak.into_iter().chain(amounts(pod.overhead.as_ref())?).into_grouping_map().sum().into_iter().collect())
}

// --- [SCOPES]

fn scopes(pod: &PodSpec) -> BTreeMap<String, String> {
    let is_measured = |resources: &ResourceRequirements| resources.limits.iter().chain(&resources.requests).any(|amounts| amounts.contains_key("cpu") || amounts.contains_key("memory"));
    let duration = if pod.active_deadline_seconds.is_some() { "Terminating" } else { "NotTerminating" };
    let quality = if pod.containers.iter().filter_map(|container| container.resources.as_ref()).any(is_measured) { "NotBestEffort" } else { "BestEffort" };
    let class = pod.priority_class_name.iter().map(|class| ("PriorityClass".to_owned(), class.clone()));
    [duration, quality].map(|scope| (scope.to_owned(), String::new())).into_iter().chain(class).collect()
}

fn covers(quota: &ResourceQuota, scopes: &BTreeMap<String, String>) -> bool {
    let spec = quota.spec.iter();
    let named = spec.clone().flat_map(|spec| spec.scopes.iter().flatten()).map(|scope| Ok(Expression::Exists(scope.clone())));
    let selected = spec.filter_map(|spec| spec.scope_selector.as_ref()?.match_expressions.as_ref()).flatten().cloned();
    let selected = selected.map(|ScopedResourceSelectorRequirement { operator, scope_name: key, values }| Expression::try_from(LabelSelectorRequirement { key, operator, values }));
    named.chain(selected).all(|scope| scope.is_ok_and(|scope| scope.matches(scopes)))
}
