use core::iter;
use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::join;
use ipnet::IpNet;
use itertools::Itertools;
use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstNode, CstObject, CstObjectProp, CstRootNode};
use reqwest::header::{ACCEPT, CONTENT_TYPE, ETAG, HeaderValue, IF_MATCH};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::http::Response;
use zirbana_accounts::{Identity, Owner, Provider, ProviderError, Refusal, Scope, uncontended};

use super::{Device, Tailnet};
use crate::access::{Connection, ExternalPolicy, Policies, Protocol, Rules};
use crate::control_plane::openings::{Opening, exceed};

// --- [VALUES] --------------------------------------------------------------------------

const HUJSON: HeaderValue = HeaderValue::from_static("application/hujson");

const PROVIDER: Provider = Provider::Tailscale;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [POLICY_FILES]

#[derive(Deserialize)]
struct Sections {
    #[serde(default)]
    acls: Vec<Acl>,
    #[serde(default)]
    grants: Vec<Grant>,
    #[serde(default)]
    groups: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    hosts: BTreeMap<String, String>,
    #[serde(default)]
    ipsets: BTreeMap<String, Vec<String>>,
    #[serde(default, rename = "tagowners")]
    tag_owners: BTreeMap<String, Value>,
}

impl Sections {
    fn selects(&self, selector: &str, device: &Device) -> bool {
        let is_tagged = device.tags.as_ref().is_some_and(|tags| !tags.is_empty());
        let belongs_to = |user: &str| !is_tagged && device.user == user;
        let holds = |range: &str| device.addresses.iter().any(|address| contains(range, *address));
        match selector.split_once(':') {
            _ if selector == "*" => true,
            _ if selector.contains('@') => belongs_to(selector),
            Some(("tag", _)) => device.tags.iter().flatten().any(|tag| tag == selector),
            Some(("group", _)) => self.groups.get(selector).into_iter().flatten().any(|user| belongs_to(user)),
            Some(("autogroup", "danger-all")) => true,
            Some(("autogroup", "tagged")) => is_tagged,
            Some(("autogroup", "internet" | "shared")) => false,
            Some(("autogroup", _)) => !is_tagged,
            Some(("host", name)) => self.hosts.get(name).is_some_and(|range| holds(range)),
            Some(("ipset", _)) => {
                let operations = self.ipsets.get(selector).into_iter().flatten().rev().map(|operation| match operation.split_once(' ') {
                    Some((action, target)) => (action != "remove", target),
                    None => (true, operation.as_str()),
                });
                operations.into_iter().find(|(_, target)| self.selects(target, device)).is_some_and(|(is_added, _)| is_added)
            }
            _ => holds(self.hosts.get(selector).map_or(selector, String::as_str)),
        }
    }
}

#[derive(Deserialize)]
struct Acl {
    #[serde(default, alias = "users")]
    src: Vec<String>,
    #[serde(default, alias = "ports")]
    dst: Vec<String>,
    proto: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
struct Grant {
    #[serde(default)]
    src: Vec<String>,
    #[serde(default)]
    dst: Vec<String>,
    #[serde(default)]
    ip: Vec<String>,
}

impl Grant {
    fn owner(&self) -> Option<Uuid> { self.src.iter().chain(&self.dst).map(|selector| owner(selector)).all_equal_value().ok().flatten() }
}

pub(super) struct PolicyFile {
    version: Option<HeaderValue>,
    text: String,
    sections: Sections,
}

impl PolicyFile {
    fn new(version: Option<HeaderValue>, text: String) -> Result<Self, ProviderError> {
        let lowercase = |section: Value| match section {
            Value::Object(fields) => fields.into_iter().map(|(key, value)| (key.to_ascii_lowercase(), value)).collect(),
            section => section,
        };
        let sections = match parse(&text)?.to_serde_value() {
            Some(Value::Object(sections)) => sections.into_iter().map(|(name, section)| match section {
                Value::Array(rules) => (name.to_ascii_lowercase(), rules.into_iter().map(lowercase).collect()),
                section => (name.to_ascii_lowercase(), section),
            }),
            _ => return Err(PROVIDER.refuse("the policy file", "it holds no object")),
        };
        let sections = PROVIDER.decode(sections.collect::<Value>())?;
        Ok(Self { version, text, sections })
    }

