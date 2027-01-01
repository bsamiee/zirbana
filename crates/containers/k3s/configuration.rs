use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::str::FromStr;
use core::time::Duration;
use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, engine::general_purpose::STANDARD};
use http::uri::{Authority, Scheme, Uri};
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use strum::VariantArray;
use zirbana_firewall::{Forwarding, IngressRule, Ports, Protocol};
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::units::{UnitName, UnitType};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ENTRY: &str = "/etc/rancher/k3s/config.yaml.d/membership.yaml";
pub(crate) const FOLDER: &str = "/etc/rancher/k3s";
pub(crate) const REVISION: &str = "/etc/rancher/k3s/revision";
pub(crate) const TOKEN: &str = "/etc/rancher/k3s/config.yaml.d/3-token.yaml";

const PORT: u16 = 6443;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::Display, VariantArray)]
#[strum(serialize_all = "lowercase")]
pub enum Role {
    Server,
    Agent,
}

impl Role {
    pub fn unit(self) -> UnitName {
        let name = match self {
            Self::Server => "k3s",
            Self::Agent => "k3s-agent",
        };
        UnitName::new(name, UnitType::Service)
    }
}

// --- [TOKENS]

#[derive(Debug, Clone)]
pub struct Token {
    pub mut(self) hash: TokenHash,
    pub(crate) authority: Option<String>,
    pub(crate) password: SecretString,
}

impl Token {
    pub(crate) fn read(entry: &str) -> Option<Self> { Entry::deserialize(&mut serde_json::Deserializer::from_str(entry)).ok()?.token?.parse().ok() }
}

impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool { self.hash == other.hash }
}

impl Eq for Token {}

impl FromStr for Token {
    type Err = InvalidToken;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim_ascii();
        let read = || match text.strip_prefix("K10") {
            None => Some((None, text)),
            Some(secured) => {
                let (authority, credentials) = secured.split_once("::")?;
                Some((Some(authority.to_owned()), credentials.split_once(':')?.1))
            }
        };
        let (authority, password) = read().filter(|(_, password)| !password.is_empty()).ok_or(InvalidToken)?;
        let hash = TokenHash(hex::encode(Sha256::digest(password)).chars().take(12).collect());
        Ok(Self { hash, authority, password: password.into() })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a token is a password, or `K10<SHA-256 of the authority>::<user>:<password>`")]
pub struct InvalidToken;

#[derive(Debug, Clone)]
pub struct Tokens {
    pub declared: Token,
    pub former: Vec<Token> = Vec::new(),
}

impl Tokens {
    pub fn opening(&self, key: &TokenHash) -> Option<&Token> { iter::once(&self.declared).chain(&self.former).find(|token| token.hash == *key) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display, derive_more::From)]
#[serde(transparent)]
pub struct TokenHash(String);

// --- [NODES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
#[serde(transparent)]
pub struct NodeName(String);

impl NodeName {
    pub(crate) fn of_member(member: &str) -> Option<Self> { member.rsplit_once('-').map(|(node, _)| Self::from(node)) }
}

impl From<&str> for NodeName {
    fn from(name: &str) -> Self { Self(name.to_lowercase()) }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub name: NodeName,
    pub addresses: NEVec<IpAddr>,
    pub labels: BTreeMap<String, String> = BTreeMap::new(),
    pub reserved: Reserved = Reserved { .. },
    pub settings: BTreeMap<String, Value> = BTreeMap::new(),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reserved {
    pub memory: Option<NonZero<u64>> = None,
    pub millicpus: Option<NonZero<u32>> = None,
}

impl Reserved {
    fn option(self) -> Option<(&'static str, Value)> {
        let amounts = [self.memory.map(|bytes| format!("memory={bytes}")), self.millicpus.map(|thousandths| format!("cpu={thousandths}m"))];
        let amounts = amounts.into_iter().flatten().reduce(|memory, cpus| format!("{memory},{cpus}"))?;
        Some(("kubelet-arg+", json!([format!("system-reserved={amounts}")])))
    }
}

// --- [CLUSTERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Traffic {
    #[serde(rename = "wireguard-native")]
    WireGuard,
    #[serde(rename = "vxlan")]
    Vxlan,
}

impl Traffic {
    pub(crate) const fn module(self) -> &'static str {
        match self {
            Self::WireGuard => "wireguard",
            Self::Vxlan => "vxlan",
        }
    }

