use core::num::NonZero;

use derive_more::{Deref, From};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::errors::ProviderError;
use crate::http;
use crate::provider::{Operation, Progress, Provider};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deref, From)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(token: &str) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://api.digitalocean.com/v2/")?.authorized("Bearer", token).map(Self) }

    pub async fn list<'path, 'query, T, Item>(
        &self,
        path: impl IntoIterator<Item = &'path str>,
        query: impl IntoIterator<Item = (&'query str, &'query str)>,
        items: impl Fn(T) -> Vec<Item>,
    ) -> Result<Vec<Item>, ProviderError>
    where
        T: DeserializeOwned,
    {
        let query = query.into_iter().chain([("per_page", "200")]).collect::<Vec<_>>();
        let first = self.request(Method::GET, path)?.query(&query).build().map_err(ProviderError::sdk(PROVIDER, "build the request"))?;
        self.follow(first.url().clone(), |page: &mut Listing| page.links.take()?.pages?.next)
            .map(|page| serde_path_to_error::deserialize(Value::Object(page?.rows)).map_err(ProviderError::sdk(PROVIDER, "decode a listing")))
            .map_ok(|page| stream::iter(items(page).into_iter().map(Ok)))
            .try_flatten()
            .try_collect()
            .await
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
        let failed = ProviderError::sdk(PROVIDER, "complete the action");
        match self.find::<ActionAnswer>(["actions", &id.to_string()]).await?.map(|found| found.action) {
            None => Ok(Progress::Expired),
            Some(action) if action.id != id => Err(failed(format!("requested action {id}, received {}", action.id))),
            Some(action) => match action.status.as_str() {
                "in-progress" => Ok(Progress::Pending),
                "completed" => Ok(Progress::Finished),
                status => Err(failed(format!("action {id} is {status}"))),
            },
        }
    }
}

impl From<NonZero<u64>> for Operation {
    fn from(action: NonZero<u64>) -> Self { Self::new(PROVIDER, action.get().into()) }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Account {
    pub status: String,
    team: Option<Team>,
}

impl Account {
    #[must_use]
    pub fn team(&self) -> Option<&str> { self.team.as_ref()?.uuid.as_deref().filter(|id| !id.is_empty()) }
}

#[derive(Deserialize)]
struct Listing {
    links: Option<Links>,
    #[serde(flatten)]
    rows: Map<String, Value>,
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
struct Team {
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
