use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{StreamExt, stream, stream::BoxStream};
use itertools::{Itertools, iproduct};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal, Status};
use crate::http::{Client, Protocol, Response};
use crate::natives::{self, Natives};
use crate::operations::{Mutations, Operation, Progress, gone};
use crate::orders::{Guarantees, Submission};
use crate::provider::Provider;
use crate::resource::{Location, Lookup, Observation, Owner, Ownership};
use crate::supplier::Scope;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANSWERS]

#[derive(Deserialize)]
struct Frame {
    #[serde(default)]
    links: Links,
    #[serde(default)]
    meta: BTreeMap<String, u64>,
    next_page_token: Option<String>,
    total_pages: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Links {
    pages: BTreeMap<String, String>,
    actions: Vec<Started>,
}

#[derive(Deserialize)]
struct Started {
    id: NonZero<u64>,
}

impl From<Started> for Operation {
    fn from(Started { id }: Started) -> Self { Self::new(format!("actions/{id}")) }
}

#[derive(PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ActionStatus {
    Completed,
    Errored,
    InProgress,
    #[serde(untagged)]
    Other(String),
}

#[derive(Deserialize)]
struct Action {
    id: NonZero<u64>,
    status: ActionStatus,
    #[serde(default, rename = "type")]
    kind: String,
}

impl From<Action> for Progress {
    fn from(Action { id, status, .. }: Action) -> Self {
        match status {
            ActionStatus::InProgress => Self::Pending { after: None },
            ActionStatus::Completed => Self::Finished,
            ActionStatus::Errored => Self::Failed { reason: format!("action {id} ended with an error") },
            ActionStatus::Other(status) => Self::unrecognized(PROVIDER, format_args!("action {id}"), status),
        }
    }
}

// --- [TEAMS]

#[derive(Debug, Clone, Deserialize)]
pub struct Account {
    pub status: String,
    team: Option<Reference>,
}

#[derive(Debug, Clone, Deserialize)]
struct Reference {
    uuid: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Endpoint {
    pub collections: &'static [&'static str],
    pub queries: &'static [&'static [(&'static str, &'static str)]] = &[&[]],
    pub tagged_as: Option<&'static str> = None,
}

impl Endpoint {
    pub fn at(self, id: &str) -> [&str; 2] {
        let collection = if id.contains(':') { self.collections.last() } else { self.collections.first() };
        [collection.copied().unwrap_or_default(), id]
    }
}

impl natives::Endpoint for Endpoint {}

#[derive(Debug, Clone)]
pub struct Team {
    pub client: Client,
    pub location: Location,
}

impl Team {
    pub fn connect(token: &str, region: Option<&str>) -> Result<Self, ProviderError> {
        let client = Client::hosted(PROVIDER, "https://api.digitalocean.com/v2/")?.authorized("Bearer", token)?;
        Ok(Self { client: client.with_protocol(Protocol { open, page_size: Some(("per_page", "200")), .. }), location: Location { region: region.map(str::to_owned), .. } })
    }

    pub async fn tag_resources<'id>(&self, tag: &str, kind: &str, ids: impl IntoIterator<Item = &'id str>) -> Result<Operation, ProviderError> {
        let created = match self.client.submit(Method::POST, ["tags"], Some(&json!({ "name": tag }))).await {
            Err(error) if error.status() == Status::Conflict => Operation::default(),
            answered => answered?,
        };
        match resources(kind, ids).as_slice() {
            [] => Ok(created),
            resources => self.client.submit(Method::POST, ["tags", tag, "resources"], Some(&json!({ "resources": resources }))).await,
        }
    }

    pub async fn post(&self, path: &[&str], body: Value) -> Result<Submission, ProviderError> {
        let (created, operation) = self.client.start::<Map<String, Value>>(Method::POST, path.iter().copied(), &body).await?;
        let id = ["id", "ip", "name"].into_iter().find_map(|field| created.get(field).filter(|id| !id.is_null()));
        Ok(Submission { id: id.map(|id| id.as_str().map_or_else(|| id.to_string(), str::to_owned)), operation })
    }

    pub async fn act(&self, resource: [&str; 2], body: Value) -> Result<Operation, ProviderError> {
        let path = || resource.into_iter().chain(["actions"]);
        match self.client.write::<Started>(Method::POST, path(), &body).await {
            Err(refused) if refused.status() == Status::Invalid => {
                let running = self.client.get::<Vec<Action>>(path(), &[]).await?.into_iter().find(|action| action.status == ActionStatus::InProgress);
                Err(running.map_or(refused, |Action { kind, .. }| {
                    PROVIDER.refuse(format_args!("{}, on which the action {kind} runs", resource.join("/")), Refusal::State("DigitalOcean changes it once that action ends"))
                }))
            }
            started => started.map(Operation::from),
        }
    }
}

