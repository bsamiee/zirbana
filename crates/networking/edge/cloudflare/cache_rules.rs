use reqwest::Method;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Owner, ProviderError};

use crate::tunnels::hostname;

// --- [VALUES] --------------------------------------------------------------------------

const PHASE: &str = "http_request_cache_settings";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CacheRules {
    client: Client,
    zone: String,
}

impl CacheRules {
    #[must_use]
    pub const fn new(client: Client, zone: String) -> Self { Self { client, zone } }

    pub async fn respect_origin(&self, host: &str, owner: Uuid) -> Result<(), ProviderError> {
        let host = hostname(host)?;
        self.settle(|ruleset| published(ruleset, &host, owner)).await
    }

    pub async fn withdraw(&self, host: &str, owner: Uuid) -> Result<(), ProviderError> {
        let host = hostname(host)?;
        self.settle(|ruleset| withdrawn(ruleset?, &host, owner)).await
    }

    async fn settle(&self, remaining: impl Fn(Option<Ruleset>) -> Option<Write>) -> Result<(), ProviderError> {
        let write = self.ruleset().await.map(&remaining)?;
        match self.send(write.as_ref()).await {
            Ok(()) => Ok(()),
            Err(source) => match self.ruleset().await.map(&remaining) {
                Ok(next) if next != write => self.send(next.as_ref()).await,
                Ok(_) | Err(_) => Err(source),
            },
        }
    }

    async fn ruleset(&self) -> Result<Option<Ruleset>, ProviderError> { self.client.find(["zones", &self.zone, "rulesets", "phases", PHASE, "entrypoint"]).await }

    async fn send(&self, write: Option<&Write>) -> Result<(), ProviderError> {
        match write {
            None => Ok(()),
            Some(Write { method, path, body }) => {
                let path = ["zones", &self.zone, "rulesets"].into_iter().chain(path.iter().map(String::as_str));
                let request = self.client.request(method.clone(), path)?;
                let stated = match body {
                    Some(body) => request.json(body),
                    None => request,
                };
                self.client.write::<IgnoredAny>(stated).await.map(drop)
            }
        }
    }
}

#[derive(PartialEq, Eq)]
struct Write {
    method: Method,
    path: Vec<String>,
    body: Option<Value>,
}

#[derive(Deserialize)]
struct Ruleset {
    id: String,
    rules: Option<Vec<Held>>,
}

#[derive(Deserialize)]
struct Held {
    id: String,
    #[serde(flatten)]
    rule: Rule,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "action", rename = "set_cache_settings")]
struct Rule {
    #[serde(rename = "ref")]
    reference: String,
    description: Option<String>,
    expression: String,
    #[serde(default)]
    action_parameters: Value,
    enabled: bool,
}

impl Rule {
    fn respecting_origin(host: &str, owner: Uuid, note: Option<&str>) -> Self {
        Self {
            reference: reference(host, owner),
            description: Some(Owner::inscribe(note, owner)),
            expression: format!(r#"http.host wildcard "{host}""#),
            action_parameters: json!({
                "cache": true,
                "origin_cache_control": true,
                "edge_ttl": { "mode": "bypass_by_default" },
                "browser_ttl": { "mode": "respect_origin" },
                "vary": { "default": { "action": "passthrough" } }
            }),
            enabled: true,
        }
    }

    fn yields_to(&self, later: &Self) -> bool { later.enabled && later.action_parameters != self.action_parameters }
}

#[derive(Serialize)]
struct Placed {
    #[serde(flatten)]
    rule: Rule,
    position: Value,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn published(ruleset: Option<Ruleset>, host: &str, owner: Uuid) -> Option<Write> {
    match ruleset {
        None => {
            let rule = Rule::respecting_origin(host, owner, None);
            Some(Write { method: Method::POST, path: Vec::new(), body: Some(json!({ "name": "Cache rules", "kind": "zone", "phase": PHASE, "rules": [rule] })) })
        }
        Some(Ruleset { id, rules }) => {
            let (rules, reference) = (rules.unwrap_or_default(), reference(host, owner));
            let onwards = rules.iter().position(|held| held.rule.reference == reference).and_then(|at| rules.get(at..)).unwrap_or_default();
            let rule = Rule::respecting_origin(host, owner, onwards.first().and_then(|held| held.rule.description.as_deref()));
            match onwards {
                [] => Some(Write { method: Method::POST, path: vec![id, "rules".to_owned()], body: Some(json!(rule)) }),
                [held, later @ ..] if held.rule == rule && !later.iter().any(|other| rule.yields_to(&other.rule)) => None,
                [held, ..] => {
                    let last = Placed { rule, position: json!({ "after": "" }) };
                    Some(Write { method: Method::PATCH, path: vec![id, "rules".to_owned(), held.id.clone()], body: Some(json!(last)) })
                }
            }
        }
    }
}

fn withdrawn(Ruleset { id, rules }: Ruleset, host: &str, owner: Uuid) -> Option<Write> {
    let reference = reference(host, owner);
    let held = rules?.into_iter().find(|held| held.rule.reference == reference)?;
    Some(Write { method: Method::DELETE, path: vec![id, "rules".to_owned(), held.id], body: None })
}

fn reference(host: &str, owner: Uuid) -> String { Uuid::new_v5(&owner, host.as_bytes()).to_string() }
