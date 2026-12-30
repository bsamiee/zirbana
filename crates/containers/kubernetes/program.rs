use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use k8s_openapi::ByteString;
use k8s_openapi::api::core::v1::{
    self, Affinity, Capabilities, Container, ContainerPort, EnvFromSource, ExecAction, GRPCAction, HTTPGetAction, HostAlias, KeyToPath, Lifecycle, LifecycleHandler, LocalObjectReference,
    NodeAffinity, NodeSelector, NodeSelectorRequirement, NodeSelectorTerm, PersistentVolumeClaimVolumeSource, PodOS, PodSecurityContext, PodSpec, PodTemplateSpec, ResourceRequirements,
    SeccompProfile, Secret, SecretEnvSource, SecretVolumeSource, SecurityContext, SleepAction, Sysctl, TCPSocketAction, TopologySpreadConstraint, Volume, VolumeMount,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use nonempty_collections::NEVec;
use oci_spec::image::Arch;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;
use serde_with::base64::Base64;
use serde_with::{DeserializeAs, SerializeAs};
use sha2::{Digest, Sha256};
use zirbana_registry::{Credential, Host, PinnedImage};
use zirbana_service_manager::supervision::{Check, Stop};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Program {
    pub image: PinnedImage,
    pub login: Option<Login> = None,
    pub architectures: Vec<Arch> = Vec::new(),
    pub command: Option<NEVec<String>> = None,
    pub arguments: Vec<String> = Vec::new(),
    pub variables: BTreeMap<String, Value> = BTreeMap::new(),
    pub files: BTreeMap<String, File> = BTreeMap::new(),
    pub listener: Option<Listener> = None,
    pub readiness: Option<Probe> = None,
    pub ready_within: Option<Duration> = None,
    pub min_ready: Duration = Duration::from_secs(5),
    pub liveness: Option<Probe> = None,
    pub stop: Stop = Stop { signal: None, within: <Stop>::GRACE },
    pub user: Option<User> = None,
    pub memory: Option<NonZero<u64>> = None,
    pub millicpus: Option<NonZero<u32>> = None,
    pub gpus: Option<NonZero<u16>> = None,
    pub mounts: BTreeMap<String, Mount> = BTreeMap::new(),
    pub hosts: BTreeMap<IpAddr, BTreeSet<String>> = BTreeMap::new(),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Login {
    pub username: String,
    pub password: Value,
}

impl From<&Credential> for Login {
    fn from(credential: &Credential) -> Self {
        let (username, password) = credential.basic();
        Self { username: username.to_owned(), password: password.as_bytes().to_vec().into() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct User {
    pub id: u32,
    pub group: Option<u32> = None,
}

// --- [CONTENTS]

#[derive(Debug, Clone, derive_more::From)]
pub struct Value(SecretSlice<u8>);

impl Value {
    #[must_use]
    pub const fn secret(&self) -> &SecretSlice<u8> { &self.0 }
}

impl From<Vec<u8>> for Value {
    fn from(value: Vec<u8>) -> Self { Self(value.into()) }
}

impl From<&SecretString> for Value {
    fn from(value: &SecretString) -> Self { value.expose_secret().as_bytes().to_vec().into() }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool { self.0.expose_secret() == other.0.expose_secret() }
}

impl Eq for Value {}

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { <Base64>::serialize_as(&self.0.expose_secret(), serializer) }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { <Base64 as DeserializeAs<'de, Vec<u8>>>::deserialize_as(deserializer).map(Self::from) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct File {
    pub contents: Value,
    pub mode: u16 = 0o644,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mount {
    pub claim: String,
    pub folder: Option<String> = None,
    pub read_only: bool = false,
}

// --- [TRAFFIC]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Listener {
    pub port: NonZero<u16>,
    pub protocol: Protocol = Protocol::Http1,
    pub exposure: Exposure = Exposure::Cluster,
    pub drain: Duration = Duration::from_secs(5),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Protocol {
    Http1,
    Http2,
}

impl Protocol {
    pub(crate) fn stated(self) -> Option<String> {
        match self {
            Self::Http1 => None,
            Self::Http2 => Some("kubernetes.io/h2c".to_owned()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Exposure {
    Cluster,
    Nodes,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Probe {
    pub check: Check,
    pub interval: Duration,
    pub delay: Duration = Duration::ZERO,
    pub timeout: Duration = Duration::from_secs(5),
    pub failures: NonZero<u16> = NonZero::new(3).unwrap(),
}

impl From<Listener> for Probe {
    fn from(Listener { port, .. }: Listener) -> Self { Self { check: Check::Tcp(port), interval: Duration::from_secs(1), .. } }
}

impl From<&Probe> for v1::Probe {
    fn from(Probe { check, interval, delay, timeout, failures }: &Probe) -> Self {
        let number = |port: &NonZero<u16>| IntOrString::Int(port.get().into());
        let request = match check {
            Check::Tcp(port) | Check::Grpc { port, service: None } => Self { tcp_socket: Some(TCPSocketAction { host: None, port: number(port) }), ..Self::default() },
            Check::Grpc { port, service: Some(service) } => Self { grpc: Some(GRPCAction { port: port.get().into(), service: Some(service.clone()), ..GRPCAction::default() }), ..Self::default() },
            Check::Http { port, path } => {
                let request = HTTPGetAction { path: Some(path.clone()), port: number(port), scheme: Some("HTTP".to_owned()), ..HTTPGetAction::default() };
                Self { http_get: Some(request), ..Self::default() }
            }
            Check::Command(words) => Self { exec: Some(ExecAction { command: Some(words.iter().map(|word| literal(word)).collect()) }), ..Self::default() },
        };
        Self {
            failure_threshold: Some(failures.get().into()),
            initial_delay_seconds: (!delay.is_zero()).then(|| seconds(*delay)),
            period_seconds: Some(seconds(*interval)),
            timeout_seconds: Some(seconds(*timeout)),
            ..request
        }
    }
}

// --- [WORKLOADS]

#[derive(Clone, derive_more::Debug)]
pub struct Workload {
    pub template: PodTemplateSpec,
    #[debug(skip)]
    pub secrets: Vec<Secret>,
    pub listener: Option<Listener>,
    pub ready_within: Option<Duration>,
    pub min_ready: Duration,
}

impl Workload {
    pub(crate) fn digest(&self) -> String { hex::encode(Sha256::digest(json!([self.template, self.listener]).to_string())) }
}

impl Program {
    pub(crate) const CONTAINER: &str = "program";
    pub(crate) const FILES: &str = "files";
    const GPU: &str = "nvidia.com/gpu";

    #[must_use]
    pub fn workload(&self, name: &str, labels: &BTreeMap<String, String>) -> Workload {
        let secret = |content: &str, kind: &str, data: BTreeMap<String, ByteString>| {
            let name = format!("{name}-{content}-{:.10}", hex::encode(Sha256::digest(json!(data).to_string())));
            let metadata = ObjectMeta { labels: Some(labels.clone()), name: Some(name), ..ObjectMeta::default() };
            (!data.is_empty()).then(|| Secret { data: Some(data), immutable: Some(true), metadata, type_: Some(kind.to_owned()), ..Secret::default() })
        };
        let variables = secret("variables", "Opaque", self.variables.iter().map(|(variable, value)| (variable.clone(), bytes(value))).collect());
        let files = secret("files", "Opaque", self.files.values().enumerate().map(|(index, file)| (index.to_string(), bytes(&file.contents))).collect());
        let login = secret("login", "kubernetes.io/dockerconfigjson", self.login.iter().map(|login| (".dockerconfigjson".to_owned(), credentials(&self.image, login))).collect());
        let spec = self.pod(labels, [&variables, &files, &login].map(|secret| secret.as_ref().and_then(|secret| secret.metadata.name.clone())));
        let template = PodTemplateSpec { metadata: Some(ObjectMeta { labels: Some(labels.clone()), ..ObjectMeta::default() }), spec: Some(spec) };
        let min_ready = match (&self.readiness, self.listener) {
            (None, None) => self.min_ready,
            _ => Duration::ZERO,
        };
        Workload { template, secrets: [variables, files, login].into_iter().flatten().collect(), listener: self.listener, ready_within: self.ready_within, min_ready }
    }

    fn pod(&self, labels: &BTreeMap<String, String>, [variables, files, login]: [Option<String>; 3]) -> PodSpec {
        let drain = self.listener.map(|listener| listener.drain).filter(|drain| !drain.is_zero());
        let claims = self.mounts.values().map(|mount| mount.claim.as_str()).sorted_unstable().dedup().collect::<Vec<_>>();
        let volume = |claim: &str| format!("claim-{}", claims.partition_point(|other| *other < claim));
        let mounted = self.mounts.iter().map(|(path, Mount { claim, folder, read_only })| VolumeMount {
            mount_path: path.clone(),
            name: volume(claim),
            read_only: read_only.then_some(true),
            sub_path: folder.clone(),
            ..VolumeMount::default()
        });
        let written = self.files.keys().enumerate().map(|(index, path)| VolumeMount {
            mount_path: path.clone(),
            name: Self::FILES.to_owned(),
            read_only: Some(true),
            sub_path: Some(index.to_string()),
            ..VolumeMount::default()
        });
        let items = self.files.values().enumerate().map(|(index, file)| KeyToPath { key: index.to_string(), mode: Some(file.mode.into()), path: index.to_string(), user: None });
        let files = files.map(|name| Volume {
            name: Self::FILES.to_owned(),
            secret: Some(SecretVolumeSource { items: Some(items.collect()), secret_name: Some(name), ..SecretVolumeSource::default() }),
            ..Volume::default()
        });
        let storage = claims.iter().map(|claim| Volume {
            name: volume(claim),
            persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource { claim_name: (*claim).to_owned(), read_only: None }),
            ..Volume::default()
        });
        let restricted = self.user.filter(|user| user.id != 0);
        let architectures = Some(self.architectures.iter().map(ToString::to_string).collect::<Vec<_>>()).filter(|names| !names.is_empty());
        let container = Container {
            args: (!self.arguments.is_empty()).then(|| self.arguments.iter().map(|word| literal(word)).collect()),
            command: self.command.as_ref().map(|command| command.iter().map(|word| literal(word)).collect()),
            env_from: variables.map(|name| vec![EnvFromSource { secret_ref: Some(SecretEnvSource { name, optional: None }), ..EnvFromSource::default() }]),
            image: Some(self.image.reference.to_string()),
            lifecycle: Some(Lifecycle {
                pre_stop: drain.map(|drain| LifecycleHandler { sleep: Some(SleepAction { seconds: seconds(drain).into() }), ..LifecycleHandler::default() }),
                stop_signal: self.stop.signal.map(|signal| format!("SIG{signal}")),
                ..Lifecycle::default()
            }),
            liveness_probe: self.liveness.as_ref().map(v1::Probe::from),
            name: Self::CONTAINER.to_owned(),
            ports: self.listener.map(|listener| vec![ContainerPort { container_port: listener.port.get().into(), protocol: Some("TCP".to_owned()), ..ContainerPort::default() }]),
            readiness_probe: self.readiness.clone().or_else(|| self.listener.map(Probe::from)).as_ref().map(v1::Probe::from),
            resources: Some(self.resources()),
            security_context: Some(SecurityContext {
                allow_privilege_escalation: restricted.map(|_| false),
                capabilities: restricted.map(|_| Capabilities { add: None, drop: Some(vec!["ALL".to_owned()]) }),
                ..SecurityContext::default()
            }),
            termination_message_policy: Some("FallbackToLogsOnError".to_owned()),
            volume_mounts: Some(mounted.chain(written).collect()),
            ..Container::default()
        };
        PodSpec {
            affinity: architectures.map(among),
            automount_service_account_token: Some(false),
            containers: vec![container],
            enable_service_links: Some(false),
            host_aliases: (!self.hosts.is_empty()).then(|| self.hosts.iter().map(|(address, names)| HostAlias { hostnames: Some(names.iter().cloned().collect()), ip: address.to_string() }).collect()),
            image_pull_secrets: login.map(|name| vec![LocalObjectReference { name }]),
            os: Some(PodOS { name: "linux".to_owned() }),
            security_context: Some(PodSecurityContext {
                fs_group: self.user.map(|user| user.group.unwrap_or(user.id).into()),
                fs_group_change_policy: self.user.map(|_| "OnRootMismatch".to_owned()),
                run_as_group: self.user.and_then(|user| user.group).map(Into::into),
                run_as_non_root: restricted.map(|_| true),
                run_as_user: self.user.map(|user| user.id.into()),
                seccomp_profile: Some(SeccompProfile { localhost_profile: None, type_: "RuntimeDefault".to_owned() }),
                sysctls: self.listener.map(|_| vec![Sysctl { name: "net.ipv4.ip_unprivileged_port_start".to_owned(), value: "0".to_owned() }]),
                ..PodSecurityContext::default()
            }),
            termination_grace_period_seconds: Some(seconds(drain.unwrap_or_default().saturating_add(self.stop.within)).into()),
            topology_spread_constraints: Some(["topology.kubernetes.io/zone", "kubernetes.io/hostname"].map(|domain| spread(domain, labels)).into()),
            volumes: Some(storage.chain(files).collect()),
            ..PodSpec::default()
        }
    }

    fn resources(&self) -> ResourceRequirements {
        let limits =
            [self.memory.map(|bytes| ("memory", bytes.to_string())), self.millicpus.map(|thousandths| ("cpu", format!("{thousandths}m"))), self.gpus.map(|count| (Self::GPU, count.to_string()))];
        let limits = limits.into_iter().flatten().map(|(resource, amount)| (resource.to_owned(), Quantity(amount))).collect::<BTreeMap<_, _>>();
        let limits = Some(limits).filter(|limits| !limits.is_empty());
        ResourceRequirements { claims: None, limits: limits.clone(), requests: limits }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RENDERING]

fn bytes(value: &Value) -> ByteString { ByteString(value.secret().expose_secret().to_vec()) }

fn credentials(image: &PinnedImage, Login { username, password }: &Login) -> ByteString {
    let host = Host::from(&image.reference).to_string();
    let password = String::from_utf8_lossy(password.secret().expose_secret());
    ByteString(json!({ "auths": { host: { "username": username, "password": password } } }).to_string().into_bytes())
}

fn literal(word: &str) -> String { word.replace('$', "$$") }

pub(crate) fn seconds(duration: Duration) -> i32 { i32::try_from(duration.as_millis().div_ceil(1000)).unwrap_or(i32::MAX) }

fn among(architectures: Vec<String>) -> Affinity {
    let requirement = NodeSelectorRequirement { key: "kubernetes.io/arch".to_owned(), operator: "In".to_owned(), values: Some(architectures) };
    let terms = vec![NodeSelectorTerm { match_expressions: Some(vec![requirement]), match_fields: None }];
    let nodes = NodeAffinity { required_during_scheduling_ignored_during_execution: Some(NodeSelector { node_selector_terms: terms }), ..NodeAffinity::default() };
    Affinity { node_affinity: Some(nodes), ..Affinity::default() }
}

fn spread(domain: &str, labels: &BTreeMap<String, String>) -> TopologySpreadConstraint {
    TopologySpreadConstraint {
        label_selector: Some(LabelSelector { match_expressions: None, match_labels: Some(labels.clone()) }),
        max_skew: 1,
        topology_key: domain.to_owned(),
        when_unsatisfiable: "ScheduleAnyway".to_owned(),
        ..TopologySpreadConstraint::default()
    }
}

// --- [REQUIREMENTS]

pub(crate) fn takes_gpus(pod: &PodSpec) -> bool { pod.containers.iter().filter_map(|container| container.resources.as_ref()?.limits.as_ref()).any(|limits| limits.contains_key(Program::GPU)) }

pub(crate) fn claims(pod: &PodSpec) -> impl Iterator<Item = &str> { pod.volumes.iter().flatten().filter_map(|volume| volume.persistent_volume_claim.as_ref()).map(|source| source.claim_name.as_str()) }
