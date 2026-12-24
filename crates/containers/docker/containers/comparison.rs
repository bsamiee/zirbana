use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use itertools::Itertools;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::containers::{ContainerSpec, fingerprint, labels, ports};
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDED_CONFIGURATION]

impl ContainerSpec {
    pub fn differences(&self, held: &ContainerInspectResponse) -> Result<Vec<Difference>, DockerError> {
        const COMPARED: [Label; 11] =
            [Label::Name, Label::Folder, Label::Readiness, Label::Uploads, Label::Time, Label::Renew, Label::Expiry, Label::Home, Label::Session, Label::Engine, Label::Manager];
        let namespace = &self.project.namespace;
        let (wanted, actual) = (self.labels()?, labels(held));
        let differs = |key: &String| wanted.get(key) != actual.and_then(|labels| labels.get(key));
        let [configuration, image, deadline] = [Label::ConfigHash, Label::Image, Label::Deadline].map(|label| namespace.key(label));
        let compared = COMPARED.map(|label| namespace.key(label)).into_iter().chain(self.body.labels.iter().flat_map(|declared| declared.keys().filter(|key| **key != deadline).cloned()));
        let receipts = compared.filter(differs).map(|key| Difference::Field(format!("Config.Labels.{key}").into()));
        let digests = |labels: Option<&HashMap<String, String>>| decode::<BTreeMap<String, String>>(&configuration, labels?.get(&configuration)?.as_bytes()).ok();
        let changed = match (digests(Some(&wanted)), digests(actual)) {
            (Some(stated), Some(recorded)) => stated.keys().chain(recorded.keys()).filter(|field| stated.get(*field) != recorded.get(*field)).cloned().collect(),
            _ => vec!["Config".to_owned()],
        };
        let (config, host) = (object(&held.config)?, object(&held.host_config)?);
        let matches_live = |field: &str, value: &Value| {
            let (section, name) = field.split_once('.').unwrap_or_default();
            let live = if section == "HostConfig" { host.get(name) } else { config.get(name) }.unwrap_or(&Value::Null);
            match name {
                "" | "NetworkingConfig" | "Env" | "PortBindings" => true,
                "User" | "WorkingDir" | "StopSignal" if empty(value) => true,
                "Cmd" if empty(value) && self.body.entrypoint.as_ref().is_none_or(Vec::is_empty) => true,
                "Entrypoint" if *value == json!([""]) => empty(live),
                "Cmd" | "Entrypoint" | "OnBuild" | "Shell" => value == live || empty(value) && empty(live),
                "Healthcheck" => value.as_object().into_iter().flatten().all(|(key, setting)| empty(setting) || live.get(key) == Some(setting)),
                _ => agrees(value, live),
            }
        };
        let tampered = fields(&self.image.reference, &self.request())?.into_iter().filter(|(field, value)| !matches_live(field, value)).map(|(field, _)| field);
        let environment = held.config.as_ref().and_then(|settings| settings.env.as_deref());
        let recorded = namespace.value(actual, Label::Inherited);
        let extended = recorded.map(|recorded| fingerprint(&inherited(environment, self.body.env.as_deref())).map(|digest| recorded != digest)).transpose()?;
        let expected = self.body.env.iter().flatten().filter(|entry| !self.provenance.variables.contains_key(variable(entry))).into_group_map_by(|entry| variable(entry));
        let current = environment.unwrap_or_default().iter().into_group_map_by(|entry| variable(entry));
        let environment_changed = extended == Some(true) || expected.iter().any(|(key, values)| current.get(key) != Some(values));
        let wrong_image = differs(&image)
            || match (namespace.value(actual, Label::ImageId), held.image.as_deref()) {
                (Some(runtime_image), id) => id != Some(runtime_image),
                (None, Some(id)) => id != self.image.digest.as_ref() && held.image_manifest_descriptor.as_ref().and_then(|manifest| manifest.digest.as_deref()) != Some(self.image.digest.as_ref()),
                (None, None) => false,
            };
        let ports = ports::matches(self.body.host_config.as_ref().unwrap_or(&HostConfig::default()), held);
        let dead = held.state.as_ref().and_then(|state| state.status) == Some(ContainerStateStatusEnum::DEAD);
        let settings = changed
            .into_iter()
            .chain(tampered)
            .chain(environment_changed.then(|| "Config.Env".to_owned()))
            .chain((!ports).then(|| "HostConfig.PortBindings".to_owned()))
            .map(|field| Difference::Field(field.into()));
        Ok(receipts.chain(wrong_image.then_some(Difference::IMAGE)).chain(settings).chain(dead.then_some(Difference::Dead)).unique().collect())
    }
}