#[async_trait]
impl Scope for Team {
    fn provider(&self) -> Provider { PROVIDER }
    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> {
        let read = async || self.client.get::<Account>(["account"], &[]).await.map(|account| account.team.and_then(|team| team.uuid).filter(|id| !id.is_empty()));
        self.client.cache.get("team", read).await
    }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> { self.client.progress::<Action>(receipt).await }
}

impl<N: DeserializeOwned + Clone + Send + Sync + 'static> Natives<N> for Team {
    type Endpoint = Endpoint;
    type Order = Value;

    fn guarantees(endpoint: Endpoint) -> Guarantees { Guarantees { ownership: endpoint.tagged_as.map_or(Ownership::ReadOnly, |_| Ownership::Writable), .. } }

    fn rows(&self, endpoint: Endpoint, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<N, ProviderError>> {
        stream::iter(iproduct!(endpoint.collections, endpoint.queries)).flat_map(|(collection, query)| self.client.rows([*collection], query.iter().copied())).boxed()
    }

    async fn fetch(&self, endpoint: Endpoint, id: &str) -> Result<Option<N>, ProviderError> { self.client.find(endpoint.at(id)).await }

    async fn submit(&self, endpoint: Endpoint, _: Option<String>, _: Uuid, body: Value) -> Result<Submission, ProviderError> {
        self.post(endpoint.collections.get(..1).unwrap_or_default(), body).await
    }

    async fn tag<T: Sync>(&self, endpoint: Endpoint, found: &Observation<T>, owner: Uuid) -> Result<Operation, ProviderError> {
        #[derive(Deserialize)]
        struct Tagged {
            tags: Option<Vec<String>>,
        }
        let (id, mark) = (found.identity.id.as_str(), owner_tag(owner));
        let kind = endpoint.tagged_as.ok_or_else(|| PROVIDER.unmarkable(id))?;
        let Tagged { tags } = self.client.find(endpoint.at(id)).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let former = tags.iter().flatten().filter(|held| **held != mark && held.split_once(':').is_some_and(|(key, _)| key == Owner::KEY));
        let removed = json!({ "resources": resources(kind, [id]) });
        let untagged = former.map(async |former| gone(self.client.submit(Method::DELETE, ["tags", former, "resources"], Some(&removed)).await));
        Mutations::new().then([self.tag_resources(&mark, kind, [id])]).then(untagged).await
    }

    async fn erase<T: Sync>(&self, endpoint: Endpoint, found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { self.client.delete(endpoint.at(&found.identity.id)).await }
}

// --- [VALUES] --------------------------------------------------------------------------

pub const PROVIDER: Provider = Provider::Digitalocean;
pub const DROPLETS: Endpoint = Endpoint { collections: &["droplets"], queries: &[&[], &[("type", "gpus")]], tagged_as: Some("droplet") };

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn network_tag(network: &str) -> String { format!("vpc:{network}") }
pub fn owner_tag(owner: Uuid) -> String { format!("{}:{owner}", Owner::KEY) }
pub fn marks<'tag>(tags: impl IntoIterator<Item = &'tag String>) -> impl Iterator<Item = (&'tag str, &'tag str)> { tags.into_iter().filter_map(|tag| tag.split_once(':')) }
pub fn marked<'tag>(tags: impl IntoIterator<Item = &'tag String>) -> Option<Owner> { Owner::among(marks(tags)) }

fn open(answer: Response) -> Result<Response, ProviderError> {
    let has_members = |answer: &Response| answer.status == StatusCode::FORBIDDEN && String::from_utf8_lossy(&answer.body).contains("with members");
    let answer = answer.accepted_or(|answer| if has_members(answer) { Status::Conflict.into() } else { answer.answer() })?;
    if answer.body.is_empty() {
        return Ok(answer);
    }
    let call = &answer.call;
    let Frame { links: Links { mut pages, actions }, meta, next_page_token, total_pages } = answer.decode()?;
    let following = || next_page_token.filter(|token| !token.is_empty()).map(|token| call.with("page_token", &token));
    let next = pages.remove("next").or_else(following).or_else(|| call.next_page(total_pages?));
    let members = answer.decode::<BTreeMap<String, &RawValue>>()?;
    let has_listing = members.values().any(|member| is_listing(member));
    let content = members.into_iter().filter(|(name, member)| !matches!(name.as_str(), "links" | "meta") && is_listing(member) == has_listing).exactly_one().ok();
    let body = content.map_or_else(|| answer.body.clone(), |(_, content)| answer.body.slice_ref(content.get().as_bytes()));
    Ok(Response { body, next, total: meta.get("total").copied(), operation: actions.into_iter().map(Operation::from).collect(), ..answer })
}

fn is_listing(member: &RawValue) -> bool { member.get().starts_with('[') }
fn resources<'id>(kind: &str, ids: impl IntoIterator<Item = &'id str>) -> Vec<Value> { ids.into_iter().map(|id| json!({ "resource_id": id, "resource_type": kind })).collect() }
