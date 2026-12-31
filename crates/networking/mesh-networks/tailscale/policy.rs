use core::{iter, net::IpAddr};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::join;
use itertools::Itertools;
use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstNode, CstObjectProp, CstRootNode};
use reqwest::Method;
use reqwest::header::{ACCEPT, CONTENT_TYPE, ETAG, HeaderValue, IF_MATCH};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::http::Response;
use zirbana_accounts::{Mutations, Operation, Owner, ProviderError};
use zirbana_reachability::rules;

use super::{Device, PROVIDER, Tailnet};
use crate::access::{ExternalPolicy, Ports, Protocol, Rules};
use crate::control_plane::{Access, Difference, Policies, Rule};
use crate::mesh::Revision;

// --- [VALUES] --------------------------------------------------------------------------

const HUJSON: HeaderValue = HeaderValue::from_static("application/hujson");

// --- [TYPES] ---------------------------------------------------------------------------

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
            Some(("ipset", _)) if let Some((id, _)) = own_set(selector) =>
                id == device.node_id && self.ipsets.get(selector).is_some_and(|set| set.iter().cloned().collect::<BTreeSet<_>>() == texts(&device.addresses)),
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

    fn rules(&self, devices: &[Device]) -> Vec<Rule> {
        let acls = self.acls.iter().flat_map(|Acl { src, dst, proto }| {
            let targets = dst.iter().filter_map(|target| target.rsplit_once(':'));
            targets.map(move |(target, ports)| Grant { src: src.clone(), dst: vec![target.to_owned()], ip: vec![iter::chain(proto.as_deref(), [ports]).join(":")] })
        });
        let selected = |selectors: &Vec<String>| {
            let selected = devices.iter().filter(|device| selectors.iter().any(|selector| self.selects(selector, device)));
            selected.map(|device| device.node_id.clone()).collect::<BTreeSet<_>>()
        };
        let rules = acls.chain(self.grants.iter().cloned()).map(|grant| {
            let opened = grant.ip.iter().map(|entry| entry.rsplit_once(':').unwrap_or(("*", entry)));
            let protocols = opened.flat_map(|(name, ports)| Protocol::read(name, [ports]).unwrap_or_else(|| vec![Protocol::Any])).collect();
            let [src, dst, ip] = [&grant.src, &grant.dst, &grant.ip].map(|parts| parts.join(", "));
            let name = format!("{src} to {dst} on {ip}");
            Rule { owner: grant.owner(), openings: vec![([&grant.src, &grant.dst].map(selected), protocols)], id: name.clone(), name }
        });
        rules.collect()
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

#[derive(Clone, Deserialize, Serialize)]
struct Grant {
    #[serde(default)]
    src: Vec<String>,
    #[serde(default)]
    dst: Vec<String>,
    #[serde(default)]
    ip: Vec<String>,
}

impl Grant {
    fn owner(&self) -> Option<Uuid> { self.src.iter().chain(&self.dst).map(|selector| Some(own_set(selector)?.1)).all_equal_value().ok().flatten() }
}

pub(crate) struct PolicyFile {
    version: Option<HeaderValue>,
    text: String,
    sections: Sections,
}

impl PolicyFile {
    pub(super) fn owned_tags(self) -> BTreeSet<String> { self.sections.tag_owners.into_keys().collect() }

    fn with(&self, holder: Uuid, sets: BTreeMap<String, BTreeSet<String>>, grants: Vec<Grant>) -> Result<String, ProviderError> {
        let root = parse(&self.text)?;
        let file = root.object_value_or_set();
        let section = |name: &str, empty: CstInputValue| {
            let stated = file.properties().into_iter().find(|property| property.decoded_name().is_some_and(|stated| stated.eq_ignore_ascii_case(name)));
            stated.unwrap_or_else(|| file.append(name, empty))
        };
        let ipsets = section("ipsets", jsonc_parser::json!({})).object_value_or_set();
        ipsets.properties().into_iter().filter(|set| set.decoded_name().and_then(|name| Some(own_set(&name)?.1)) == Some(holder)).for_each(CstObjectProp::remove);
        for (name, addresses) in sets {
            ipsets.append(&name, Vec::from_iter(addresses).into());
        }
        let granted = section("grants", jsonc_parser::json!([])).array_value_or_set();
        let holds = |element: &CstNode| Grant::deserialize(element.to_serde_value()?).ok()?.owner();
        granted.elements().into_iter().filter(|element| holds(element) == Some(holder)).for_each(CstNode::remove);
        for Grant { src, dst, ip } in grants {
            granted.append(jsonc_parser::json!({ "src": src, "dst": dst, "ip": ip }));
        }
        Ok(root.to_string())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCESS]

#[async_trait]
impl Policies for Tailnet {
    type Document = PolicyFile;

    async fn access(&self) -> Result<Access<PolicyFile>, ProviderError> {
        let (devices, file) = join(self.devices(), self.policy()).await;
        let (devices, file) = (devices?, file?);
        let rules = file.sections.rules(&devices);
        Ok(Access { peers: devices.into_iter().map(|device| (device.node_id, device.addresses)).collect(), rules, document: file })
    }

    async fn write(&self, Access { peers, document: file, .. }: &Access<PolicyFile>, Difference { owner: holder, declared, .. }: Difference<'_>, rules: Rules) -> Result<Revision<'_>, ProviderError> {
        #[derive(Deserialize)]
        struct Settings {
            #[serde(rename = "aclsExternallyManagedOn")]
            is_external: Option<bool>,
            #[serde(rename = "aclsExternalLink")]
            link: Option<String>,
        }
        let set = |peer: &str| Owner::name(&format!("ipset:{peer}"), holder);
        let sets = declared.iter().flat_map(|way| [way.from, way.to]).filter_map(|peer| Some((set(peer), texts(peers.get(peer)?)))).collect::<BTreeMap<_, _>>();
        let grants = declared.iter().map(|way| {
            let (protocol, ports) = way.protocol.wire();
            let ports = ports.filter(|ports| *ports != Ports::ALL).map_or_else(|| "*".to_owned(), |ports| ports.to_string());
            Grant { src: vec![set(way.from)], dst: vec![set(way.to)], ip: vec![iter::chain(protocol, [ports.as_str()]).join(":")] }
        });
        let grants = grants.collect::<Vec<_>>();
        let Settings { is_external, link } = self.api.get(["tailnet", &self.name, "settings"], &[]).await?;
        if is_external == Some(true) {
            let additions = format!("{:#}", json!({ "ipsets": sets, "grants": grants }));
            let external = ExternalPolicy { link: link.filter(|link| !link.is_empty()), additions };
            return Ok(Revision { rules: Rules { external: Some(external), ..rules }, write: None });
        }
        let text = file.with(holder, sets, grants)?;
        self.validate(&text).await?;
        let version = file.version.clone().ok_or_else(|| PROVIDER.refuse("the policy file", "Tailscale stated no version of it to compare a change with"))?;
        let request = self.api.request(Method::POST, ["tailnet", &self.name, "acl"])?.header(CONTENT_TYPE, HUJSON).header(IF_MATCH, version).body(text);
        Ok(Revision { rules, write: Some(Mutations::new().then([async move { self.api.send(request).await.map(|_| Operation::default()) }])) })
    }
}

impl Tailnet {
    pub(super) async fn policy(&self) -> Result<PolicyFile, ProviderError> {
        let request = self.api.request(Method::GET, ["tailnet", &self.name, "acl"])?.header(ACCEPT, HUJSON);
        let Response { headers, body, .. } = self.api.send(request).await?;
        let text = String::from_utf8_lossy(&body).into_owned();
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
        Ok(PolicyFile { version: headers.get(ETAG).cloned(), text, sections })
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
}

// --- [SELECTORS]

fn own_set(selector: &str) -> Option<(&str, Uuid)> {
    let (device, owner) = selector.strip_prefix("ipset:")?.rsplit_once('-')?;
    Some((device, owner.parse().ok()?))
}

fn texts(addresses: &BTreeSet<IpAddr>) -> BTreeSet<String> { addresses.iter().map(IpAddr::to_string).collect() }

fn contains(range: &str, address: IpAddr) -> bool {
    match range.split_once('-') {
        Some((first, last)) => first.parse().is_ok_and(|first: IpAddr| first <= address) && last.parse().is_ok_and(|last: IpAddr| address <= last),
        None => rules::range(range).is_some_and(|network| network.contains(&address)),
    }
}

fn parse(text: &str) -> Result<CstRootNode, ProviderError> {
    CstRootNode::parse(text, &ParseOptions::default()).map_err(|error| ProviderError::sdk(PROVIDER, "read the policy file")(error.to_string()))
}
