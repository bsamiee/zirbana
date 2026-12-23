use core::num::NonZero;

use derive_more::{Deref, From};
use futures::{TryStreamExt, stream};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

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
        T: DeserializeOwned + 'static,
    {
        let query = query.into_iter().chain([("per_page", "200")]).collect::<Vec<_>>();
        let first = self.request(Method::GET, path)?.query(&query).build().map_err(ProviderError::sdk(PROVIDER, "build the request"))?;
        self.follow(first.url().clone(), |page: &mut Page<T>| page.links.as_mut()?.pages.as_mut()?.next.take())
            .map_ok(|page| stream::iter(items(page.data).into_iter().map(Ok)))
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

    pub async fn act<'path>(&self, path: impl IntoIterator<Item = &'path str>, body: &impl Serialize) -> Result<Operation, ProviderError> {
        self.write::<ActionAnswer>(Method::POST, path, body).await.map(|started| started.action.id.into())
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let id = operation.receipt::<NonZero<u64>>(PROVIDER)?;
        let failed = ProviderError::sdk(PROVIDER, "complete the action");
        match self.find::<ActionAnswer>(["actions", &id.to_string()]).await?.map(|started| started.action.status) {
            None => Ok(Progress::Expired),
            Some(status) => match status.as_str() {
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

#[derive(Deserialize)]
struct Page<T> {
    #[serde(flatten)]
    data: T,
    links: Option<Links>,
}

#[derive(Deserialize)]
struct Links {
    pages: Option<Next>,
}

#[derive(Deserialize)]
struct Next {
    next: Option<String>,
}
