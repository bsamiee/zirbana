use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use bollard::models::{ContainerCreateBody, ContainerUpdateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use itertools::{Either, Itertools};
use serde::Serialize;
use serde_json::{Map, Value};
use zirbana_registry::sha256;

use super::{Container, State, specification::ContainerSpec};
use crate::errors::{DockerError, decode};
use crate::ownership::{Label, Namespace, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, derive_more::Display)]
pub enum Difference {
    #[display("{_0}")]
    Field(Cow<'static, str>),
    #[display("Docker could not remove the previous container")]
    Dead,
    #[display("it has to start again")]
    PendingRestart,
    #[display("a member it starts after is replaced")]
    Dependency,
    #[display("its files changed")]
    Files,
}

impl Difference {
    pub const IMAGE: Self = Self::Field(Cow::Borrowed("Image"));
    pub const NETWORKS: Self = Self::Field(Cow::Borrowed("NetworkSettings.Networks"));
    pub(crate) const NAME: Self = Self::Field(Cow::Borrowed("Name"));
}

#[must_use]
#[derive(Debug, Clone, PartialEq)]
pub struct Comparison {
    pub differences: Vec<Difference>,
    pub update: Option<ContainerUpdateBody>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ContainerSpec {
    pub fn compare(&self, project: &Project, container: &Container) -> Result<Comparison, DockerError> {
        let unset = HostConfig::default();
        let [wanted, current] = [&self.body.host_config, &container.inspection.host_config].map(|host| host.as_ref().unwrap_or(&unset));
        let (fixed, update) = limit_changes(wanted, current)?;
        let changed = differing(&project.namespace, &self.labels(project)?, container.labels()).into_iter().chain(fixed);
        let image: &str = self.image.digest.as_ref();
        let runs_another = container.inspection.image.as_deref().is_some_and(|held| held != image).then_some(Difference::IMAGE);
        let dead = matches!(container.state, State::Dead(_)).then_some(Difference::Dead);
        Ok(Comparison { differences: changed.map(|field| Difference::Field(field.into())).chain(runs_another).chain(dead).unique().collect(), update })
    }

    pub(super) fn settings(&self) -> Result<impl Iterator<Item = (String, Value)>, DockerError> {
        let (host, config) = (self.body.host_config.as_ref(), ContainerCreateBody { image: None, labels: None, host_config: None, networking_config: None, ..self.request() });
        let limits = object(&host.map(limits))?;
        let host = object(&host)?.into_iter().filter(move |(field, _)| !limits.contains_key(field)).map(|(field, value)| (format!("HostConfig.{field}"), value));
        let config = object(&config)?.into_iter().map(|(field, value)| (format!("Config.{field}"), value));
        Ok(config.chain(host).chain([("Image".to_owned(), Value::String(self.image.digest.to_string()))]))
    }
}

// --- [RECORD]

pub(crate) fn record(settings: impl IntoIterator<Item = (String, Value)>) -> Result<String, DockerError> {
    let digests = settings.into_iter().map(|(field, value)| Ok::<_, DockerError>((field, sha256(&serde_jcs::to_vec(&value)?).digest().to_owned())));
    Ok(serde_json::to_string(&digests.collect::<Result<BTreeMap<_, _>, _>>()?)?)
}

pub(crate) fn differing(namespace: &Namespace, stated: &HashMap<String, String>, held: Option<&HashMap<String, String>>) -> Vec<String> {
    let digests = |record: &str| decode::<BTreeMap<String, String>>("record of a container or network", record.as_bytes()).ok();
    let [stated, held] = [Some(stated), held].map(|labels| namespace.value(labels, Label::ConfigHash).and_then(digests).unwrap_or_default());
    stated.keys().chain(held.keys()).unique().filter(|field| stated.get(*field) != held.get(*field)).cloned().collect()
}

pub(crate) fn object(settings: &impl Serialize) -> Result<Map<String, Value>, DockerError> {
    match serde_json::to_value(settings)? {
        Value::Object(fields) => Ok(fields),
        _ => Ok(Map::new()),
    }
}

// --- [LIMITS]

fn is_empty_setting(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.iter().all(is_empty_setting),
        Value::Object(entries) => entries.values().all(is_empty_setting),
        _ => value.as_i64() == Some(0),
    }
}

fn limits(host: &HostConfig) -> ContainerUpdateBody {
    let host = host.clone();
    let RestartPolicy { name, maximum_retry_count } = host.restart_policy.unwrap_or_default();
    ContainerUpdateBody {
        blkio_device_read_bps: host.blkio_device_read_bps,
        blkio_device_read_iops: host.blkio_device_read_iops,
        blkio_device_write_bps: host.blkio_device_write_bps,
        blkio_device_write_iops: host.blkio_device_write_iops,
        blkio_weight: host.blkio_weight,
        blkio_weight_device: host.blkio_weight_device,
        cpu_period: host.cpu_period,
        cpu_quota: host.cpu_quota,
        cpu_realtime_period: host.cpu_realtime_period,
        cpu_realtime_runtime: host.cpu_realtime_runtime,
        cpu_shares: host.cpu_shares,
        cpuset_cpus: host.cpuset_cpus,
        cpuset_mems: host.cpuset_mems,
        memory: host.memory,
        memory_reservation: host.memory_reservation,
        memory_swap: host.memory_swap,
        nano_cpus: host.nano_cpus,
        pids_limit: host.pids_limit.filter(|&limit| limit > 0).or(Some(-1)),
        restart_policy: Some(RestartPolicy {
            name: name.filter(|name| *name != RestartPolicyNameEnum::EMPTY).or(Some(RestartPolicyNameEnum::NO)),
            maximum_retry_count: maximum_retry_count.or(Some(0)),
        }),
        ..ContainerUpdateBody::default()
    }
}

fn limit_changes(wanted: &HostConfig, current: &HostConfig) -> Result<(Vec<String>, Option<ContainerUpdateBody>), DockerError> {
    const UNLIMITED: i64 = -1;
    let default = wanted.memory.map(|limit| match current.memory_swap {
        Some(UNLIMITED) => UNLIMITED,
        _ => limit.saturating_mul(2),
    });
    let stated = ContainerUpdateBody { memory_swap: wanted.memory_swap.filter(|&limit| limit != 0).or(default), ..limits(wanted) };
    let [stated, live] = [object(&stated)?, object(&limits(current))?].map(|limits| limits.into_iter().filter(|(_, limit)| !is_empty_setting(limit)).collect::<Map<_, _>>());
    let changed = stated.keys().chain(live.keys()).unique().filter(|field| stated.get(*field) != live.get(*field));
    let is_ruled = |rules: &Value, device: &Value| rules.as_array().into_iter().flatten().any(|rule| rule["Path"] == device["Path"]);
    let (update, fixed): (Map<_, _>, Vec<_>) = changed.partition_map(|field| match (stated.get(field), live.get(field)) {
        (None, Some(Value::Array(_))) => Either::Left((field.clone(), Value::Array(Vec::new()))),
        (Some(rules), Some(Value::Array(devices))) if devices.iter().all(|device| is_ruled(rules, device)) => Either::Left((field.clone(), rules.clone())),
        (Some(limit), None | Some(Value::Number(_) | Value::Object(_) | Value::String(_))) if field != "MemorySwap" || *limit != UNLIMITED => Either::Left((field.clone(), limit.clone())),
        _ => Either::Right(format!("HostConfig.{field}")),
    });
    let update = (!update.is_empty()).then(|| serde_path_to_error::deserialize(Value::Object(update))).transpose();
    Ok((fixed, update.map_err(|source| DockerError::malformed("limits of a container", source))?))
}
