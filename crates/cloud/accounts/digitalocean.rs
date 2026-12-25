use core::num::NonZero;
use std::sync::Arc;

use async_trait::async_trait;
use derive_more::Deref;
use futures::future::OptionFuture;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::{Method, StatusCode};
use serde::de::{DeserializeOwned, Error};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::http::{self, stated};
use crate::kind::{Kind, Natives};
use crate::provider::{Operation, Progress, Provider, Submission};
use crate::resource::{Location, Lookup, Observation, Owner};
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Debug, Clone, Deref)]
pub struct Client {
    #[deref]
    api: http::Client,
    team: Arc<OnceCell<Option<String>>>,
}

impl From<http::Client> for Client {
    fn from(api: http::Client) -> Self { Self { api, team: Arc::default() } }
}

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://api.digitalocean.com/v2/")?.authorized("Bearer", token).map(Self::from) }

    pub fn rows<'client, 'path, 'query, Item>(
        &'client self,
        path: impl IntoIterator<Item = &'path str>,
        query: impl IntoIterator<Item = (&'query str, &'query str)>,
    ) -> BoxStream<'client, Result<Item, ProviderError>>
    where
        Item: DeserializeOwned + Send + 'static,
    {
        let first = self.url(path).map(|mut url| {
            url.query_pairs_mut().extend_pairs(query).append_pair("per_page", "200");
            url
        });
        stream::iter([first])
            .map_ok(|first| self.follow(first, |page: &mut Answer<Option<Vec<Item>>>| page.links.pages.take()?.next))
            .try_flatten()
            .map_ok(|page| stream::iter(page.item.into_iter().flatten().map(Ok)))
            .try_flatten()
            .boxed()
    }

    pub async fn list<'path, 'query, Item>(&self, path: impl IntoIterator<Item = &'path str>, query: impl IntoIterator<Item = (&'query str, &'query str)>) -> Result<Vec<Item>, ProviderError>
    where Item: DeserializeOwned + Send + 'static {
        self.rows(path, query).try_collect().await
    }

    pub async fn account(&self) -> Result<Account, ProviderError> { self.get::<Answer<_>>(["account"], &[]).await.map(|answer| answer.item) }

    pub async fn team(&self) -> Result<Option<String>, ProviderError> { self.team.get_or_try_init(async || self.account().await.map(|account| account.team().map(str::to_owned))).await.cloned() }

    pub async fn tag<'id>(&self, tag: &str, kind: &str, ids: impl IntoIterator<Item = &'id str>) -> Result<(), ProviderError> {
        match self.submit(Method::POST, ["tags"], Some(&json!({ "name": tag }))).await {
            Err(error) if error.status() == Some(StatusCode::CONFLICT) => Ok(()),
            answered => answered,
        }?;
        match ids.into_iter().map(|id| json!({ "resource_id": id, "resource_type": kind })).collect::<Vec<_>>().as_slice() {
            [] => Ok(()),
            resources => self.submit(Method::POST, ["tags", tag, "resources"], Some(&json!({ "resources": resources }))).await,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Account {
    pub status: String,
    team: Option<TeamAnswer>,
}

impl Account {
    #[must_use]
    pub fn team(&self) -> Option<&str> { self.team.as_ref()?.uuid.as_deref().filter(|id| !id.is_empty()) }
}

#[derive(Debug, Clone, Deserialize)]
struct TeamAnswer {
    uuid: Option<String>,
}

// --- [ANSWERS]

#[derive(Debug, Deserialize)]
pub struct Answer<T> {
    #[serde(default)]
    links: Links,
    #[serde(flatten, deserialize_with = "sole", bound(deserialize = "T: DeserializeOwned"))]
    pub item: T,
}

#[derive(Debug, Default, Deserialize)]
struct Links {
    pages: Option<Pages>,
    #[serde(default)]
    actions: Vec<Action>,
}

#[derive(Debug, Deserialize)]
struct Pages {
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Action {
    id: NonZero<u64>,
    status: Option<String>,
}

impl From<Action> for Operation {
    fn from(action: Action) -> Self { Self::new(PROVIDER, action.id.get().into()) }
}

// --- [TEAMS]

#[derive(Debug, Clone)]
pub struct Team {
    pub client: Client,
    pub location: Location,
}

impl Team {
    #[must_use]
    pub const fn new(client: Client, region: Option<String>) -> Self { Self { client, location: Location { region, zone: None } } }

    pub async fn post(&self, path: &[&str], body: Value) -> Result<Submission, ProviderError> {
        let Answer { links, item } = self.client.write::<Answer<Map<_, _>>>(Method::POST, path.iter().copied(), &stated(body)).await?;
        let id = ["id", "ip", "name"].into_iter().find_map(|field| match item.get(field)? {
            Value::String(id) => Some(id.clone()),
            Value::Number(id) => Some(id.to_string()),
            _ => None,
        });
        Ok(Submission { id, operation: links.actions.into_iter().next().map(Operation::from) })
    }

    pub async fn act<T: Kind<Self, Native = Value>>(&self, id: &str, body: Value) -> Result<Operation, ProviderError> {
        self.client.write::<Answer<Action>>(Method::POST, T::ENDPOINT.at(id).into_iter().chain(["actions"]), &stated(body)).await.map(|started| started.item.into())
    }
}

#[async_trait]
impl Scope for Team {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.client.team().await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let id = operation.receipt::<NonZero<u64>>(PROVIDER)?;
        let Some(found) = self.client.find::<Answer<Action>>(["actions", &id.to_string()]).await? else { return Ok(Progress::Expired) };
        (found.item.id == id).ok_or_else(|| ProviderError::sdk(PROVIDER, "read the action")(format!("requested action {id}, received {}", found.item.id)))?;
        match found.item.status.as_deref() {
            Some("in-progress") => Ok(Progress::Pending { after: None }),
            Some("completed") => Ok(Progress::Finished),
            Some("errored") => Ok(Progress::Failed { reason: format!("action {id} ended with an error") }),
            status => Err(ProviderError::sdk(PROVIDER, "read the action")(format!("the status of {id} is {status:?}"))),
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
    #[must_use]
    pub fn at(self, id: &str) -> [&str; 2] { [(self.collection)(id), id] }
}

#[async_trait]
impl Natives<Value> for Team {
    type Endpoint = Endpoint;

    fn rows(&self, endpoint: Endpoint, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Value, ProviderError>> {
        let listed = endpoint.listings.iter().map(|(collection, query)| self.client.rows([*collection], query.iter().copied()));
        stream::iter(listed).flatten().boxed()
    }

    async fn fetch(&self, endpoint: Endpoint, id: &str) -> Result<Option<Value>, ProviderError> { Ok(self.client.find::<Answer<Value>>(endpoint.at(id)).await?.map(|answer| answer.item)) }

    async fn tag<T: Sync>(&self, endpoint: Endpoint, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = found.identity.id.as_str();
        let kind = endpoint.tagged_as.ok_or_else(|| PROVIDER.unmarkable(id))?;
        self.client.tag(&owner_tag(owner), kind, [id]).await?;
        let former = found.owning_request().filter(|former| *former != owner).map(owner_tag);
        OptionFuture::from(former.as_deref().map(|former| self.client.delete(["tags", former]))).await.transpose().map(|_| None).map_err(ProviderError::unconfirmed)
    }

    async fn erase<T: Sync>(&self, endpoint: Endpoint, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.delete(endpoint.at(&found.identity.id)).await.map(|()| None)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn network_tag(network: &str) -> String { format!("vpc:{network}") }

#[must_use]
pub fn owner_tag(owner: Uuid) -> String { format!("{}:{owner}", Owner::KEY) }

pub fn marked<'tag>(tags: impl IntoIterator<Item = &'tag String>) -> Option<Owner> {
    let marks = tags.into_iter().filter_map(|tag| Owner::among(tag.split_once(':')));
    marks.min_by_key(Owner::is_nobody)
}

fn sole<'wire, D, T>(answer: D) -> Result<T, D::Error>
where
    D: Deserializer<'wire>,
    T: DeserializeOwned,
{
    let fields = Map::<String, Value>::deserialize(answer)?;
    let is_listing = fields.values().any(Value::is_array);
    let stated = fields.into_iter().filter(|(name, field)| name != "meta" && field.is_array() == is_listing).exactly_one();
    let (name, field) = stated.map_err(|rest| Error::custom(format_args!("it holds {} values", rest.count())))?;
    serde_path_to_error::deserialize(field).map_err(|error| Error::custom(format_args!("{name}.{error}")))
}
