use core::future::ready;
use core::num::NonZero;

use async_trait::async_trait;
use derive_more::{Deref, From};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::{Method, StatusCode};
use serde::de::{DeserializeOwned, Error};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::http::{self, stated};
use crate::provider::{Operation, Progress, Provider, Replay, Submission};
use crate::resource::{Discovery, Location, Lookup, Observation, Owner};
use crate::supplier::{Resource, Scope, Supplier};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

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
        Item: DeserializeOwned + Send + 'static,
    {
        let query = query.into_iter().chain([("per_page", "200")]).collect::<Vec<_>>();
        let first = self.request(Method::GET, path).and_then(|request| request.query(&query).build().map_err(ProviderError::sdk(PROVIDER, "build the request")));
        stream::iter([first])
            .map_ok(|first| self.follow(first.url().clone(), |page: &mut Answer<Vec<Item>>| page.links.pages.take()?.next))
            .try_flatten()
            .map_ok(|page| stream::iter(page.item.into_iter().map(Ok)))
            .try_flatten()
            .boxed()
    }

    pub async fn list<'path, 'query, Item>(&self, path: impl IntoIterator<Item = &'path str>, query: impl IntoIterator<Item = (&'query str, &'query str)>) -> Result<Vec<Item>, ProviderError>
    where Item: DeserializeOwned + Send + 'static {
        self.rows(path, query).try_collect().await
    }

    pub async fn account(&self) -> Result<Account, ProviderError> { self.get::<Answer<_>>(["account"], &[]).await.map(|answer| answer.item) }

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

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let id = operation.receipt::<NonZero<u64>>(PROVIDER)?;
        match self.find::<Answer<Action>>(["actions", &id.to_string()]).await?.map(|found| found.item) {
            None => Ok(Progress::Expired),
            Some(action) if action.id != id => Err(ProviderError::sdk(PROVIDER, "read the action")(format!("requested action {id}, received {}", action.id))),
            Some(action) => match action.status.as_deref() {
                Some("in-progress") => Ok(Progress::Pending { after: None }),
                Some("completed") => Ok(Progress::Finished),
                status => Ok(Progress::Failed { reason: format!("action {id} is {}", status.unwrap_or("without a status")) }),
            },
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

    pub fn region(&self) -> Result<&str, ProviderError> { self.location.region.as_deref().ok_or_else(|| PROVIDER.refuse("a DigitalOcean resource", "creating it needs a region")) }

    pub async fn post<T: Collection>(&self, path: &[&str], body: Value) -> Result<Submission, ProviderError> {
        let Answer { links, item } = self.client.write(Method::POST, path.iter().copied(), &stated(body)).await?;
        let made = T::observe(self, "", item).and_then(|made| made.ok_or_else(|| ProviderError::incomplete(PROVIDER, "the created resource"))).map_err(ProviderError::unconfirmed)?;
        Ok(Submission::new(made.identity.id, links.actions.into_iter().next().map(Operation::from)))
    }

    pub async fn act<T: Collection>(&self, id: &str, body: Value) -> Result<Operation, ProviderError> {
        let path = T::path(id)?.into_iter().chain(["actions"]);
        self.client.write::<Answer<Action>>(Method::POST, path, &stated(body)).await.map(|started| started.item.into())
    }
}

#[async_trait]
impl Scope for Team {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.client.account().await.map(|account| account.team().map(str::to_owned)) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

#[async_trait]
pub trait Collection: Resource {
    const LISTINGS: &'static [(&'static str, &'static [(&'static str, &'static str)])];
    const TAGGED: Option<&'static str> = None;
    const REPLAY: Replay = Replay::Mark;

    fn path(id: &str) -> Result<Vec<&str>, ProviderError> { Ok(Self::LISTINGS.iter().take(1).map(|(collection, _)| *collection).chain([id]).collect()) }

    fn rows(team: &Team) -> BoxStream<'_, Result<(String, Value), ProviderError>> {
        let listed = Self::LISTINGS.iter().map(|(collection, query)| team.client.rows([*collection], query.iter().copied()));
        stream::iter(listed).flatten().map_ok(|native| (String::new(), native)).boxed()
    }

    fn observe(team: &Team, parent: &str, native: Value) -> Result<Option<Observation<Self>>, ProviderError>;

    async fn create(team: &Team, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError>;

    async fn apply(_: &Team, found: &Observation<Self>, _: &Self::Change<'_>) -> Result<Option<Operation>, ProviderError> {
        Err(PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("DigitalOcean has no change for it")))
    }
}

#[async_trait]
impl<T: Collection> Supplier<T> for Team {
    fn list(&self) -> Discovery<'_, T> { T::rows(self).try_filter_map(|(parent, native)| ready(T::observe(self, &parent, native))).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        let Lookup::Id(id) = lookup else { return lookup.select(PROVIDER, self.list()).await };
        let Some(answer) = self.client.find::<Answer<Value>>(T::path(id)?).await? else { return Ok(None) };
        let parent = id.split_once('/').map_or("", |(parent, _)| parent);
        T::observe(self, parent, answer.item)?.map(Some).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("it is of another kind")))
    }

    fn replay(&self) -> Replay { T::REPLAY }

    async fn create(&self, request: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { T::create(self, request, owner).await }

    fn marks(&self) -> bool { T::TAGGED.is_some() }

    async fn mark(&self, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let kind = T::TAGGED.ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::Unsupported("DigitalOcean records no owner on it")))?;
        self.client.tag(&owner_tag(owner), kind, [found.identity.id.as_str()]).await.map(|()| None)
    }

    async fn apply(&self, found: &Observation<T>, change: &T::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { T::apply(self, found, change).await }

    async fn delete(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(T::path(&found.identity.id)?).await.map(|()| None) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn network_tag(network: &str) -> String { format!("vpc:{network}") }

#[must_use]
pub fn owner_tag(owner: Uuid) -> String { format!("{}:{owner}", Owner::KEY) }

pub fn marked<'tag>(tags: impl IntoIterator<Item = &'tag String>) -> Option<Owner> { Owner::among(tags.into_iter().filter_map(|tag| tag.split_once(':'))) }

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
