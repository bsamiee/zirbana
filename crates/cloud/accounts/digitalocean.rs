use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use derive_more::Deref;
use futures::{StreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::http::{self, Protocol, Response, omit_nulls};
use crate::natives::{Kind, Natives};
use crate::operations::{Mutations, Operation, Progress, gone};
use crate::orders::Submission;
use crate::provider::Provider;
use crate::resource::{Location, Lookup, Observation, Owner};
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Debug, Clone, Deref)]
pub struct Client(http::Client);

impl From<http::Client> for Client {
    fn from(api: http::Client) -> Self { Self(api.with_protocol(Protocol { open, page_size: Some(("per_page", "200")), .. })) }
}

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://api.digitalocean.com/v2/")?.authorized("Bearer", token).map(Self::from) }

    pub async fn account(&self) -> Result<Account, ProviderError> { self.get(["account"], &[]).await }

    pub async fn team(&self) -> Result<Option<String>, ProviderError> {
        let read = async || self.account().await.map(|account| account.team.and_then(|team| team.uuid).filter(|id| !id.is_empty()));
        self.cache.get("team", read).await
    }

    pub async fn tag<'id>(&self, tag: &str, kind: &str, ids: impl IntoIterator<Item = &'id str>) -> Result<Operation, ProviderError> {
        let created = match self.submit(Method::POST, ["tags"], Some(&json!({ "name": tag }))).await {
            Err(error) if error.status() == Some(StatusCode::CONFLICT) => Operation::default(),
            answered => answered?,
        };
        match resources(kind, ids).as_slice() {
            [] => Ok(created),
            resources => self.submit(Method::POST, ["tags", tag, "resources"], Some(&json!({ "resources": resources }))).await,
        }
    }

    async fn untag<'id>(&self, tag: &str, kind: &str, ids: impl IntoIterator<Item = &'id str>) -> Result<Operation, ProviderError> {
        gone(self.submit(Method::DELETE, ["tags", tag, "resources"], Some(&json!({ "resources": resources(kind, ids) }))).await)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Account {
    pub status: String,
    team: Option<TeamReference>,
}

#[derive(Debug, Clone, Deserialize)]
struct TeamReference {
    uuid: Option<String>,
}

// --- [ANSWERS]

fn open(answer: Response) -> Result<Response, ProviderError> {
    let answer = answer.accepted()?;
    if answer.body.is_empty() {
        return Ok(answer);
    }
    let call = &answer.call;
    let Frame { links: Links { pages, actions }, meta, next_page_token, total_pages } = answer.decode()?;
    let following = || total_pages.filter(|last| call.page() < *last).map(|_| call.next_page());
    let next = pages.and_then(|pages| pages.next).or_else(|| next_page_token.filter(|token| !token.is_empty()).map(|token| call.with("page_token", &token))).or_else(following);
    let members = answer.decode::<BTreeMap<String, &RawValue>>()?;
    let has_listing = members.values().any(|member| is_listing(member));
    let content = members.into_iter().filter(|(name, member)| !matches!(name.as_str(), "links" | "meta") && is_listing(member) == has_listing).exactly_one().ok();
    let body = content.map_or_else(|| answer.body.clone(), |(_, content)| answer.body.slice_ref(content.get().as_bytes()));
    Ok(Response { body, next, total: meta.and_then(|meta| meta.total), operation: actions.into_iter().map(Operation::from).collect(), ..answer })
}

fn is_listing(member: &RawValue) -> bool { member.get().starts_with('[') }

#[derive(Deserialize)]
struct Frame {
    #[serde(default)]
    links: Links,
    meta: Option<Meta>,
    next_page_token: Option<String>,
    total_pages: Option<u64>,
}

#[derive(Default, Deserialize)]
struct Links {
    pages: Option<Pages>,
    #[serde(default)]
    actions: Vec<Action>,
}

#[derive(Deserialize)]
struct Pages {
    next: Option<String>,
}

#[derive(Deserialize)]
struct Meta {
    total: Option<u64>,
}

#[derive(Deserialize)]
struct Action {
    id: NonZero<u64>,
    status: Option<ActionStatus>,
    #[serde(default, rename = "type")]
    kind: String,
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

impl From<Action> for Operation {
    fn from(action: Action) -> Self { Self::new(action.id.get()) }
}

// --- [TEAMS]

#[derive(Debug, Clone)]
pub struct Team {
    pub client: Client,
    pub location: Location,
}

impl Team {
    pub const fn new(client: Client, region: Option<String>) -> Self { Self { client, location: Location { region, zone: None } } }

    pub async fn post(&self, path: &[&str], body: Value) -> Result<Submission, ProviderError> {
        let (created, operation) = self.client.start::<Map<String, Value>>(Method::POST, path.iter().copied(), &omit_nulls(body)).await?;
        let id = ["id", "ip", "name"].into_iter().find_map(|field| created.get(field).filter(|id| !id.is_null()));
        Ok(Submission { id: id.map(|id| id.as_str().map_or_else(|| id.to_string(), str::to_owned)), operation })
    }

    pub async fn act<T>(&self, id: &str, body: Value) -> Result<Operation, ProviderError>
    where
        T: Kind<Self>,
        Self: Natives<T::Native, Endpoint = Endpoint>,
    {
        let path = || T::ENDPOINT.at(id).into_iter().chain(["actions"]);
        match self.client.write::<Action>(Method::POST, path(), &omit_nulls(body)).await {
            Err(refused) if refused.status() == Some(StatusCode::UNPROCESSABLE_ENTITY) => {
                let actions = self.client.get::<Vec<Action>>(path(), &[]).await.unwrap_or_default();
                let running = actions.into_iter().find(|action| action.status == Some(ActionStatus::InProgress));
                Err(running.map_or(refused, |Action { kind, .. }| {
                    PROVIDER.refuse(format_args!("{} {id}, on which the action {kind} runs", T::KIND), Refusal::State("DigitalOcean changes it once that action ends"))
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

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.client.team().await }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> {
        let id = PROVIDER.decode::<NonZero<u64>>(receipt)?;
        let Some(action) = self.client.find::<Action>(["actions", &id.to_string()]).await? else { return Ok(Progress::Expired) };
        match action.status {
            Some(ActionStatus::InProgress) => Ok(Progress::Pending { after: None }),
            Some(ActionStatus::Completed) => Ok(Progress::Finished),
            Some(ActionStatus::Errored) => Ok(Progress::Failed { reason: format!("action {id} ended with an error") }),
            Some(ActionStatus::Other(status)) => Ok(Progress::unrecognized(PROVIDER, format_args!("action {id}"), status)),
            None => Err(ProviderError::incomplete(PROVIDER, format_args!("action {id}"))),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Endpoint {
    pub collection: fn(&str) -> &'static str,
    pub listings: &'static [(&'static str, &'static [(&'static str, &'static str)])],
    pub tagged_as: Option<&'static str>,
}

impl Endpoint {
    pub fn at(self, id: &str) -> [&str; 2] { [(self.collection)(id), id] }
}

pub const DROPLETS: Endpoint = Endpoint { collection: |_| "droplets", listings: &[("droplets", &[]), ("droplets", &[("type", "gpus")])], tagged_as: Some("droplet") };

#[async_trait]
impl<N: DeserializeOwned + Clone + Send + Sync + 'static> Natives<N> for Team {
    type Endpoint = Endpoint;

    fn rows(&self, endpoint: Endpoint, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<N, ProviderError>> {
        stream::iter(endpoint.listings).flat_map(|(collection, query)| self.client.rows([*collection], query.iter().copied())).boxed()
    }

    async fn fetch(&self, endpoint: Endpoint, id: &str) -> Result<Option<N>, ProviderError> { self.client.find(endpoint.at(id)).await }

    async fn tag<T: Sync>(&self, endpoint: Endpoint, found: &Observation<T>, owner: Uuid) -> Result<Operation, ProviderError> {
        #[derive(Deserialize)]
        struct Tagged {
            tags: Option<Vec<String>>,
        }
        let (id, mark) = (found.identity.id.as_str(), owner_tag(owner));
        let kind = endpoint.tagged_as.ok_or_else(|| PROVIDER.unmarkable(id))?;
        let Tagged { tags } = self.client.find(endpoint.at(id)).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let former = tags.iter().flatten().filter(|held| **held != mark && held.split_once(':').is_some_and(|(key, _)| key == Owner::KEY));
        Mutations::new().then([self.client.tag(&mark, kind, [id])]).then(former.map(|former| self.client.untag(former, kind, [id]))).await
    }

    async fn erase<T: Sync>(&self, endpoint: Endpoint, found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { self.client.delete(endpoint.at(&found.identity.id)).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn resources<'id>(kind: &str, ids: impl IntoIterator<Item = &'id str>) -> Vec<Value> { ids.into_iter().map(|id| json!({ "resource_id": id, "resource_type": kind })).collect() }

pub fn network_tag(network: &str) -> String { format!("vpc:{network}") }

pub fn owner_tag(owner: Uuid) -> String { format!("{}:{owner}", Owner::KEY) }

pub fn marks<'tag>(tags: impl IntoIterator<Item = &'tag String>) -> impl Iterator<Item = (&'tag str, &'tag str)> { tags.into_iter().filter_map(|tag| tag.split_once(':')) }

pub fn marked<'tag>(tags: impl IntoIterator<Item = &'tag String>) -> Option<Owner> { Owner::among(marks(tags)) }
