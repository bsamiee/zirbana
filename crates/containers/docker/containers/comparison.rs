use core::net::IpAddr;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use itertools::Itertools;
use oci_spec::image::Digest;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::containers::ports::{ContainerPort, requested};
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
        let [stated, recorded] = [Some(&wanted), actual].map(|labels| namespace.value(labels, Label::ConfigHash));
        let fields = (stated != recorded).then(|| changed_fields(stated, recorded));
        Ok(receipts.chain(fields.into_iter().flatten()).collect())
    }

    // --- [LIVE_SETTINGS]

    fn setting_changes(&self, held: &ContainerInspectResponse) -> Result<Vec<String>, DockerError> {
        let stated = fields(&self.image.digest, &comparable(self.request()))?;
        let live = sections(held.image.as_deref(), &held.config, held.host_config.clone().map(comparable_host).as_ref())?;
        let differs = |field: &str, value: &Value| {
            let live = live.get(field).unwrap_or(&Value::Null);
            !match field {
                "Config.Cmd" | "Config.Entrypoint" | "Config.OnBuild" | "Config.Shell" => value == live || empty(value) && empty(live),
                "Config.Healthcheck" => value.as_object().into_iter().flatten().all(|(key, setting)| empty(setting) || live.get(key) == Some(setting)),
                _ => agrees(value, live),
            }
        };
        let changed = stated.iter().filter(|(field, value)| differs(field, value)).map(|(field, _)| field);
        let unstated = live.iter().filter(|(field, value)| **value == Value::Bool(true) && !stated.contains_key(*field)).map(|(field, _)| field);
        Ok(changed.chain(unstated).cloned().collect())
    }

    fn changes_environment(&self, held: &ContainerInspectResponse) -> Result<bool, DockerError> {
        let (stated, live) = (self.body.env.as_deref(), held.config.as_ref().and_then(|config| config.env.as_deref()));
        let own = stated.into_iter().flatten().map(|entry| variable(entry)).filter(|name| !self.provenance.variables.contains_key(*name)).collect::<BTreeSet<_>>();
        let [wanted, current] = [stated, live].map(|entries| entries.into_iter().flatten().filter(|entry| own.contains(variable(entry))));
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

fn changed_fields(stated: Option<&str>, recorded: Option<&str>) -> Vec<String> {
    let digests = |record: Option<&str>| decode::<BTreeMap<String, String>>("recorded configuration", record?.as_bytes()).ok();
    match (digests(stated), digests(recorded)) {
        (Some(stated), Some(recorded)) => stated.keys().chain(recorded.keys()).filter(|field| stated.get(*field) != recorded.get(*field)).unique().cloned().collect(),
        _ => vec!["Config".to_owned()],
    }
}

// --- [ENVIRONMENT]

pub(super) fn inherited<'env>(environment: Option<&'env [String]>, stated: Option<&[String]>) -> BTreeSet<&'env String> {
    let own = stated.into_iter().flatten().map(|entry| variable(entry)).collect::<BTreeSet<_>>();
    environment.into_iter().flatten().filter(|entry| !own.contains(variable(entry))).collect()
}

pub(super) fn variable(entry: &str) -> &str { entry.split_once('=').map_or(entry, |(name, _)| name) }

// --- [NORMALIZATION]

fn comparable(request: ContainerCreateBody) -> ContainerCreateBody {
    let inherits_command = [&request.cmd, &request.entrypoint].into_iter().all(|words| words.as_ref().is_none_or(Vec::is_empty));
    let port = |key: String| ContainerPort::parse(&key).map_or(key, |port| port.to_string());
    let folder = |path: String| Path::new(&path).normalize_lexically().ok().and_then(|path| path.into_os_string().into_string().ok()).unwrap_or(path);
    ContainerCreateBody {
        labels: None,
        env: None,
        networking_config: None,
        cmd: request.cmd.filter(|_| !inherits_command),
        entrypoint: match request.entrypoint {
            Some(words) if words == [""] => Some(Vec::new()),
            stated => stated,
        },
        exposed_ports: request.exposed_ports.map(|ports| ports.into_iter().map(port).collect()),
        working_dir: request.working_dir.map(folder),
        host_config: request.host_config.map(comparable_host),
        ..request
    }
}

