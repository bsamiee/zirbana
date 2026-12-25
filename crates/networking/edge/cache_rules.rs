use futures::TryFutureExt;
use reqwest::Method;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Owner, ProviderError};

use crate::hostnames::hostname;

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
        self.publish(&host, owner).or_else(|_| self.publish(&host, owner)).await
    }

    pub async fn withdraw(&self, host: &str, owner: Uuid) -> Result<(), ProviderError> {
        let reference = reference(&hostname(host)?, owner);
        self.remove(&reference).or_else(|_| self.remove(&reference)).await
    }

    async fn publish(&self, host: &str, owner: Uuid) -> Result<(), ProviderError> {
        let ruleset = self.ruleset().await?;
        let held = ruleset.as_ref().map_or_default(|ruleset| ruleset.onwards(&reference(host, owner)));
        let rule = Rule::respecting_origin(host, owner, held.first().and_then(|held| held.rule.description.as_deref()));
        let request = match (&ruleset, held) {
            (_, [held, later @ ..]) if held.rule == rule && !later.iter().any(|later| rule.yields_to(&later.rule)) => None,
            (Some(ruleset), [held, ..]) => Some((Method::PATCH, vec![ruleset.id.as_str(), "rules", &held.id], json!(Rule { position: Some(json!({ "after": "" })), ..rule }))),
            (Some(ruleset), []) => Some((Method::POST, vec![ruleset.id.as_str(), "rules"], json!(rule))),
            (None, _) => Some((Method::POST, Vec::new(), json!({ "name": "Cache rules", "kind": "zone", "phase": PHASE, "rules": [rule] }))),
        };
        match request {
            Some((method, path, body)) => {
                let stated = self.client.request(method, ["zones", &self.zone, "rulesets"].into_iter().chain(path))?.json(&body);
                self.client.write::<IgnoredAny>(stated).await.map(drop)
            }
            None => Ok(()),
        }
    }

    async fn remove(&self, reference: &str) -> Result<(), ProviderError> {
        let ruleset = self.ruleset().await?;
        match ruleset.as_ref().map(|ruleset| (ruleset, ruleset.onwards(reference))) {
            Some((ruleset, [held, ..])) => self.client.delete(["zones", &self.zone, "rulesets", &ruleset.id, "rules", &held.id]).await,
            _ => Ok(()),
        }
    }

    async fn ruleset(&self) -> Result<Option<Ruleset>, ProviderError> { self.client.find(["zones", &self.zone, "rulesets", "phases", PHASE, "entrypoint"]).await }
}

#[derive(Deserialize)]
struct Ruleset {
    id: String,
    rules: Option<Vec<Held>>,
}

impl Ruleset {
    fn onwards(&self, reference: &str) -> &[Held] {
        let rules = self.rules.as_deref().unwrap_or_default();
        rules.iter().position(|held| held.rule.reference == reference).and_then(|at| rules.get(at..)).unwrap_or_default()
    }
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
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    position: Option<Value>,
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
            position: None,
        }
    }

    fn yields_to(&self, later: &Self) -> bool { later.enabled && later.action_parameters != self.action_parameters }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn reference(host: &str, owner: Uuid) -> String { Uuid::new_v5(&owner, host.as_bytes()).to_string() }