    pub(super) fn owned_tags(self) -> BTreeSet<String> { self.sections.tag_owners.into_keys().collect() }

    fn wider(&self, connections: &BTreeSet<Connection>, members: &BTreeMap<&str, &Device>) -> BTreeSet<String> {
        let Sections { acls, grants, .. } = &self.sections;
        let acls = acls.iter().flat_map(|Acl { src, dst, proto }| {
            let targets = dst.iter().filter_map(|target| target.rsplit_once(':'));
            targets.map(move |(target, ports)| (src, target, openings(proto.as_deref(), ports), format!("{} to {target}:{ports}", src.iter().format(", "))))
        });
        let grants = grants.iter().filter(|grant| grant.owner().is_none()).flat_map(|Grant { src, dst, ip }| {
            let opened = ip.iter().flat_map(|entry| entry.rsplit_once(':').map_or_else(|| openings(None, entry), |(protocol, ports)| openings(Some(protocol), ports))).collect::<Vec<_>>();
            dst.iter().map(move |target| (src, target.as_str(), opened.clone(), format!("{} to {target} on {}", src.iter().format(", "), ip.iter().format(", "))))
        });
        let selects = |selector: &str, member: &Identity| members.get(member.id.as_str()).is_some_and(|device| self.sections.selects(selector, device));
        let wider = acls.chain(grants).filter(|(sources, target, opened, _)| exceed(opened, connections, |from, to| selects(target, to) && sources.iter().any(|source| selects(source, from))));
        wider.map(|(.., rule)| rule).collect()
    }
}

struct Revision {
    version: HeaderValue,
    text: String,
}

// --- [OWN_RULES]

struct OwnRules {
    owner: Uuid,
    sets: BTreeMap<String, BTreeSet<String>>,
    grants: BTreeMap<Grant, Connection>,
}

impl OwnRules {
    fn new(owner: Uuid, connections: &BTreeSet<Connection>, members: &BTreeMap<&str, &Device>) -> Result<Self, ProviderError> {
        let set = |member: &Identity| Owner::name(&format!("ipset:{}", member.id), owner);
        let connected = connections.iter().flat_map(|Connection { from, to, .. }| [from, to]).collect::<BTreeSet<_>>();
        let sets = connected.into_iter().map(|member| {
            let device = members.get(member.id.as_str()).ok_or_else(|| PROVIDER.refuse(&member.id, Refusal::Absent))?;
            Ok((set(member), device.addresses.iter().map(IpAddr::to_string).collect()))
        });
        let sets = sets.collect::<Result<_, ProviderError>>()?;
        let grants = connections.iter().map(|connection| {
            let Connection { from, to, .. } = connection;
            (Grant { src: vec![set(from)], dst: vec![set(to)], ip: vec![connection.opening()] }, connection.clone())
        });
        Ok(Self { owner, sets, grants: grants.collect() })
    }

    fn owns(&self, grant: &Grant) -> bool { grant.owner() == Some(self.owner) }

    fn is_own(&self, set: &str) -> bool { owner(set) == Some(self.owner) }

    fn missing(&self, file: &PolicyFile) -> BTreeSet<Connection> {
        let is_stated = |set: &String| file.sections.ipsets.get(set).map(|addresses| addresses.iter().cloned().collect::<BTreeSet<_>>()).as_ref() == self.sets.get(set);
        let missing = self.grants.iter().filter(|(grant, _)| !(file.sections.grants.contains(grant) && grant.src.iter().chain(&grant.dst).all(is_stated)));
        missing.map(|(_, connection)| connection.clone()).collect()
    }

    fn obsolete(&self, file: &PolicyFile) -> BTreeSet<String> {
        let sets = file.sections.ipsets.keys().filter(|set| self.is_own(set) && !self.sets.contains_key(*set)).cloned();
        let grants = file.sections.grants.iter().filter(|grant| self.owns(grant) && !self.grants.contains_key(grant));
        sets.chain(grants.map(|grant| format!("{} to {}", grant.src.iter().format(", "), grant.dst.iter().format(", ")))).collect()
    }

