use core::num::NonZero;

use async_trait::async_trait;
use derive_more::{Deref, From};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::errors::ProviderError;
use crate::http;
use crate::provider::{Operation, Progress, Provider};
use crate::resource::{Location, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deref, From)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://api.digitalocean.com/v2/")?.authorized("Bearer", token).map(Self) }

    pub fn rows<'client, 'path, 'query, Item>(
        &'client self,
        path: impl IntoIterator<Item = &'path str>,
        query: impl IntoIterator<Item = (&'query str, &'query str)>,
    ) -> BoxStream<'client, Result<Item, ProviderError>>
    where
        Item: DeserializeOwned + Send + 'client,
    {
        let query = query.into_iter().chain([("per_page", "200")]).collect::<Vec<_>>();
        let first = self.request(Method::GET, path).and_then(|request| request.query(&query).build().map_err(ProviderError::sdk(PROVIDER, "build the request")));
        stream::iter([first])
            .map_ok(|first| self.follow(first.url().clone(), |page: &mut Listing| page.links.take()?.pages?.next))
            .try_flatten()
            .map(|page| {
                let undecoded = ProviderError::sdk(PROVIDER, "decode a listing");
                let listed = page?.fields.into_iter().filter(|(_, field)| field.is_array()).exactly_one().map_err(|fields| undecoded(format!("a page holds {} arrays", fields.count())))?;
                let rows = serde_path_to_error::deserialize::<_, Vec<Item>>(listed.1).map_err(ProviderError::sdk(PROVIDER, "decode a listing"))?;
                Ok(stream::iter(rows.into_iter().map(Ok)))
            })
            .try_flatten()
            .boxed()
    }

    pub async fn list<'path, 'query, Item>(&self, path: impl IntoIterator<Item = &'path str>, query: impl IntoIterator<Item = (&'query str, &'query str)>) -> Result<Vec<Item>, ProviderError>
    where Item: DeserializeOwned + Send {
        self.rows(path, query).try_collect().await
    }

    pub async fn account(&self) -> Result<Account, ProviderError> {
        #[derive(Deserialize)]
        struct Answer {
            account: Account,
        }
        self.get::<Answer>(["account"], &[]).await.map(|answer| answer.account)
    }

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

    pub async fn act<'path>(&self, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<Operation, ProviderError> {
        self.write::<ActionAnswer>(Method::POST, path, body).await.map(|started| started.action.id.into())
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let id = operation.receipt::<NonZero<u64>>(PROVIDER)?;
        match self.find::<ActionAnswer>(["actions", &id.to_string()]).await?.map(|found| found.action) {
            None => Ok(Progress::Expired),
            Some(action) if action.id != id => Err(ProviderError::sdk(PROVIDER, "read the action")(format!("requested action {id}, received {}", action.id))),
            Some(action) => match action.status.as_str() {
                "in-progress" => Ok(Progress::Pending { after: None }),
                "completed" => Ok(Progress::Finished),
                status => Ok(Progress::Failed { reason: format!("action {id} is {status}") }),
            },
        }
    }
}

impl From<NonZero<u64>> for Operation {
    fn from(action: NonZero<u64>) -> Self { Self::new(PROVIDER, action.get().into()) }
}

#[derive(Debug, Clone)]
pub struct Team {
    pub client: Client,
    pub location: Location,
}

impl Team {
    #[must_use]
    pub const fn new(client: Client, region: Option<String>) -> Self { Self { client, location: Location { region, zone: None } } }

    pub fn region(&self) -> Result<&str, ProviderError> { self.location.region.as_deref().ok_or_else(|| PROVIDER.refuse("a DigitalOcean resource", "creating it needs a region")) }
}

#[async_trait]
impl Scope for Team {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.client.account().await.map(|account| account.team().map(str::to_owned)) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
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

#[derive(Deserialize)]
struct Listing {
    links: Option<Links>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

#[derive(Deserialize)]
struct Links {
    pages: Option<Pages>,
}

#[derive(Deserialize)]
struct Pages {
    next: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct TeamAnswer {
    uuid: Option<String>,
}

#[derive(Deserialize)]
struct ActionAnswer {
    action: Action,
}

#[derive(Deserialize)]
struct Action {
    id: NonZero<u64>,
    status: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn network_tag(network: &str) -> String { format!("vpc:{network}") }
