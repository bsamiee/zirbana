use std::path::Path;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use reqwest::header::{ETAG, HeaderValue, IF_MATCH};
use reqwest::{Certificate, Identity, Method, StatusCode, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::http::{self, path_of};
use crate::provider::{Operation, Progress, Provider, Submission};
use crate::resource::{Location, Observation};
use crate::rest::{Collection, Rest};
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Incus;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Debug, Clone)]
pub struct Client {
    api: http::Client,
    project: String,
}

impl Client {
    pub fn unix(socket: &Path, project: &str) -> Result<Self, ProviderError> {
        let http = http::builder().unix_socket(socket).build().map_err(ProviderError::Client)?;
        Self::new(http, Url::parse("http://localhost").map_err(ProviderError::sdk(PROVIDER, "address the Unix socket"))?, project)
    }

    pub fn https(endpoint: Url, identity: &[u8], authority: Option<&[u8]>, project: &str) -> Result<Self, ProviderError> {
        let identity = Identity::from_pem(identity).map_err(ProviderError::sdk(PROVIDER, "decode the client identity"))?;
        let roots = authority.map(Certificate::from_pem_bundle).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the server CA"))?;
        let http = http::builder().https_only(true).identity(identity).tls_certs_merge(roots.into_iter().flatten()).build().map_err(ProviderError::Client)?;
        Self::new(http, endpoint, project)
    }

    pub fn new(http: reqwest::Client, mut endpoint: Url, project: &str) -> Result<Self, ProviderError> {
        endpoint.set_path("/1.0");
        endpoint.set_fragment(None);
        endpoint.query_pairs_mut().clear().append_pair("project", project);
        Ok(Self { api: http::Client::new(PROVIDER, http, endpoint)?, project: project.to_owned() })
    }

    #[must_use]
    pub const fn project(&self) -> &str { self.project.as_str() }

    pub async fn read<T>(&self, path: &[&str], query: &[(&str, &str)]) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        self.api.get::<Envelope<T>>(path.iter().copied(), query).await.map(|answer| answer.metadata)
    }

    pub fn rows<'client>(&'client self, path: Vec<&'client str>) -> BoxStream<'client, Result<(String, Value), ProviderError>> {
        let listed = async move { self.read::<Vec<Value>>(&path, &[("recursion", "2")]).await };
        listed.into_stream().map_ok(|rows| stream::iter(rows.into_iter().map(named))).try_flatten().boxed()
    }

    pub async fn find<T>(&self, path: &[&str], query: &[(&str, &str)]) -> Result<Option<T>, ProviderError>
    where T: DeserializeOwned {
        Ok(self.versioned(path, query).await?.map(|(found, _)| found))
    }

    pub async fn versioned<T>(&self, path: &[&str], query: &[(&str, &str)]) -> Result<Option<(T, Option<HeaderValue>)>, ProviderError>
    where T: DeserializeOwned {
        let response = self.api.send(self.api.request(Method::GET, path.iter().copied())?.query(query)).await?;
        let is_absent = || matches!(http::parse::<Failure>(&response.body), Ok(Failure { kind, error_code: 404, error }) if kind == "error" && !error.is_empty());
        if response.status == StatusCode::NOT_FOUND && is_absent() {
            return Ok(None);
        }
        let etag = response.headers.get(ETAG).cloned();
        response.decode::<Envelope<T>>().map(|answer| Some((answer.metadata, etag)))
    }

    pub async fn submit(&self, method: Method, path: &[&str], etag: Option<HeaderValue>, body: Option<Value>) -> Result<Option<Operation>, ProviderError> {
        let request = self.api.request(method, path.iter().copied())?.headers(etag.map(|etag| (IF_MATCH, etag)).into_iter().collect());
        let request = match body {
            Some(body) => request.json(&body),
            None => request,
        };
        let started = self.api.send(request).await.and_then(|response| match response.status {
            StatusCode::OK => Ok(None),
            _ => response.decode::<Envelope<Background>>().map(|answer| Some(Operation::new(PROVIDER, answer.metadata.id.to_string().into()))),
        });
        started.map_err(ProviderError::mutation)
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let id = operation.receipt::<Uuid>(PROVIDER)?;
        match self.find::<Background>(&["operations", &id.to_string()], &[]).await? {
            None => Ok(Progress::Expired),
            Some(found) if found.id != id => Err(ProviderError::sdk(PROVIDER, "identify the operation")(format!("requested {id}, received {}", found.id))),
            Some(Background { status_code: 100..=111 | 113..=199, .. }) => Ok(Progress::Pending { after: None }),
            Some(Background { status_code: 200, .. }) => Ok(Progress::Finished),
            Some(Background { status_code, err, .. }) => Ok(Progress::Failed { reason: format!("{id} returned {status_code}: {err}") }),
        }
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    metadata: T,
}

