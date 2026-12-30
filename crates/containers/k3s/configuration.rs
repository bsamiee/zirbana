use core::iter;
use core::marker::ConstParamTy;
use core::net::{IpAddr, SocketAddr};
use core::ops::RangeInclusive;
use core::str::FromStr;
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
use zirbana_firewall::{Admission, Forwarding, Protocol};
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::units::{UnitName, UnitType};

// --- [VALUES] --------------------------------------------------------------------------

const PORT: u16 = 6443;

pub(crate) const FOLDER: &str = "/etc/rancher/k3s";
pub(crate) const ENTRY: &str = "/etc/rancher/k3s/config.yaml.d/membership.yaml";
pub(crate) const OPTIONS: &str = "/etc/rancher/k3s/config.yaml.d/2-cluster.yaml";
pub(crate) const REVISION: &str = "/etc/rancher/k3s/revision";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROLES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, ConstParamTy, strum::Display, VariantArray)]
#[strum(serialize_all = "lowercase")]
pub enum Role {
    Server,
    Agent,
}

impl Role {
    #[must_use]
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
    pub(crate) authority: Option<String>,
    pub(crate) password: SecretString,
}

impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool { self.authority == other.authority && self.password.expose_secret() == other.password.expose_secret() }
}

impl Eq for Token {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a token is a password, or `K10<SHA-256 of the authority>::<user>:<password>`")]
pub struct InvalidToken;

impl FromStr for Token {
    type Err = InvalidToken;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let read = |text: &str| match text.strip_prefix("K10") {
            None => Some(Self { authority: None, password: text.into() }),
            Some(secured) => {
                let (authority, credentials) = secured.split_once("::")?;
                Some(Self { authority: Some(authority.to_owned()), password: credentials.split_once(':')?.1.into() })
            }
        };
        read(text.trim_ascii()).filter(|token| !token.password.expose_secret().is_empty()).ok_or(InvalidToken)
    }
}

impl Token {
    #[must_use]
    pub fn hash(&self) -> TokenHash { TokenHash(hex::encode(Sha256::digest(self.password.expose_secret())).chars().take(12).collect()) }

    pub(crate) fn from_record(text: &str) -> Option<Self> {
        let password = String::from_utf8(hex::decode(text).ok()?).ok()?;
        Some(Self { authority: None, password: password.into() })
    }