    const fn port(self, address: IpAddr) -> u16 {
        match (self, address) {
            (Self::WireGuard, IpAddr::V4(_)) => 51_820,
            (Self::WireGuard, IpAddr::V6(_)) => 51_821,
            (Self::Vxlan, _) => 8472,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Registry {
    pub login: Option<Login> = None,
    pub mirrors: Vec<String> = Vec::new(),
}

#[derive(Debug, Clone)]
pub struct Login {
    pub user: String,
    pub password: SecretString,
}

#[derive(Debug, Clone)]
pub struct ObjectStorage {
    pub endpoint: Uri,
    pub authority: Option<String> = None,
    pub region: String,
    pub bucket: String,
    pub folder: String = String::new(),
    pub access_key: String,
    pub secret_key: SecretString,
}

impl ObjectStorage {
    fn options(&self) -> [(&'static str, Value); 9] {
        [
            ("etcd-s3", json!(true)),
            ("etcd-s3-access-key", json!(self.access_key)),
            ("etcd-s3-bucket", json!(self.bucket)),
            ("etcd-s3-endpoint", json!(self.endpoint.authority().map_or_default(Authority::as_str))),
            ("etcd-s3-endpoint-ca", json!(self.authority.as_ref().map_or_default(|authority| STANDARD.encode(authority)))),
            ("etcd-s3-folder", json!(self.folder)),
            ("etcd-s3-insecure", json!(self.endpoint.scheme() == Some(&Scheme::HTTP))),
            ("etcd-s3-region", json!(self.region)),
            ("etcd-s3-secret-key", json!(self.secret_key.expose_secret())),
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    pub every: Duration,
    pub keep: Duration,
}

impl Schedule {
    fn options(self) -> [(String, Value); 3] {
        let every = self.every.as_secs().max(1);
        let kept = self.keep.as_secs().max(1).div_ceil(every);
        [("etcd-snapshot-schedule-cron", json!(format!("@every {every}s"))), ("etcd-snapshot-retention", json!(kept)), ("etcd-s3-retention", json!(kept))]
            .map(|(option, value)| (option.to_owned(), value))
    }
}

#[derive(Debug, Clone)]
pub struct Cluster {
    pub pods: NEVec<IpNet>,
    pub services: NEVec<IpNet>,
    pub traffic: Traffic = Traffic::WireGuard,
    pub registries: BTreeMap<String, Registry> = BTreeMap::new(),
    pub snapshots: Option<ObjectStorage> = None,
    pub schedule: Option<Schedule> = None,
    pub settings: BTreeMap<String, Value> = BTreeMap::new(),
    pub is_founded: bool = false,
}

impl Cluster {
    pub(crate) fn configuration(&self, node: &Node) -> Result<Configuration, ReservedOption> {
        const FIXED: [&str; 11] =
            ["cluster-init", "data-dir", "etcd-snapshot-dir", "flannel-iface", "https-listen-port", "selinux", "server", "system-reserved", "token", "token-file", "write-kubeconfig"];
        let options = [
            ("cluster-cidr", json!(self.pods)),
            ("flannel-backend", json!(self.traffic)),
            ("node-ip", json!(node.addresses)),
            ("node-label+", json!(node.labels.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>())),
            ("node-name", json!(node.name)),
            ("service-cidr", json!(self.services)),
        ];
        let options = options.into_iter().chain(self.snapshots.iter().flat_map(ObjectStorage::options)).collect::<BTreeMap<_, _>>();
        let stated = iter::chain(&self.settings, &node.settings);
        let arguments = stated.clone().filter(|(option, _)| option.trim_end_matches('+') == "kubelet-arg").flat_map(|(_, value)| value.as_array().map_or(slice::from_ref(value), Vec::as_slice));
        let arguments = arguments.filter_map(|argument| argument.as_str()?.split('=').next());
        let is_reserved = |option: &&str| [*option, option.trim_end_matches('+')].iter().any(|name| options.contains_key(name) || FIXED.contains(name));
        stated.map(|(option, _)| option.as_str()).chain(arguments).find(is_reserved).map_or(Ok(()), |option| Err(ReservedOption(option.to_owned())))?;
        let options = options.into_iter().chain(node.reserved.option()).collect::<BTreeMap<_, _>>();
        let components = ("disable".to_owned(), json!(["servicelb", "traefik"]));
        let usual = iter::once(components).chain(self.schedule.into_iter().flat_map(Schedule::options));
        let settings = [usual.chain(self.settings.clone()).collect::<BTreeMap<_, _>>(), node.settings.clone()];
        let registries = self.registries();
        let revision = hex::encode(Sha256::digest(json!([settings, options, registries]).to_string()));
        Ok(Configuration { traffic: self.traffic, revision, settings, options, registries })
    }

    pub(crate) fn admissions<'node>(&self, role: Role, members: impl IntoIterator<Item = (Role, &'node Node)>) -> BTreeSet<IngressRule> {
        const KUBELET: u16 = 10_250;
        const ETCD: Ports = Ports::new(2379, 2380).unwrap();
        let members = members.into_iter().flat_map(|(other, node)| node.addresses.iter().map(move |&address| (other, address))).collect::<Vec<_>>();
        let reached = [Some(KUBELET), (role == Role::Server).then_some(PORT)];
        let sources = members.iter().map(|&(_, address)| address.into()).chain(self.pods.iter().copied());
        let reached = sources.cartesian_product(reached.into_iter().flatten()).map(|(source, port)| IngressRule { protocol: Protocol::Tcp(port.into()), source });
        let between = members.iter().flat_map(|&(other, address)| {
            let etcd = (role == Role::Server && other == Role::Server).then_some(Protocol::Tcp(ETCD));
            etcd.into_iter().chain([Protocol::Udp(self.traffic.port(address).into())]).map(move |protocol| IngressRule { protocol, source: address.into() })
        });
        reached.chain(between).collect()
    }

    pub(crate) fn forwarded(&self) -> BTreeSet<Forwarding> {
        let pairs = self.pods.iter().cartesian_product(&self.services).filter(|(pods, services)| pods.addr().is_ipv4() == services.addr().is_ipv4());
        pairs.map(|(&source, &destination)| Forwarding { source, destination }).collect()
    }

    fn registries(&self) -> Value {
        let mirrors = self.registries.iter().map(|(host, registry)| (host, json!({ "endpoint": registry.mirrors })));
        let logins = self.registries.iter().filter_map(|(host, registry)| {
            let Login { user, password } = registry.login.as_ref()?;
            Some((host, json!({ "auth": { "username": user, "password": password.expose_secret() } })))
        });
        json!({ "mirrors": mirrors.collect::<BTreeMap<_, _>>(), "configs": logins.collect::<BTreeMap<_, _>>() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("option `{0}` of K3s follows from the cluster and its nodes, so the settings cannot hold it")]
pub struct ReservedOption(String);

// --- [MEMBERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join {
    pub server: IpAddr,
    pub authority: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Founding,
    Joining(Join),
    Voting,
}

impl Phase {
    pub(crate) fn read(machine: &Machine, entry: &str) -> Result<Self, MachineError> {
        let Entry { server, token } = machine.decode(ENTRY, entry.as_bytes())?;
        let join = |server: String| {
            let server = server.strip_prefix("https://")?.parse::<SocketAddr>().ok()?.ip();
            Some(Self::Joining(Join { server, authority: token?.parse::<Token>().ok()?.authority? }))
        };
        server.map_or(Ok(Self::Founding), |server| join(server).ok_or_else(|| machine.malformed(ENTRY, None)))
    }

    pub(crate) fn files(&self, token: &Token) -> [(&'static str, Content); 2] {
        let password = token.password.expose_secret();
        let entry = match self {
            Self::Founding => private(&json!({ "cluster-init": true })),
            Self::Joining(Join { server, authority }) => private(&json!({ "server": format!("https://{}", SocketAddr::new(*server, PORT)), "token": format!("K10{authority}::server:{password}") })),
            Self::Voting => Content::Absent,
        };
        [(TOKEN, private(&json!({ "token": password }))), (ENTRY, entry)]
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Configuration {
    pub(crate) traffic: Traffic,
    pub(crate) revision: String,
    settings: [BTreeMap<String, Value>; 2],
    options: BTreeMap<&'static str, Value>,
    registries: Value,
}

impl Configuration {
    pub(crate) fn files(&self, is_known: impl Fn(&str) -> bool) -> [(&'static str, Content); 5] {
        let is_known = |option: &str| is_known(option.trim_end_matches('+'));
        let [cluster, node] = &self.settings;
        let cluster = cluster.iter().filter(|(option, _)| is_known(option)).collect::<BTreeMap<_, _>>();
        let options = self.options.iter().filter(|(option, _)| is_known(option)).collect::<BTreeMap<_, _>>();
        [
            ("/etc/rancher/k3s/config.yaml", private(&json!(cluster))),
            ("/etc/rancher/k3s/config.yaml.d/1-node.yaml", private(&json!(node))),
            ("/etc/rancher/k3s/config.yaml.d/2-cluster.yaml", private(&json!(options))),
            ("/etc/rancher/k3s/registries.yaml", private(&self.registries)),
            (REVISION, Content::file(self.revision.clone(), 0o600)),
        ]
    }
}

#[derive(Deserialize)]
struct Entry {
    server: Option<String>,
    token: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn private(content: &Value) -> Content { Content::file(format!("{content:#}\n"), 0o600) }