#[derive(Deserialize)]
struct Failure {
    #[serde(rename = "type")]
    kind: String,
    error_code: u16,
    error: String,
}

#[derive(Deserialize)]
struct Background {
    id: Uuid,
    status_code: u16,
    err: String,
}

#[derive(Deserialize)]
struct Named {
    #[serde(alias = "fingerprint")]
    name: String,
    snapshots: Option<Vec<Value>>,
}

// --- [PROJECTS]

#[derive(Debug, Clone)]
pub struct Project {
    pub client: Client,
    pub pool: Option<String>,
    pub location: Location,
}

impl Project {
    #[must_use]
    pub const fn new(client: Client, pool: Option<String>) -> Self { Self { client, pool, location: Location { region: None, zone: None } } }

    pub fn path<T: Collection<Self>>(id: &str) -> Result<Vec<&str>, ProviderError> { path_of(PROVIDER, T::ENDPOINT.names, id) }

    pub async fn unchanged<T: Collection<Self>, Native>(&self, found: &Observation<T>, immutable: impl FnOnce(&Native) -> Option<String>) -> Result<(Native, HeaderValue), ProviderError>
    where Native: DeserializeOwned {
        let id = &found.identity.id;
        let (native, etag) = self.client.versioned::<Native>(&Self::path::<T>(id)?, &[]).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        (immutable(&native).as_ref() == Some(&found.identity.immutable)).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))?;
        Ok((native, etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?))
    }

    pub async fn post<T: Collection<Self>>(&self, id: String, body: Value) -> Result<Submission, ProviderError> {
        let path = Self::path::<T>(&id)?;
        let collection = path.split_last().map_or(&[][..], |(_, collection)| collection);
        let operation = self.client.submit(Method::POST, collection, None, Some(body)).await?;
        Ok(Submission::new(id, operation))
    }
}

#[async_trait]
impl Scope for Project {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.client.project().to_owned())) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

#[derive(Debug, Clone, Copy)]
pub struct Endpoint {
    pub names: &'static [&'static str],
    pub query: &'static [(&'static str, &'static str)],
}

#[async_trait]
impl Rest for Project {
    type Endpoint = Endpoint;
    type Native = Value;

    fn rows(&self, endpoint: Endpoint) -> BoxStream<'_, Result<(String, Value), ProviderError>> { self.client.rows(endpoint.names.to_vec()) }

    async fn fetch(&self, endpoint: Endpoint, id: &str) -> Result<Option<Value>, ProviderError> { self.client.find(&path_of(PROVIDER, endpoint.names, id)?, endpoint.query).await }

    async fn erase(&self, endpoint: Endpoint, id: &str, _: Option<&str>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.submit(Method::DELETE, &path_of(PROVIDER, endpoint.names, id)?, None, None).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn named(row: Value) -> Result<(String, Value), ProviderError> { PROVIDER.decode::<Named>(&row).map(|held| (held.name, row)) }

pub fn snapshots(holders: BoxStream<'_, Result<(String, Value), ProviderError>>) -> BoxStream<'_, Result<(String, Value), ProviderError>> {
    let taken = holders.map(|holder| {
        let (id, native) = holder?;
        let held = PROVIDER.decode::<Named>(native)?.snapshots.unwrap_or_default().into_iter();
        Ok(stream::iter(held.map(move |snapshot| named(snapshot).map(|(name, row)| (format!("{id}/{}", name.rsplit('/').next().unwrap_or_default()), row)))))
    });
    taken.try_flatten().boxed()
}