    fn additions(&self) -> String { format!("{:#}", json!({ "ipsets": self.sets, "grants": self.grants.keys().collect::<Vec<_>>() })) }

    fn applied(&self, text: &str) -> Result<String, ProviderError> {
        let root = parse(text)?;
        let file = root.object_value_or_set();
        let sets = section(&file, "ipsets", CstInputValue::Object(Vec::new())).object_value_or_set();
        sets.properties().into_iter().filter(|property| self.replaces_set(property)).for_each(CstObjectProp::remove);
        let stated = sets.properties().iter().filter_map(CstObjectProp::decoded_name).collect::<BTreeSet<_>>();
        for (name, addresses) in self.sets.iter().filter(|(name, _)| !stated.contains(*name)) {
            sets.append(name, strings(addresses));
        }
        let grants = section(&file, "grants", CstInputValue::Array(Vec::new())).array_value_or_set();
        grants.elements().into_iter().filter(|element| grant(element).is_some_and(|grant| self.owns(&grant) && !self.grants.contains_key(&grant))).for_each(CstNode::remove);
        let stated = grants.elements().iter().filter_map(grant).collect::<BTreeSet<_>>();
        for Grant { src, dst, ip } in self.grants.keys().filter(|grant| !stated.contains(*grant)) {
            let fields = [("src", src), ("dst", dst), ("ip", ip)].map(|(field, values)| (field.to_owned(), strings(values)));
            grants.append(CstInputValue::Object(fields.to_vec()));
        }
        Ok(root.to_string())
    }

