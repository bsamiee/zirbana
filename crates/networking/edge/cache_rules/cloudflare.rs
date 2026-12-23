use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::CacheRule;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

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

    pub async fn respect_origin(&self, host: &str, owner: &str) -> Result<CacheRule, ProviderError> {
        let desired = Rule::respect_origin(host, owner);
        let ruleset = match self.ruleset().await? {
            Some(ruleset) => ruleset,
            None => self.create_ruleset().await?,
        };
        let path = ["zones", &self.zone, "rulesets", &ruleset.id, "rules"];
        let request = match desired.held(&ruleset)? {
            Some((id, rule)) if *rule == (Rule { id: Some(id.to_owned()), ..desired.clone() }) => return Ok(CacheRule { id: id.to_owned(), revision: ruleset.version }),
            Some((id, _)) => self.client.request(Method::PATCH, path.into_iter().chain([id]))?,
            None => self.client.request(Method::POST, path)?,
        };
        let applied = self.client.write::<Ruleset>(request.json(&desired)).await?;
        let unconfirmed = |reason: &str| ProviderError::sdk(PROVIDER, "observe the cache rule change")(format!("the cache rule for {host} {reason}")).unconfirmed();
        match applied.rules.into_iter().find(|rule| rule.belongs_with(&desired)) {
            Some(Rule { id: Some(id), enabled, action, expression, .. }) if enabled == desired.enabled && action == desired.action && expression == desired.expression =>
                Ok(CacheRule { id, revision: applied.version }),
            Some(Rule { id: None, .. }) => Err(unconfirmed("returned no ID")),
            _ => Err(unconfirmed("differs from its request")),
        }
    }

    pub async fn delete(&self, host: &str, owner: &str) -> Result<(), ProviderError> {
        let rule = Rule::respect_origin(host, owner);
        let Some(ruleset) = self.ruleset().await? else { return Ok(()) };
        let Some((id, _)) = rule.held(&ruleset)? else { return Ok(()) };
        match self.client.write::<Ruleset>(self.client.request(Method::DELETE, ["zones", &self.zone, "rulesets", &ruleset.id, "rules", id])?).await {
            Ok(applied) if applied.rules.iter().any(|remaining| remaining.belongs_with(&rule)) =>
                Err(ProviderError::sdk(PROVIDER, "observe the cache rule removal")(format!("the cache rule for {host} remains")).unconfirmed()),
            Err(error) if error.status() != Some(StatusCode::NOT_FOUND) => Err(error),
            _ => Ok(()),
        }
    }

    async fn ruleset(&self) -> Result<Option<Ruleset>, ProviderError> {
        match self.client.read::<Ruleset>(self.client.request(Method::GET, ["zones", &self.zone, "rulesets", "phases", PHASE, "entrypoint"])?).await {
            Ok(ruleset) => Ok(Some(ruleset)),
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn create_ruleset(&self) -> Result<Ruleset, ProviderError> {
        let request = self.client.request(Method::POST, ["zones", &self.zone, "rulesets"])?.json(&serde_json::json!({ "name": "Cache rules", "kind": "zone", "phase": PHASE, "rules": [] }));
        match self.client.write::<Ruleset>(request).await {
            Err(source) if matches!(source.status(), Some(StatusCode::CONFLICT | StatusCode::BAD_REQUEST)) => self.ruleset().await?.ok_or(source),
            answer => answer,
        }
    }
}

#[derive(Deserialize)]
struct Ruleset {
    id: String,
    version: String,
    #[serde(default)]
    rules: Vec<Rule>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Rule {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    description: Option<String>,
    expression: String,
    action: String,
    #[serde(default)]
    action_parameters: Value,
    enabled: bool,
}

impl Rule {
    fn respect_origin(host: &str, owner: &str) -> Self {
        let domain = host.to_ascii_lowercase();
        let hostname = domain.trim_end_matches('.');
        let quoted = Value::from(hostname);
        Self {
            id: None,
            reference: Some(hostname.to_owned()),
            description: Some(owner.to_owned()),
            expression: format!("http.host eq {quoted}"),
            action: "set_cache_settings".to_owned(),
            action_parameters: serde_json::json!({
                "cache": true,
                "edge_ttl": { "mode": "bypass_by_default" },
                "browser_ttl": { "mode": "respect_origin" },
                "vary": { "default": { "action": "passthrough" } }
            }),
            enabled: true,
        }
    }

    fn belongs_with(&self, desired: &Self) -> bool { self.reference == desired.reference && self.description == desired.description }

    fn held<'ruleset>(&self, ruleset: &'ruleset Ruleset) -> Result<Option<(&'ruleset str, &'ruleset Self)>, ProviderError> {
        let matches = |rule: &&Self| {
            rule.reference.as_deref().zip(self.reference.as_deref()).is_some_and(|(found, expected)| found.eq_ignore_ascii_case(expected)) || rule.expression.eq_ignore_ascii_case(&self.expression)
        };
        let refused = |reason| ProviderError::Configuration { provider: PROVIDER, resource: format!("cache rule for {}", self.reference.as_deref().unwrap_or_default()), reason };
        match ruleset.rules.iter().filter(matches).collect::<Vec<_>>().as_slice() {
            [] => Ok(None),
            [rule] if rule.belongs_with(self) => rule.id.as_deref().map(|id| Some((id, *rule))).ok_or_else(|| refused("the held rule has no ID")),
            _ => Err(refused("unrelated cache rules already match the host")),
        }
    }
}