pub(super) fn fields(image: &str, body: &ContainerCreateBody) -> Result<BTreeMap<String, Value>, DockerError> {
    let mut rest = ContainerCreateBody { image: None, labels: None, host_config: None, ..body.clone() };
    rest.networking_config.iter_mut().flat_map(|config| config.endpoints_config.iter_mut().flat_map(HashMap::values_mut)).for_each(|endpoint| endpoint.network_id = None);
    let live = body.host_config.as_ref().map(updatable).transpose()?.unwrap_or_default();
    let host = object(&body.host_config)?.into_iter().filter(|(field, _)| !live.contains_key(field)).map(|(field, stated)| (format!("HostConfig.{field}"), stated));
    let config = object(&rest)?.into_iter().map(|(field, stated)| (format!("Config.{field}"), stated));
    Ok(config.chain(host).chain([("Image".to_owned(), json!(image))]).collect())
}

fn object(settings: &impl Serialize) -> Result<Map<String, Value>, DockerError> { Ok(decode::<Option<_>>("container configuration", &serde_json::to_vec(settings)?)?.unwrap_or_default()) }

pub(super) fn inherited<'env>(environment: Option<&'env [String]>, stated: Option<&[String]>) -> BTreeSet<&'env String> {
    let own = stated.into_iter().flatten().map(|entry| variable(entry)).collect::<BTreeSet<_>>();
    environment.into_iter().flatten().filter(|entry| !own.contains(variable(entry))).collect()
}

pub(super) fn variable(entry: &str) -> &str { entry.split_once('=').map_or(entry, |(name, _)| name) }

pub(crate) fn agrees(stated: &Value, live: &Value) -> bool {
    match (stated, live) {
        (_, Value::Null) => empty(stated),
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

// --- [LIVE_UPDATES]

fn updatable(host: &HostConfig) -> Result<Map<String, Value>, DockerError> {
    let stated = decode::<ContainerUpdateBody>("container configuration", &serde_json::to_vec(host)?)?;
    object(&ContainerUpdateBody {
        cgroup_parent: None,
        cpu_count: None,
        cpu_percent: None,
        device_cgroup_rules: None,
        device_requests: None,
        devices: None,
        init: None,
        io_maximum_bandwidth: None,
        io_maximum_iops: None,
        memory_swappiness: None,
        oom_kill_disable: None,
        ulimits: None,
        ..stated
    })
}

pub(crate) fn live_update(wanted: &HostConfig, held: &HostConfig) -> Result<Option<ContainerUpdateBody>, DockerError> {
    let memory = wanted.memory.filter(|&limit| limit > 0);
    let default_swap = match held.memory_swap {
        None | Some(0) => None,
        Some(-1) => Some(-1),
        Some(swap) if Some(swap) == held.memory => memory,
        Some(_) => memory.and_then(|limit| limit.checked_mul(2)),
    };
    let swap = wanted.memory_swap.filter(|&limit| limit != 0).or(default_swap);
    let restarts = |host: &HostConfig| {
        let stated = host.restart_policy.clone().unwrap_or_default();
        let name = stated.name.filter(|name| *name != RestartPolicyNameEnum::EMPTY).unwrap_or(RestartPolicyNameEnum::NO);
        RestartPolicy { name: Some(name), maximum_retry_count: Some(stated.maximum_retry_count.filter(|_| name == RestartPolicyNameEnum::ON_FAILURE).unwrap_or_default()) }
    };
    let settings = |host: &HostConfig, memory_swap| {
        let pids_limit = Some(host.pids_limit.filter(|&limit| limit > 0).unwrap_or(-1));
        updatable(&HostConfig { memory_swap, pids_limit, restart_policy: Some(restarts(host)), ..host.clone() })
    };
    let (wanted, held) = (settings(wanted, swap)?, settings(held, held.memory_swap)?);
    let paths = |devices: &Value| devices.as_array().into_iter().flatten().filter_map(|device| device.get("Path").cloned()).collect::<Vec<_>>();
    let changed = wanted.keys().chain(held.keys()).unique().filter_map(|field| match [&wanted, &held].map(|host| host.get(field).filter(|value| !empty(value))) {
        [None, None] => None,
        [None, Some(_)] => Some(None),
        [Some(wanted), Some(held)] if agrees(wanted, held) && agrees(held, wanted) => None,
        [Some(wanted), Some(held)] if paths(held).iter().any(|path| !paths(wanted).contains(path)) => Some(None),
        [Some(wanted), _] => Some(Some((field.as_str(), wanted.clone()))),
    });
    let Some(mut changed) = changed.collect::<Option<BTreeMap<_, _>>>() else { return Ok(None) };
    if changed.contains_key("Memory")
        && let Some(limit) = wanted.get("MemorySwap")
    {
        changed.insert("MemorySwap", limit.clone());
    }
    decode("container update", &serde_json::to_vec(&changed)?).map(Some)
}
