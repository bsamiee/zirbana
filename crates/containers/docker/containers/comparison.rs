use core::net::IpAddr;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use itertools::Itertools;
use oci_spec::image::Digest;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::containers::ports::requested;
use crate::containers::{ContainerSpec, fingerprint, labels};
use crate::errors::{DockerError, decode};
use crate::projects::Label;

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
    pub fn compare(&self, held: &ContainerInspectResponse) -> Result<Comparison, DockerError> {
        let unset = HostConfig::default();
        let [wanted, current] = [&self.body.host_config, &held.host_config].map(|host| host.as_ref().unwrap_or(&unset));
        let (fixed, update) = limit_changes(wanted, current)?;
        let ports = |host: &HostConfig| requested(Some(host)).collect::<BTreeSet<_>>();
        let changed = self
            .record_changes(held)?
            .into_iter()
            .chain(self.setting_changes(held)?)
            .chain(self.changes_environment(held)?.then(|| "Config.Env".to_owned()))
            .chain((ports(wanted) != ports(current)).then(|| "HostConfig.PortBindings".to_owned()))
            .chain(fixed);
        let is_dead = held.state.as_ref().and_then(|state| state.status) == Some(ContainerStateStatusEnum::DEAD);
        let differences = changed.map(|field| Difference::Field(field.into())).chain(is_dead.then_some(Difference::Dead));
        Ok(Comparison { differences: differences.unique().collect(), update })
    }

    // --- [RECORD]

    fn record_changes(&self, held: &ContainerInspectResponse) -> Result<Vec<String>, DockerError> {
        const DERIVED: [Label; 7] = [Label::Name, Label::Folder, Label::Readiness, Label::Uploads, Label::Home, Label::Session, Label::Engine];
        let namespace = &self.project.namespace;
        let (wanted, actual) = (self.labels()?, labels(held));
        let deadline = namespace.key(Label::Deadline);
        let declared = self.body.labels.iter().flat_map(HashMap::keys).filter(|key| **key != deadline).cloned();
        let compared = DERIVED.map(|label| namespace.key(label)).into_iter().chain(declared);
        let receipts = compared.filter(|key| wanted.get(key) != actual.and_then(|labels| labels.get(key))).map(|key| format!("Config.Labels.{key}"));
        let digests = |labels| decode::<BTreeMap<String, String>>("recorded configuration", namespace.value(labels, Label::ConfigHash)?.as_bytes()).ok();
        let fields = match (digests(Some(&wanted)), digests(actual)) {
            (Some(stated), Some(recorded)) => stated.keys().chain(recorded.keys()).filter(|field| stated.get(*field) != recorded.get(*field)).cloned().collect(),
            _ => vec!["Config".to_owned()],
        };
        Ok(receipts.chain(fields).collect())
    }

    // --- [LIVE_SETTINGS]

    fn setting_changes(&self, held: &ContainerInspectResponse) -> Result<Vec<String>, DockerError> {
        let stated = fields(&self.image.digest, &self.request())?;
        let live = sections(held.image.as_deref(), &held.config, held.host_config.as_ref())?;
        let inherits_command = self.body.entrypoint.as_ref().is_none_or(Vec::is_empty);
        let differs = |field: &str| {
            let [stated, live] = [&stated, &live].map(|settings| settings.get(field).unwrap_or(&Value::Null));
            match field.split_once("Config.").map_or(field, |(_, name)| name) {
                "CpuPercent" | "Env" | "ExposedPorts" | "Labels" | "Links" | "MemorySwappiness" | "NetworkingConfig" | "OomKillDisable" | "PortBindings" => false,
                "MaskedPaths" | "ReadonlyPaths" | "ShmSize" if empty(stated) => false,
                "Cmd" if inherits_command && empty(stated) => false,
                "Entrypoint" if stated.is_null() => false,
                "Cmd" | "Entrypoint" | "Shell" => stated != live && !(empty(stated) && empty(live)),
                "Healthcheck" => stated.as_object().into_iter().flatten().any(|(key, setting)| !empty(setting) && live.get(key) != Some(setting)),
                "LogConfig" | "Ulimits" | "Volumes" => !agrees(stated, live),
                _ => !agrees(stated, live) || extends(stated, live),
            }
        };
        Ok(stated.keys().chain(live.keys()).unique().filter(|field| differs(field)).cloned().collect())
    }

    fn changes_environment(&self, held: &ContainerInspectResponse) -> Result<bool, DockerError> {
        let (stated, live) = (self.body.env.as_deref(), held.config.as_ref().and_then(|config| config.env.as_deref()));
        let is_own = |entry: &str| states(stated, entry) && !self.provenance.variables.contains_key(variable(entry));
        let [wanted, current] = [stated, live].map(|entries| entries.into_iter().flatten().filter(|entry| is_own(entry)));
        let supplied = self.project.namespace.value(labels(held), Label::Inherited);
        let is_supplied = supplied.map(|supplied| fingerprint(&inherited(live, stated)).map(|digest| supplied == digest)).transpose()?;
        Ok(is_supplied == Some(false) || wanted.ne(current))
    }
}

// --- [FIELDS]