fn comparable_host(host: HostConfig) -> HostConfig {
    let mode = |mode: String| match mode.split_once(':') {
        Some((kind @ "container", _)) => kind.to_owned(),
        None if mode == "default" => "bridge".to_owned(),
        _ => mode,
    };
    let server = |address: String| address.parse::<IpAddr>().map_or(address, |address| address.to_string());
    HostConfig {
        cpu_percent: None,
        links: None,
        memory_swappiness: None,
        oom_kill_disable: None,
        port_bindings: None,
        dns: host.dns.map(|servers| servers.into_iter().map(server).collect()),
        ipc_mode: host.ipc_mode.map(mode),
        network_mode: host.network_mode.map(mode),
        pid_mode: host.pid_mode.map(mode),
        shm_size: host.shm_size.filter(|&size| size != 0),
        ..host
    }
}

pub(crate) fn agrees(stated: &Value, live: &Value) -> bool {
    match (stated, live) {
        (_, Value::Null) => empty(stated),
        (Value::String(text), _) if text.is_empty() => true,
        (Value::Object(stated), Value::Object(live)) => stated.iter().all(|(key, value)| live.get(key).map_or_else(|| empty(value), |live| agrees(value, live))),
        (Value::Array(stated), Value::Array(live)) => stated.iter().all(|value| live.iter().any(|live| agrees(value, live))),
        _ => stated == live,
    }
}

fn empty(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(entries) => entries.values().all(empty),
        _ => value.as_i64() == Some(0),
    }
}

// --- [LIMITS]

fn limits(host: &HostConfig) -> ContainerUpdateBody {
    let host = host.clone();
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
        pids_limit: host.pids_limit,
        restart_policy: host.restart_policy,
        ..ContainerUpdateBody::default()
    }
}

fn effective_limits(host: &HostConfig, memory_swap: Option<i64>) -> Result<Map<String, Value>, DockerError> {
    let RestartPolicy { name, maximum_retry_count } = host.restart_policy.clone().unwrap_or_default();
    let name = name.filter(|name| *name != RestartPolicyNameEnum::EMPTY).unwrap_or(RestartPolicyNameEnum::NO);
    let restart_policy = RestartPolicy { name: Some(name), maximum_retry_count: Some(maximum_retry_count.unwrap_or_default()) };
    let pids_limit = host.pids_limit.filter(|&limit| limit > 0).unwrap_or(-1);
    let mut fields = object(&ContainerUpdateBody { memory_swap, pids_limit: Some(pids_limit), restart_policy: Some(restart_policy), ..limits(host) })?;
    fields.retain(|_, value| !empty(value));
    Ok(fields)
}

fn limit_changes(wanted: &HostConfig, held: &HostConfig) -> Result<(Vec<String>, Option<ContainerUpdateBody>), DockerError> {
    const UNLIMITED: i64 = -1;
    let default = wanted.memory.map(|limit| match held.memory_swap {
        Some(UNLIMITED) => UNLIMITED,
        _ => limit.saturating_mul(2),
    });
    let wanted = effective_limits(wanted, wanted.memory_swap.filter(|&limit| limit != 0).or(default))?;
    let held = effective_limits(held, held.memory_swap)?;
    let differs = |field: &&String| !wanted.get(*field).zip(held.get(*field)).is_some_and(|(wanted, held)| agrees(wanted, held) && agrees(held, wanted));
    let paths = |devices: Option<&Value>| devices.and_then(Value::as_array).into_iter().flatten().filter_map(|device| device.get("Path")).cloned().collect::<Vec<_>>();
    let applies = |field: &&String| match (field.as_str(), wanted.get(*field)) {
        (_, None) => false,
        ("MemorySwap", Some(limit)) => *limit != UNLIMITED,
        (_, limit) => paths(held.get(*field)).iter().all(|path| paths(limit).contains(path)),
    };
    let (live, fixed): (Vec<_>, Vec<_>) = wanted.keys().chain(held.keys()).unique().filter(differs).partition(applies);
    let beside_memory = live.iter().any(|field| *field == "Memory").then(|| wanted.get_key_value("MemorySwap")).flatten();
    let changes = live.into_iter().filter_map(|field| wanted.get_key_value(field)).chain(beside_memory).map(|(field, limit)| (field.clone(), limit.clone())).collect::<Map<_, _>>();
    let update = (!changes.is_empty()).then(|| serde_path_to_error::deserialize(Value::Object(changes)));
    let update = update.transpose().map_err(|source| DockerError::Decode { subject: "limits of a container".to_owned(), source })?;
    Ok((fixed.into_iter().map(|field| format!("HostConfig.{field}")).collect(), update))
}