    fn replaces_set(&self, property: &CstObjectProp) -> bool {
        let addresses = || BTreeSet::<String>::deserialize(property.to_serde_value()?).ok();
        property.decoded_name().is_some_and(|name| self.is_own(&name) && self.sets.get(&name) != addresses().as_ref())
    }
}

// --- [ACCESS]

#[async_trait]
impl Policies for Tailnet {
    async fn compare(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<Rules, ProviderError> { self.rules(owner, connections).await.map(|(_, rules)| rules) }

    async fn reconcile(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<Rules, ProviderError> {
        let revise = async || match self.rules(owner, connections).await? {
            (Some(revision), rules) => self.replace(revision).await.map(|()| Rules { missing: BTreeSet::new(), obsolete: BTreeSet::new(), ..rules }),
            (None, rules) => Ok(rules),
        };
        uncontended(self.limits(), |error| error.status() == Some(StatusCode::PRECONDITION_FAILED), revise).await
    }
}

impl Tailnet {
    pub(super) async fn policy(&self) -> Result<PolicyFile, ProviderError> {
        let request = self.api.request(Method::GET, ["tailnet", &self.name, "acl"])?.header(ACCEPT, HUJSON);
        let Response { headers, body, .. } = self.api.send(request).await?.accepted()?;
        PolicyFile::new(headers.get(ETAG).cloned(), String::from_utf8_lossy(&body).into_owned())
    }

    async fn rules(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<(Option<Revision>, Rules), ProviderError> {
        let (devices, file) = join(self.devices(), self.policy()).await;
        let (devices, file) = (devices?, file?);
        let members = devices.iter().map(|device| (device.node_id.as_str(), device)).collect::<BTreeMap<_, _>>();
        let own = OwnRules::new(owner, connections, &members)?;
        let rules = Rules { missing: own.missing(&file), obsolete: own.obsolete(&file), wider: file.wider(connections, &members), external: self.external(&own).await? };
        if rules.external.is_some() || (rules.missing.is_empty() && rules.obsolete.is_empty()) {
            return Ok((None, rules));
        }
        let text = own.applied(&file.text)?;
        self.validate(&text).await?;
        let version = file.version.ok_or_else(|| PROVIDER.refuse("the policy file", "Tailscale stated no version of it to compare a change with"))?;
        Ok((Some(Revision { version, text }), rules))
    }

    async fn validate(&self, text: &str) -> Result<(), ProviderError> {
        #[derive(Deserialize)]
        struct Findings {
            message: Option<String>,
            #[serde(default)]
            data: Vec<Finding>,
        }
        #[derive(Deserialize)]
        struct Finding {
            #[serde(default)]
            errors: Vec<String>,
        }
        let request = self.api.request(Method::POST, ["tailnet", &self.name, "acl", "validate"])?.header(CONTENT_TYPE, HUJSON).body(text.to_owned());
        let Findings { message, data } = self.api.query(request).await?.decode()?;
        let has_failed = data.is_empty() || data.iter().any(|finding| !finding.errors.is_empty());
        let failure = message.filter(|message| has_failed && !message.is_empty());
        let failed = |message| ProviderError::sdk(PROVIDER, "accept the policy file with these rules")(iter::once(message).chain(data.into_iter().flat_map(|finding| finding.errors)).join(". "));
        failure.map_or(Ok(()), |message| Err(failed(message)))
    }

    async fn replace(&self, Revision { version, text }: Revision) -> Result<(), ProviderError> {
        let request = self.api.request(Method::POST, ["tailnet", &self.name, "acl"])?.header(CONTENT_TYPE, HUJSON).header(IF_MATCH, version).body(text);
        self.api.send(request).await.and_then(Response::accepted).map(drop).map_err(ProviderError::mutation)
    }

    async fn external(&self, own: &OwnRules) -> Result<Option<ExternalPolicy>, ProviderError> {
        #[derive(Deserialize)]
        struct Settings {
            #[serde(rename = "aclsExternallyManagedOn")]
            is_external: Option<bool>,
            #[serde(rename = "aclsExternalLink")]
            link: Option<String>,
        }
        let Settings { is_external, link } = self.api.get(["tailnet", &self.name, "settings"], &[]).await?;
        Ok((is_external == Some(true)).then(|| ExternalPolicy { link: link.filter(|link| !link.is_empty()), additions: own.additions() }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTORS]

fn owner(selector: &str) -> Option<Uuid> { selector.strip_prefix("ipset:")?.rsplit_once('-')?.1.parse().ok() }

fn contains(range: &str, address: IpAddr) -> bool {
    match range.split_once('-') {
        Some((first, last)) => first.parse().is_ok_and(|first: IpAddr| first <= address) && last.parse().is_ok_and(|last: IpAddr| address <= last),
        None => range.parse::<IpNet>().map_or_else(|_| range.parse() == Ok(address), |network| network.contains(&address)),
    }
}

fn openings(protocol: Option<&str>, ports: &str) -> Vec<Opening> {
    let protocol = match protocol {
        Some("icmp" | "1" | "ipv6-icmp" | "58") => return Vec::new(),
        Some("tcp" | "6") => Some(Protocol::Tcp),
        Some("udp" | "17") => Some(Protocol::Udp),
        None | Some(_) => None,
    };
    let ranges = ports.split(',').map(|ports| ports.split_once('-').unwrap_or((ports, ports)));
    ranges.map(|(first, last)| Opening { protocol, ports: first.parse().unwrap_or(0)..=last.parse().unwrap_or(u16::MAX) }).collect()
}

// --- [EDITING]

fn parse(text: &str) -> Result<CstRootNode, ProviderError> {
    CstRootNode::parse(text, &ParseOptions::default()).map_err(|error| ProviderError::sdk(PROVIDER, "read the policy file")(error.to_string()))
}

fn section(file: &CstObject, name: &str, empty: CstInputValue) -> CstObjectProp {
    let stated = file.properties().into_iter().find(|property| property.decoded_name().is_some_and(|stated| stated.eq_ignore_ascii_case(name)));
    stated.unwrap_or_else(|| file.append(name, empty))
}

fn grant(element: &CstNode) -> Option<Grant> { Grant::deserialize(element.to_serde_value()?).ok() }

fn strings<'item>(items: impl IntoIterator<Item = &'item String>) -> CstInputValue { CstInputValue::Array(items.into_iter().cloned().map(CstInputValue::String).collect()) }
