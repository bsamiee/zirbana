use core::future::ready;

use futures::{StreamExt, TryStreamExt, stream};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Operation, Owner, ProviderError, Refusal, cloudflare::Client};
use zirbana_certificates::{Domain, InvalidName, SubjectName};

use crate::PROVIDER;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const EVERY: &str = "*";

const PHASE: &str = "http_request_cache_settings";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zone {
    pub client: Client,
    pub id: String,
    pub apex: String,
}

// --- [CERTIFICATES]

#[derive(Deserialize)]
struct Certificate {
    hosts: Vec<SubjectName>,
    status: Status,
}

#[derive(PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Active,
    #[serde(other)]
    Inactive,
}

impl Zone {
    pub async fn check_certificate(&self, host: &str) -> Result<(), ProviderError> {
        let name = SubjectName::from(domain(host)?);
        let universal = [domain(&self.apex)?, domain(&format!("*.{}", self.apex))?].map(|own| Ok::<_, ProviderError>(SubjectName::from(own)));
        let unread = ProviderError::unread(format!("the certificate of {host}, for which its token needs `SSL and Certificates Read`,"));
        let paths = [&["zones", &self.id, "ssl", "certificate_packs"][..], &["zones", &self.id, "custom_certificates"]];
        let certificates = stream::iter(paths).flat_map(|path| self.client.rows::<Certificate>(path.iter().copied(), [])).map_err(unread);
        let active = certificates
            .try_filter(|certificate| ready(certificate.status == Status::Active))
            .map_ok(|certificate| stream::iter(certificate.hosts.into_iter().map(Ok::<_, ProviderError>)))
            .try_flatten();
        let is_covered = stream::iter(universal).chain(active).try_any(|own| ready(own.covers(&name))).await?;
        is_covered.ok_or_else(|| PROVIDER.refuse(host, Refusal::Unsupported("no active certificate of its zone covers it, and visitors get a TLS error")))
    }
}

// --- [CACHE_RULES]

#[derive(Deserialize)]
struct Ruleset {
    id: String,
    rules: Option<Vec<StoredRule>>,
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

impl Zone {
    pub async fn respect_origin(&self, host: &str, owner: Uuid) -> Result<(), ProviderError> {
        let settings = json!({
            "cache": true,
            "edge_ttl": { "mode": "bypass_by_default" },
            "browser_ttl": { "mode": "respect_origin" },
            "vary": { "default": { "action": "passthrough" } }
        });
        self.reconcile(host, owner, Some(&settings)).await
    }

    pub async fn withdraw(&self, host: &str, owner: Uuid) -> Result<(), ProviderError> { self.reconcile(host, owner, None).await }

    async fn reconcile(&self, host: &str, owner: Uuid, settings: Option<&Value>) -> Result<(), ProviderError> {
        let host = hostname(host)?;
        let reference = Uuid::new_v5(&owner, host.as_bytes()).to_string();
        let write = async || {
            let api = self.client.at(["zones", &self.id, "rulesets"])?;
            let ruleset = api.find::<Ruleset>(["phases", PHASE, "entrypoint"]).await?;
            let mut rules = ruleset.iter().flat_map(|set| &set.rules).flatten();
            let stored = rules.find(|stored| stored.rule.reference == reference);
            let desired = settings.map(|settings| Rule {
                reference: reference.clone(),
                description: Some(Owner::inscribe(stored.and_then(|stored| stored.rule.description.as_deref()), owner)),
                expression: format!(r#"http.host wildcard "{host}""#),
                action_parameters: settings.clone(),
                enabled: true,
                position: None,
            });
            match (ruleset.as_ref().zip(stored), desired) {
                (None, None) => Ok(Operation::default()),
                (Some((set, stored)), None) => api.delete([set.id.as_str(), "rules", &stored.id]).await,
                (Some((_, stored)), Some(rule)) if stored.rule == rule && rules.all(|StoredRule { rule: next, .. }| !next.enabled || next.action_parameters == rule.action_parameters) =>
                    Ok(Operation::default()),
                (Some((set, stored)), Some(rule)) => api.submit(Method::PATCH, [set.id.as_str(), "rules", &stored.id], Some(&Rule { position: Some(json!({ "after": "" })), ..rule })).await,
                (None, Some(rule)) => match &ruleset {
                    Some(set) => api.submit(Method::POST, [set.id.as_str(), "rules"], Some(&rule)).await,
                    None => api.submit(Method::POST, [], Some(&json!({ "name": "Cache rules", "kind": "zone", "phase": PHASE, "rules": [rule] }))).await,
                },
            }
        };
        match write().await {
            Err(error) if !error.is_rejected() => write().await.map_err(ProviderError::unconfirmed),
            answer => answer,
        }
        .map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn domain(name: &str) -> Result<Domain, ProviderError> { name.parse().map_err(|_: InvalidName| PROVIDER.refuse(name, "a hostname is a domain name, with `*` as its first label alone")) }

pub(crate) fn hostname(name: &str) -> Result<String, ProviderError> {
    match name {
        EVERY => Ok(EVERY.to_owned()),
        name => domain(name).map(|domain| domain.to_string()),
    }
}
