use core::fmt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, ContainerUpdateBody, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use itertools::Itertools;
use serde_json::Value;

use crate::containers::{ContainerSpec, fingerprint, labels, ports};
use crate::errors::{DockerError, decode};
use crate::projects::Label;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Difference {
    Field(Cow<'static, str>),
    Dead,
    PendingRestart,
    Dependency,
}

impl Difference {
    pub const IMAGE: Self = Self::Field(Cow::Borrowed("Image"));
    pub const NETWORKS: Self = Self::Field(Cow::Borrowed("NetworkSettings.Networks"));
    pub(crate) const NAME: Self = Self::Field(Cow::Borrowed("Name"));
}

impl fmt::Display for Difference {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Field(path) => path,
            Self::Dead => "Docker could not remove the previous container",
            Self::PendingRestart => "it has to start again",
            Self::Dependency => "a member it starts after is replaced",
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDED_CONFIGURATION]

impl ContainerSpec {
    pub fn differences(&self, held: &ContainerInspectResponse) -> Result<Vec<Difference>, DockerError> {
        const COMPARED: [Label; 11] =
            [Label::Name, Label::Folder, Label::Readiness, Label::Uploads, Label::Time, Label::Renew, Label::Expiry, Label::Home, Label::Session, Label::Engine, Label::Manager];
        let namespace = &self.project.namespace;
        let request = self.request();
        let body = fields(&self.image.reference, &request)?;
        let stated = digests_of(&body)?;
        let (wanted, actual) = (self.labels_with(&stated)?, labels(held));
        let differs = |key: &String| wanted.get(key) != actual.and_then(|labels| labels.get(key));
        let [configuration, image, deadline] = [Label::ConfigHash, Label::Image, Label::Deadline].map(|label| namespace.key(label));
        let compared = COMPARED.map(|label| namespace.key(label)).into_iter().chain(self.body.labels.iter().flat_map(|declared| declared.keys().filter(|key| **key != deadline).cloned()));
        let receipts = compared.filter(differs).map(|key| Difference::Field(format!("Config.Labels.{key}").into()));
        let changed = match actual.and_then(|labels| labels.get(&configuration)).map(|text| decode::<BTreeMap<String, String>>(&configuration, text.as_bytes())) {
            Some(Ok(recorded)) => stated.keys().chain(recorded.keys()).filter(|field| stated.get(*field) != recorded.get(*field)).cloned().collect(),
            Some(Err(_)) | None => vec!["Config".to_owned()],
        };
        let (config, host) = (serde_json::to_value(&held.config)?, serde_json::to_value(&held.host_config)?);
        let matches_live = |field: &str, value: &Value| match field {
            "Image" | "Config.NetworkingConfig" | "Config.Env" | "HostConfig.PortBindings" => true,
            "Config.Cmd" | "Config.Entrypoint" | "Config.OnBuild" | "Config.Shell" => {
                let name = field.strip_prefix("Config.").unwrap_or(field);
                let live = config.get(name).filter(|live| !live.is_null());
                match value.as_array().map(Vec::as_slice) {
                    Some([]) if name == "Cmd" && self.body.entrypoint.as_ref().is_none_or(Vec::is_empty) => true,
                    Some([]) => live.is_none_or(|live| live.as_array().is_some_and(Vec::is_empty)),
                    Some([entry]) if name == "Entrypoint" && entry.as_str() == Some("") => live.is_none_or(|live| live.as_array().is_some_and(Vec::is_empty)),
                    _ => live == Some(value),
                }
            }
            "Config.User" | "Config.WorkingDir" | "Config.StopSignal" if empty(value) => true,
            "Config.Healthcheck" =>
                value.as_object().into_iter().flatten().filter(|(_, setting)| !empty(setting)).all(|(key, setting)| config.get("Healthcheck").and_then(|live| live.get(key)) == Some(setting)),
            _ => match field.split_once('.') {
                Some(("HostConfig", name)) => host.get(name),
                Some((_, name)) => config.get(name),
                None => None,
            }
            .map_or_else(|| empty(value), |live| agrees(value, live)),
        };
        let tampered = body.iter().filter(|(field, value)| !matches_live(field, value)).map(|(field, _)| field.clone());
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

fn fields(image: &str, body: &ContainerCreateBody) -> Result<BTreeMap<String, Value>, DockerError> {
    let mut rest = ContainerCreateBody { image: None, labels: None, host_config: None, ..body.clone() };
    rest.networking_config.iter_mut().flat_map(|config| config.endpoints_config.iter_mut().flat_map(std::collections::HashMap::values_mut)).for_each(|endpoint| endpoint.network_id = None);
    let named = |section: Option<&str>, field: &str| section.into_iter().chain([field]).join(".");
    let sections = [(Some("Config"), serde_json::to_value(rest)?), (Some("HostConfig"), serde_json::to_value(&body.host_config)?), (None, Value::from_iter([("Image", Some(image))]))];
    let stated = sections.into_iter().flat_map(|(section, value)| match value {
        Value::Object(fields) => {
            let fixed = fields.into_iter().filter(|(field, stated)| !(stated.is_null() || section == Some("HostConfig") && LIVE.contains(&field.as_str())));
            fixed.map(|(field, stated)| (named(section, &field), stated)).collect::<Vec<_>>()
        }
        _ => Vec::new(),
    });
    Ok(stated.collect())
}

fn digests_of(fields: &BTreeMap<String, Value>) -> Result<BTreeMap<String, String>, DockerError> {
    fields.iter().map(|(field, value)| fingerprint(value).map(|digest| (field.clone(), digest))).collect()
}

pub(super) fn digests(image: &str, body: &ContainerCreateBody) -> Result<BTreeMap<String, String>, DockerError> { digests_of(&fields(image, body)?) }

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

const LIVE: [&str; 19] = [
    "BlkioDeviceReadBps",
    "BlkioDeviceReadIOps",
    "BlkioDeviceWriteBps",
    "BlkioDeviceWriteIOps",
    "BlkioWeight",
    "BlkioWeightDevice",
    "CpuPeriod",
    "CpuQuota",
    "CpuRealtimePeriod",
    "CpuRealtimeRuntime",
    "CpuShares",
    "CpusetCpus",
    "CpusetMems",
    "Memory",
    "MemoryReservation",
    "MemorySwap",
    "NanoCpus",
    "PidsLimit",
    "RestartPolicy",
];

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
        serde_json::to_value(HostConfig { memory_swap, pids_limit, restart_policy: Some(restarts(host)), ..host.clone() })
    };
    let (wanted, held) = (settings(wanted, swap)?, settings(held, held.memory_swap)?);
    let paths = |devices: &Value| devices.as_array().into_iter().flatten().filter_map(|device| device.get("Path").cloned()).collect::<Vec<_>>();
    let changed = LIVE.into_iter().filter_map(|field| match [&wanted, &held].map(|host| host.get(field).filter(|value| !empty(value))) {
        [None, None] => None,
        [None, Some(_)] => Some(None),
        [Some(wanted), Some(held)] if agrees(wanted, held) && agrees(held, wanted) => None,
        [Some(wanted), Some(held)] if paths(held).iter().any(|path| !paths(wanted).contains(path)) => Some(None),
        [Some(wanted), _] => Some(Some((field, wanted.clone()))),
    });
    let Some(mut changed) = changed.collect::<Option<BTreeMap<_, _>>>() else { return Ok(None) };
    if changed.contains_key("Memory")
        && let Some(limit) = wanted.get("MemorySwap")
    {
        changed.insert("MemorySwap", limit.clone());
    }
    decode("container update", &serde_json::to_vec(&changed)?).map(Some)
}
