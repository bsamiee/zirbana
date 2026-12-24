use core::ops::Deref;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::cloudflare::Client;
use zirbana_accounts::{Discovery, Observation, Operation, Owner, Provider, ProviderError, Recorded, Refusal, Resource, Scope, Standing, Submission, Supplier};

use super::PROVIDER;
use crate::tunnels::hostname;

// --- [VALUES] --------------------------------------------------------------------------

const PHASE: &str = "http_request_cache_settings";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct CacheRule {
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub expression: String,
    pub action: String,
    #[serde(default)]
    pub action_parameters: Value,
    pub enabled: bool,
}

impl CacheRule {
    #[must_use]
    pub fn respecting_origin(host: &str) -> Self {
        let hostname = hostname(host);
        Self {
            reference: Some(hostname.clone()),
            expression: format!("http.host eq {}", Value::from(hostname)),
            action: "set_cache_settings".to_owned(),
            action_parameters: json!({
                "cache": true,
                "edge_ttl": { "mode": "bypass_by_default" },
                "browser_ttl": { "mode": "respect_origin" },
                "vary": { "default": { "action": "passthrough" } }
            }),
            enabled: true,
        }
    }

    fn serves(&self, other: &Self) -> bool {
        self.reference.as_ref().zip(other.reference.as_ref()).is_some_and(|(own, named)| own.eq_ignore_ascii_case(named)) || self.expression.eq_ignore_ascii_case(&other.expression)
    }
}

impl Resource for CacheRule {
    type Change<'input> = &'input str;
    type Request<'input> = &'input str;

    fn compare(found: &Observation<Self>, host: &&str, _: Provider) -> Standing { if found.observed == Self::respecting_origin(host) { Standing::Settled } else { Standing::Differs } }
}

#[derive(Debug, Clone)]
pub struct CacheRules {
    client: Client,
    zone: String,
}

impl CacheRules {
    #[must_use]
    pub const fn new(client: Client, zone: String) -> Self { Self { client, zone } }

    pub async fn respect_origin(&self, host: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        match self.made(&host, owner).await? {
            Some(found) => (**self).change(&Recorded { identity: found.identity, owner: Some(owner) }, &host, owner).await,
            None => self.create(host, owner).await,
        }
    }

    pub async fn withdraw(&self, host: &str, owner: Uuid) -> Result<(), ProviderError> {
        match self.made(&host, owner).await? {
            Some(found) => self.remove(&Recorded { identity: found.identity, owner: Some(owner) }, owner).await.map(drop),
            None => Ok(()),
        }
    }

    async fn ruleset(&self) -> Result<Option<Ruleset>, ProviderError> { self.client.find(["zones", &self.zone, "rulesets", "phases", PHASE, "entrypoint"]).await }

    async fn create_ruleset(&self) -> Result<Ruleset, ProviderError> {
        let request = self.client.request(Method::POST, ["zones", &self.zone, "rulesets"])?.json(&json!({ "name": "Cache rules", "kind": "zone", "phase": PHASE, "rules": [] }));
        match self.client.write::<Ruleset>(request).await {
            Err(source) if matches!(source.status(), Some(StatusCode::CONFLICT | StatusCode::BAD_REQUEST)) => self.ruleset().await?.ok_or(source),
            answer => answer,
        }
    }

    async fn write(&self, method: Method, id: &str, settings: CacheRule, owner: Option<Uuid>) -> Result<Ruleset, ProviderError> {
        let written = Rule { id: None, description: owner.map(|owner| format!("{}={owner}", Owner::KEY)), settings };
        self.client.write(self.client.request(method, self.path(id))?.json(&written)).await
    }

    fn path<'rule>(&'rule self, id: &'rule str) -> impl Iterator<Item = &'rule str> {
        let (ruleset, rule) = id.split_once('/').map_or((id, None), |(ruleset, rule)| (ruleset, Some(rule)));
        ["zones", &self.zone, "rulesets", ruleset, "rules"].into_iter().chain(rule)
    }
}

impl Deref for CacheRules {
    type Target = dyn Supplier<CacheRule>;

    fn deref(&self) -> &Self::Target { self }
}

#[derive(Deserialize)]
struct Ruleset {
    id: String,
    #[serde(default)]
    rules: Vec<Rule>,
}

#[derive(Deserialize, Serialize)]
struct Rule {
    #[serde(skip_serializing)]
    id: Option<String>,
    description: Option<String>,
    #[serde(flatten)]
    settings: CacheRule,
}

impl Ruleset {
    fn serving(self, host: &str) -> Result<Option<Observation<CacheRule>>, ProviderError> {
        let wanted = CacheRule::respecting_origin(host);
        PROVIDER.unique(format_args!("the cache rule for {host}"), self.observe().filter(|found| found.observed.serves(&wanted)))
    }

    fn observe(self) -> impl Iterator<Item = Observation<CacheRule>> {
        let Self { id: ruleset, rules } = self;
        rules.into_iter().filter_map(move |Rule { id, description, settings }| {
            let id = format!("{ruleset}/{}", id?);
            Some(Observation::new(&id, &id, Owner::among(description.as_deref().and_then(|mark| mark.split_once('='))), true, settings))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Scope for CacheRules {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.zone.clone())) }
}

#[async_trait]
impl Supplier<CacheRule> for CacheRules {
    fn list(&self) -> Discovery<'_, CacheRule> { stream::once(self.ruleset()).map_ok(|held| stream::iter(held.into_iter().flat_map(Ruleset::observe).map(Ok))).try_flatten().boxed() }

    async fn recover(&self, host: &&str, _: Uuid) -> Result<Option<Observation<CacheRule>>, ProviderError> { self.ruleset().await?.map_or(Ok(None), |held| held.serving(host)) }

    async fn create(&self, host: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let ruleset = match self.ruleset().await? {
            Some(ruleset) => ruleset,
            None => self.create_ruleset().await?,
        };
        let id = ruleset.id.clone();
        let held = match ruleset.serving(host)? {
            Some(found) => Some(found),
            None => self.write(Method::POST, &id, CacheRule::respecting_origin(host), Some(owner)).await?.serving(host).map_err(ProviderError::unconfirmed)?,
        };
        let made = held.ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("the cache rule for {host}")).unconfirmed())?;
        made.is_owned_by(owner).ok_or_else(|| PROVIDER.refuse(host, Refusal::State("another cache rule already matches the host")))?;
        Ok(Submission::new(made.identity.id, None))
    }

    async fn mark(&self, found: &Observation<CacheRule>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.write(Method::PATCH, &found.identity.id, found.observed.clone(), Some(owner)).await.map(|_| None)
    }

    async fn apply(&self, found: &Observation<CacheRule>, host: &<CacheRule as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.write(Method::PATCH, &found.identity.id, CacheRule::respecting_origin(host), found.owning_request()).await.map(|_| None)
    }

    async fn delete(&self, found: &Observation<CacheRule>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(self.path(&found.identity.id)).await.map(|()| None) }
}
