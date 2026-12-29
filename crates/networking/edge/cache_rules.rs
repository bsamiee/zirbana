use reqwest::Method;
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Owner, Provider, ProviderError, cloudflare::Client};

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
        let host = hostname(host, Provider::Cloudflare)?;
        reconcile(async || self.publish(&host, owner).await).await
    }

    pub async fn withdraw(&self, host: &str, owner: Uuid) -> Result<(), ProviderError> {
        let reference = reference(&hostname(host, Provider::Cloudflare)?, owner);
        let remove = async || match self.ruleset().await?.as_ref() {
            Some(set) if let Some((current, _)) = set.find(&reference) => self.client.delete(["zones", &self.zone, "rulesets", &set.id, "rules", &current.id]).await,
            _ => Ok(()),
        };
        reconcile(remove).await
    }

    async fn ruleset(&self) -> Result<Option<Ruleset>, ProviderError> { self.client.find(["zones", &self.zone, "rulesets", "phases", PHASE, "entrypoint"]).await }

    async fn publish(&self, host: &str, owner: Uuid) -> Result<(), ProviderError> {
        let ruleset = self.ruleset().await?;
        let reference = reference(host, owner);
        let existing = ruleset.as_ref().and_then(|ruleset| ruleset.find(&reference));
        let description = existing.and_then(|(current, _)| current.rule.description.as_deref());
        let rule = Rule {
            reference,
            description: Some(Owner::inscribe(description, owner)),
            expression: format!(r#"http.host wildcard "{host}""#),
            action_parameters: json!({
                "cache": true,
                "edge_ttl": { "mode": "bypass_by_default" },
                "browser_ttl": { "mode": "respect_origin" },
                "vary": { "default": { "action": "passthrough" } }
            }),
            enabled: true,
            position: None,
        };
        let endpoint = self.client.at(["zones", &self.zone, "rulesets"])?;
        let write = async |request| self.client.write::<IgnoredAny>(request).await.map(drop);
        match (&ruleset, existing) {
            (_, Some((current, later))) if current.rule == rule && later.iter().all(|next| !next.rule.enabled || next.rule.action_parameters == rule.action_parameters) => Ok(()),
            (Some(set), Some((current, _))) => write(endpoint.request(Method::PATCH, [set.id.as_str(), "rules", &current.id])?.json(&Rule { position: Some(json!({ "after": "" })), ..rule })).await,
            (Some(set), None) => write(endpoint.request(Method::POST, [set.id.as_str(), "rules"])?.json(&rule)).await,
            (None, _) => write(endpoint.request(Method::POST, [])?.json(&json!({ "name": "Cache rules", "kind": "zone", "phase": PHASE, "rules": [rule] }))).await,
        }
    }
}

#[derive(Deserialize)]
struct Ruleset {
    id: String,
    rules: Option<Vec<StoredRule>>,
}

impl Ruleset {
    fn find(&self, reference: &str) -> Option<(&StoredRule, &[StoredRule])> {
        let mut rules = self.rules.as_ref()?.iter();
        Some((rules.find(|entry| entry.rule.reference == reference)?, rules.as_slice()))
    }
}

#[derive(Deserialize)]
struct StoredRule {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn reconcile(change: impl AsyncFn() -> Result<(), ProviderError>) -> Result<(), ProviderError> {
    match change().await {
        Err(error) if !error.is_rejected() => change().await.map_err(ProviderError::unconfirmed),
        result => result,
    }
}

fn reference(host: &str, owner: Uuid) -> String { Uuid::new_v5(&owner, host.as_bytes()).to_string() }