pub(super) fn fields(image: &Digest, body: &ContainerCreateBody) -> Result<BTreeMap<String, Value>, DockerError> {
    let mut config = ContainerCreateBody { image: None, labels: None, host_config: None, ..body.clone() };
    config.networking_config.iter_mut().flat_map(|config| config.endpoints_config.iter_mut().flat_map(HashMap::values_mut)).for_each(|endpoint| endpoint.network_id = None);
    let labelled = body.labels.iter().flat_map(HashMap::keys).collect::<BTreeSet<_>>();
    let labelled = (!labelled.is_empty()).then(|| ("Config.Labels".to_owned(), json!(labelled)));
    Ok(sections(Some(image.as_ref()), &config, body.host_config.as_ref())?.into_iter().chain(labelled).collect())
}

fn sections(image: Option<&str>, config: &impl Serialize, host: Option<&HostConfig>) -> Result<BTreeMap<String, Value>, DockerError> {
    let limits = object(&host.map(limits))?;
    let host = object(&host)?.into_iter().filter(|(field, _)| !limits.contains_key(field)).map(|(field, value)| (format!("HostConfig.{field}"), value));
    let config = object(config)?.into_iter().map(|(field, value)| (format!("Config.{field}"), value));
    Ok(config.chain(host).chain([("Image".to_owned(), json!(image))]).collect())
}

fn object(settings: &impl Serialize) -> Result<Map<String, Value>, DockerError> {
    match serde_json::to_value(settings)? {
        Value::Object(fields) => Ok(fields),
        _ => Ok(Map::new()),
    }
}

// --- [ENVIRONMENT]

pub(super) fn inherited<'env>(environment: Option<&'env [String]>, stated: Option<&[String]>) -> BTreeSet<&'env String> {
    environment.into_iter().flatten().filter(|entry| !states(stated, entry)).collect()
}

fn states(stated: Option<&[String]>, entry: &str) -> bool { stated.into_iter().flatten().any(|own| variable(own) == variable(entry)) }

pub(super) fn variable(entry: &str) -> &str { entry.split_once('=').map_or(entry, |(name, _)| name) }

// --- [AGREEMENT]

pub(crate) fn agrees(stated: &Value, live: &Value) -> bool {
    match (stated, live) {
        (Value::Null, _) => true,
        (_, Value::Null) => empty(stated),
        (Value::String(text), _) if text.is_empty() => true,
        (Value::String(stated), Value::String(live)) => stated == live || is_rewritten(stated, live),
        (Value::Object(stated), Value::Object(live)) => stated.iter().all(|(key, value)| live.get(key).map_or_else(|| empty(value), |live| agrees(value, live))),
        (Value::Array(stated), Value::Array(live)) => stated.iter().all(|value| live.iter().any(|live| agrees(value, live))),
        _ => stated == live,
    }
}

fn extends(stated: &Value, live: &Value) -> bool {
    let is_supplied = |entry: &Value| empty(entry) || entry.pointer("/VolumeOptions/NoCopy") == Some(&Value::Bool(true)) || entry.as_str().is_some_and(|option| option.starts_with("label="));
    match live {
        Value::Bool(is_set) => *is_set && stated.is_null(),
        Value::Array(entries) => entries.iter().any(|entry| !is_supplied(entry) && !stated.as_array().into_iter().flatten().any(|stated| agrees(stated, entry))),
        Value::Object(entries) => entries.keys().any(|key| stated.get(key).is_none()),
        _ => false,
    }
}

fn is_rewritten(stated: &str, live: &str) -> bool {
    (stated, live) == ("default", "bridge")
        || [stated, live].iter().all(|mode| mode.starts_with("container:"))
        || stated.parse::<IpAddr>().is_ok_and(|address| live.parse::<IpAddr>() == Ok(address))
        || Path::new(stated).normalize_lexically().is_ok_and(|path| path == Path::new(live))
}

fn empty(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.iter().all(empty),
        Value::Object(entries) => entries.values().all(empty),
        _ => value.as_i64() == Some(0),
    }
}

// --- [LIMITS]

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

fn limit_changes(wanted: &HostConfig, held: &HostConfig) -> Result<(Vec<String>, Option<ContainerUpdateBody>), DockerError> {
    const UNLIMITED: i64 = -1;
    let default = wanted.memory.map(|limit| match held.memory_swap {
        Some(UNLIMITED) => UNLIMITED,
        _ => limit.saturating_mul(2),
    });
    let update = ContainerUpdateBody { memory_swap: wanted.memory_swap.filter(|&limit| limit != 0).or(default), ..limits(wanted) };
    let [stated, live] = [object(&update)?, object(&limits(held))?].map(|limits| limits.into_iter().filter(|(_, limit)| !empty(limit)).collect::<Map<_, _>>());
    let changed = stated.keys().chain(live.keys()).unique().filter(|field| stated.get(*field) != live.get(*field)).collect::<Vec<_>>();
    let devices = |limits: Option<&Value>| limits.and_then(Value::as_array).into_iter().flatten().map(|device| device["Path"].clone()).collect::<Vec<_>>();
    let applies = |field: &str| match stated.get(field) {
        None => false,
        Some(limit) if field == "MemorySwap" => *limit != UNLIMITED,
        limit => devices(live.get(field)).iter().all(|path| devices(limit).contains(path)),
    };
    let fixed = changed.iter().filter(|field| !applies(field)).map(|field| format!("HostConfig.{field}")).collect();
    Ok((fixed, (!changed.is_empty()).then_some(update)))
}