    pub(crate) fn secured(&self, authority: Option<&str>) -> String {
        let password = self.password.expose_secret();
        authority.or(self.authority.as_deref()).map_or_else(|| password.to_owned(), |authority| format!("K10{authority}::server:{password}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display, derive_more::From)]
#[serde(transparent)]
pub struct TokenHash(String);

// --- [NODES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
#[serde(transparent)]
pub struct NodeName(String);

impl From<&str> for NodeName {
    fn from(name: &str) -> Self { Self(name.to_lowercase()) }
}

impl NodeName {
    pub(crate) fn of_member(member: &str) -> Option<Self> { member.rsplit_once('-').map(|(node, _)| Self::from(node)) }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub name: NodeName,
    pub addresses: NEVec<IpAddr>,
    pub labels: BTreeMap<String, String> = BTreeMap::new(),
    pub settings: BTreeMap<String, Value> = BTreeMap::new(),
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

#[derive(Debug, Clone)]
pub struct Cluster {
    pub token: Token,
    pub pods: NEVec<IpNet>,
    pub services: NEVec<IpNet>,
    pub traffic: Traffic = Traffic::WireGuard,
    pub registries: BTreeMap<String, Registry> = BTreeMap::new(),
    pub snapshots: Option<ObjectStorage> = None,
    pub settings: BTreeMap<String, Value> = BTreeMap::new(),
}

impl Cluster {
    pub(crate) fn configuration<const ROLE: Role>(&self, node: &Node) -> Result<Configuration<ROLE>, ReservedOption> {
        const FIXED: [&str; 9] = ["cluster-init", "data-dir", "etcd-snapshot-dir", "flannel-iface", "https-listen-port", "selinux", "server", "token-file", "write-kubeconfig"];
        let options = [
            ("cluster-cidr", json!(self.pods)),
            ("flannel-backend", json!(self.traffic)),
            ("node-ip", json!(node.addresses)),
            ("node-label+", json!(node.labels.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>())),
            ("node-name", json!(node.name)),
            ("service-cidr", json!(self.services)),
            ("token", json!(self.token.password.expose_secret())),
        ];
        let options = options.into_iter().chain(self.snapshots.iter().flat_map(ObjectStorage::options)).collect::<BTreeMap<_, _>>();
        let is_reserved = |option: &&String| [option.as_str(), option.trim_end_matches('+')].iter().any(|name| options.contains_key(name) || FIXED.contains(name));
        self.settings.keys().chain(node.settings.keys()).find(is_reserved).map_or(Ok(()), |option| Err(ReservedOption(option.clone())))?;
        let components = ("disable".to_owned(), json!(["servicelb", "traefik"]));
        let settings = [iter::once(components).chain(self.settings.clone()).collect::<BTreeMap<_, _>>(), node.settings.clone()];
        let registries = self.registries();
        let revision = hex::encode(Sha256::digest(json!([settings, options, registries]).to_string()));
        Ok(Configuration { address: *node.addresses.first(), traffic: self.traffic, revision, token: self.token.clone(), settings, options, registries })
    }

    fn registries(&self) -> Value {
        let mirrors = self.registries.iter().map(|(host, registry)| (host, json!({ "endpoint": registry.mirrors })));
        let logins = self.registries.iter().filter_map(|(host, registry)| {
            let Login { user, password } = registry.login.as_ref()?;
            Some((host, json!({ "auth": { "username": user, "password": password.expose_secret() } })))
        });
        json!({ "mirrors": mirrors.collect::<BTreeMap<_, _>>(), "configs": logins.collect::<BTreeMap<_, _>>() })
    }

    // --- [TRAFFIC]

    pub fn admissions<'node>(&self, role: Role, members: impl IntoIterator<Item = (Role, &'node Node)>) -> BTreeSet<Admission> {
        const KUBELET: RangeInclusive<u16> = 10_250..=10_250;
        const ETCD: RangeInclusive<u16> = 2379..=2380;
        let members = members.into_iter().flat_map(|(other, node)| node.addresses.iter().map(move |&address| (other, address))).collect::<Vec<_>>();
        let reached = [Some(KUBELET), (role == Role::Server).then_some(PORT..=PORT)];
        let sources = members.iter().map(|&(_, address)| address.into()).chain(self.pods.iter().copied());
        let reached = sources.cartesian_product(reached.into_iter().flatten()).map(|(source, ports)| (source, Protocol::Tcp, ports));
        let between = members.iter().flat_map(|&(other, address)| {
            let port = self.traffic.port(address);
            let etcd = (role == Role::Server && other == Role::Server).then_some((address.into(), Protocol::Tcp, ETCD));
            etcd.into_iter().chain([(address.into(), Protocol::Udp, port..=port)])
        });
        reached.chain(between).map(|(source, protocol, ports)| Admission { source, protocol, ports }).collect()
    }

    #[must_use]
    pub fn forwarded(&self) -> BTreeSet<Forwarding> {
        let pairs = self.pods.iter().cartesian_product(&self.services).filter(|(pods, services)| pods.addr().is_ipv4() == services.addr().is_ipv4());
        pairs.map(|(&source, &destination)| Forwarding { source, destination }).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("option `{0}` of K3s follows from the cluster and its nodes, so the settings cannot hold it")]
pub struct ReservedOption(String);

// --- [MEMBERS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join {
    pub server: IpAddr,
    pub authority: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Founding,
    Joining(Join),
    Voting,
}

impl Phase {
    pub(crate) fn read(machine: &Machine, entry: &str) -> Result<Self, MachineError> {
        #[derive(Deserialize)]
        struct Entry {
            server: Option<String>,
            token: Option<String>,
        }
        let malformed = || machine.malformed(ENTRY, None);
        match machine.decode::<Entry>(ENTRY, entry.as_bytes())? {
            Entry { server: Some(server), token } => {
                let server = server.strip_prefix("https://").and_then(|server| server.parse::<SocketAddr>().ok()).ok_or_else(malformed)?.ip();
                let Token { authority, .. } = token.and_then(|token| token.parse().ok()).ok_or_else(malformed)?;
                Ok(Self::Joining(Join { server, authority }))
            }
            Entry { server: None, .. } => Ok(Self::Founding),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Configuration<const ROLE: Role> {
    pub(crate) address: IpAddr,
    pub(crate) traffic: Traffic,
    pub(crate) revision: String,
    pub(crate) token: Token,
    settings: [BTreeMap<String, Value>; 2],
    options: BTreeMap<&'static str, Value>,
    registries: Value,
}

impl<const ROLE: Role> Configuration<ROLE> {
    pub(crate) fn files(&self, is_known: impl Fn(&str) -> bool) -> [(&'static str, Content); 5] {
        let is_known = |option: &str| is_known(option.trim_end_matches('+'));
        let [cluster, node] = &self.settings;
        let cluster = cluster.iter().filter(|(option, _)| is_known(option)).collect::<BTreeMap<_, _>>();
        let options = self.options.iter().filter(|(option, _)| is_known(option)).collect::<BTreeMap<_, _>>();
        [
            ("/etc/rancher/k3s/config.yaml", private(&json!(cluster))),
            ("/etc/rancher/k3s/config.yaml.d/1-node.yaml", private(&json!(node))),
            (OPTIONS, private(&json!(options))),
            ("/etc/rancher/k3s/registries.yaml", private(&self.registries)),
            (REVISION, record(&self.revision, &self.token)),
        ]
    }

    pub(crate) fn entry(&self, phase: &Phase) -> (&'static str, Content) {
        let content = match phase {
            Phase::Founding => private(&json!({ "cluster-init": true })),
            Phase::Joining(Join { server, authority }) => private(&json!({ "server": format!("https://{}", SocketAddr::new(*server, PORT)), "token": self.token.secured(authority.as_deref()) })),
            Phase::Voting => Content::Absent,
        };
        (ENTRY, content)
    }
}

fn private(content: &Value) -> Content { Content::file(format!("{content:#}\n"), 0o600) }

fn record(revision: &str, token: &Token) -> Content { Content::file(format!("{revision} {}", hex::encode(token.password.expose_secret())), 0o600) }

pub(crate) fn with_token(options: BTreeMap<String, Value>, revision: &str, token: &Token) -> [(&'static str, Content); 3] {
    let options = options.into_iter().chain([("token".to_owned(), json!(token.password.expose_secret()))]).collect::<BTreeMap<_, _>>();
    [(OPTIONS, private(&json!(options))), (REVISION, record(revision, token)), (ENTRY, Content::Absent)]
}
