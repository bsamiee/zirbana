use core::iter;
use std::{collections::BTreeMap, path::Path};

use async_trait::async_trait;
use futures::future::{OptionFuture, join};
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use jiff::{SignedDuration, Timestamp, fmt::rfc2822::DateTimeParser};
use reqwest::header::{DATE, ETAG, HeaderValue, IF_MATCH};
use reqwest::{Certificate, Identity, Method, RequestBuilder, StatusCode, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::http;
use crate::natives::{Kind, Natives};
use crate::operations::{Operation, OperationReceipt, Progress};
use crate::orders::Submission;
use crate::provider::Provider;
use crate::resource::{Location, Lookup, NativeScope, Observation};
use crate::supplier::{Scope, Supplier};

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
        let mut client = Self::new(http, Url::parse("http://localhost").map_err(ProviderError::sdk(PROVIDER, "address the Unix socket"))?, project)?;
        client.api.host = socket.display().to_string();
        Ok(client)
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

    pub fn rows<'client>(&'client self, path: Vec<&'client str>, filter: Option<String>) -> BoxStream<'client, Result<Row, ProviderError>> {
        let listed = async move {
            let query = iter::chain([("recursion", "2")], filter.as_deref().map(|filter| ("filter", filter))).collect::<Vec<_>>();
            self.read::<Vec<Value>>(&path, &query).await
        };
        listed.into_stream().map_ok(|rows| stream::iter(rows.into_iter().map(named))).try_flatten().boxed()
    }

    pub async fn find<T>(&self, path: &[&str], query: &[(&str, &str)]) -> Result<Option<T>, ProviderError>
    where T: DeserializeOwned {
        Ok(self.versioned(path, query).await?.map(|(found, _)| found))
    }

    pub async fn versioned<T>(&self, path: &[&str], query: &[(&str, &str)]) -> Result<Option<(T, Option<HeaderValue>)>, ProviderError>
    where T: DeserializeOwned {
        let response = self.api.send(self.api.request(Method::GET, path.iter().copied())?.query(query)).await?;
        if response.status == StatusCode::NOT_FOUND && http::parse::<Failure>(&response.body).is_ok_and(|failure| failure.error_code == 404) {
            return Ok(None);
        }
        let etag = response.headers.get(ETAG).cloned();
        response.decode::<Envelope<T>>().map(|answer| Some((answer.metadata, etag)))
    }

    pub async fn unfinished(&self) -> Result<Vec<Task>, ProviderError> {
        let by_status = self.read::<BTreeMap<String, Vec<Task>>>(&["operations"], &[("recursion", "1")]).await?;
        Ok(by_status.into_values().flatten().filter(|task| task.class == Class::Task && !task.status.is_final()).collect())
    }

    pub async fn members(&self) -> Result<Vec<Member>, ProviderError> { self.read(&["cluster", "members"], &[("recursion", "1")]).await }

    pub async fn member(&self, name: &str) -> Result<Option<Member>, ProviderError> { self.find(&["cluster", "members", name], &[]).await }

    pub async fn booted_at(&self, member: &str) -> Result<Option<Timestamp>, ProviderError> {
        let response = self.api.send(self.api.request(Method::GET, ["cluster", "members", member, "state"])?).await?;
        let answered_at = response.headers.get(DATE).and_then(|date| DateTimeParser::new().parse_timestamp(date.to_str().ok()?).ok());
        let Envelope { metadata: MemberState { sysinfo } } = response.decode()?;
        Ok(answered_at.and_then(|at| at.checked_sub(SignedDuration::from_secs(sysinfo.uptime)).ok()))
    }

    pub async fn submit(&self, method: Method, path: &[&str], etag: Option<HeaderValue>, body: Option<Value>) -> Result<Option<Operation>, ProviderError> {
        self.submit_to(None, method, path, etag, body).await
    }

    async fn submit_to(&self, member: Option<&str>, method: Method, path: &[&str], etag: Option<HeaderValue>, body: Option<Value>) -> Result<Option<Operation>, ProviderError> {
        let request = self.api.request(method, path.iter().copied())?.query(&[("target", member)]).headers(etag.map(|etag| (IF_MATCH, etag)).into_iter().collect());
        let started = self.api.send(body.iter().fold(request, RequestBuilder::json)).await.and_then(|response| match response.status {
            StatusCode::ACCEPTED => response.decode::<Envelope<Background>>().map(|answer| Some(Operation::new(PROVIDER, answer.metadata.id.into()))),
            _ => response.accepted().map(|_| None),
        });
        started.map_err(ProviderError::mutation)
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    metadata: T,
}

#[derive(Deserialize)]
struct Failure {
    error_code: u16,
}

#[derive(Deserialize)]
struct Background {
    id: String,
    #[serde(rename = "status_code")]
    status: Status,
    err: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Task {
    pub id: String,
    pub created_at: Timestamp,
    pub resources: Option<BTreeMap<String, Vec<String>>>,
    class: Class,
    #[serde(rename = "status_code")]
    status: Status,
}

impl Task {
    fn concerns(&self, project: &str, path: &str) -> bool {
        self.resources.iter().flat_map(BTreeMap::values).flatten().any(|address| match address.split_once('?') {
            None => address == path,
            Some((resource, query)) => resource == path && query.split('&').filter_map(|pair| pair.strip_prefix("project=")).all(|name| name == project),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Class {
    Task,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, derive_more::Display)]
#[serde(from = "u16")]
pub enum Status {
    Stopped,
    Running,
    Frozen,
    Error,
    Ready,
    Success,
    Failure,
    Cancelled,
    #[display("status {_0}")]
    Other(u16),
}

impl Status {
    #[must_use]
    pub const fn is_final(self) -> bool { matches!(self, Self::Success | Self::Failure | Self::Cancelled | Self::Other(200..)) }
}

impl From<u16> for Status {
    fn from(code: u16) -> Self {
        match code {
            102 => Self::Stopped,
            103 => Self::Running,
            110 => Self::Frozen,
            112 => Self::Error,
            113 => Self::Ready,
            200 => Self::Success,
            400 => Self::Failure,
            401 => Self::Cancelled,
            code => Self::Other(code),
        }
    }
}

#[derive(Deserialize)]
struct Named {
    #[serde(alias = "fingerprint")]
    name: String,
    snapshots: Option<Vec<Value>>,
}

// --- [CLUSTERS]

#[derive(Debug, Clone, Deserialize)]
pub struct Member {
    pub server_name: String,
    pub status: MemberStatus,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum MemberStatus {
    Evacuated,
    Evacuating,
    Offline,
    Online,
    Restoring,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct MemberState {
    sysinfo: SystemInformation,
}

#[derive(Deserialize)]
struct SystemInformation {
    uptime: i64,
}

// --- [PROJECTS]

pub trait Native<T>: DeserializeOwned {
    fn identified(&self, id: &str) -> Result<Observation<()>, ProviderError>;
}

#[derive(Debug, Clone)]
pub struct Project {
    pub client: Client,
    pub pool: Option<String>,
    pub member: Option<String>,
}

impl Project {
    #[must_use]
    pub const fn new(client: Client, pool: Option<String>) -> Self { Self { client, pool, member: None } }

    pub async fn current<T: Kind<Self, Native = Row>, N: Native<T>>(&self, found: &Observation<T>) -> Result<(N, HeaderValue), ProviderError> {
        let id = &found.identity.id;
        let versioned = self.client.versioned::<N>(&T::ENDPOINT.at(id)?, &[]).await?;
        let current = versioned.map(|(native, etag)| native.identified(id).map(|identified| identified.map(|()| (native, etag)))).transpose()?;
        let (native, etag) = found.confirm(PROVIDER, current)?.observed;
        Ok((native, etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?))
    }

    pub async fn post<T: Kind<Self, Native = Row>>(&self, id: String, body: Value) -> Result<Submission, ProviderError> {
        let path = T::ENDPOINT.at(&id)?;
        let collection = path.split_last().map_or(&[][..], |(_, collection)| collection);
        let operation = self.client.submit_to(self.member.as_deref(), Method::POST, collection, None, Some(body)).await?;
        Ok(Submission::new(id, operation))
    }

    pub async fn order<T: Kind<Self, Native = Row>>(&self, id: String, body: impl Future<Output = Result<Value, ProviderError>>) -> Result<Submission, ProviderError> {
        let (unfinished, body) = join(self.unfinished::<T>(&id), body).await;
        match unfinished? {
            Some(operation) => Ok(Submission::new(id, operation)),
            None => self.post::<T>(id, body?).await,
        }
    }

    pub async fn ordered<T: Kind<Self, Native = Row>>(&self, id: &str) -> Result<Option<Observation<T>>, ProviderError> {
        let current = Supplier::<T>::find(self, Lookup::Id(id)).await?;
        let unfinished = OptionFuture::from(current.is_some().then(|| self.unfinished::<T>(id))).await.transpose()?.flatten();
        Ok(current.map(|current| Observation { ready: current.ready && unfinished.is_none(), ..current }))
    }

    pub async fn unfinished<T: Kind<Self, Native = Row>>(&self, id: &str) -> Result<Option<Operation>, ProviderError> {
        let path = format!("/1.0/{}", T::ENDPOINT.at(id)?.join("/"));
        let tasks = self.client.unfinished().await?.into_iter().filter(|task| task.concerns(self.client.project(), &path));
        Ok(tasks.min_by_key(|task| task.created_at).map(|task| Operation::new(PROVIDER, task.id.into())))
    }
}

#[async_trait]
impl Scope for Project {
    fn provider(&self) -> Provider { PROVIDER }

    fn native_scope(&self, _: Option<&Location>) -> NativeScope { NativeScope { provider: PROVIDER.to_string(), location: Location::default() } }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(format!("{}/{}", self.client.api.host, self.client.project()))) }

    async fn progress(&self, receipt: &OperationReceipt) -> Result<Progress, ProviderError> {
        let id = receipt.decode::<String>(PROVIDER)?;
        match self.client.find::<Background>(&["operations", &id], &[]).await? {
            None => Ok(Progress::Expired),
            Some(found) if found.id != id => Err(ProviderError::sdk(PROVIDER, "identify the operation")(format!("requested {id}, received {}", found.id))),
            Some(Background { status: Status::Success, .. }) => Ok(Progress::Finished),
            Some(Background { status, err, .. }) if status.is_final() || status == Status::Error => Ok(Progress::Failed { reason: format!("operation {id} ended with {status}: {err}") }),
            Some(_) => Ok(Progress::Pending { after: None }),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    pub id: String,
    pub native: Value,
}

#[derive(Debug, Clone, Copy)]
pub struct Endpoint {
    pub names: &'static [&'static str],
    pub query: &'static [(&'static str, &'static str)],
}

impl Endpoint {
    pub fn at(self, id: &str) -> Result<Vec<&str>, ProviderError> {
        let names = id.split('/').collect::<Vec<_>>();
        (names.len() == self.names.len()).ok_or_else(|| PROVIDER.refuse(id, "its ID names each resource that holds it, then the resource itself"))?;
        Ok(self.names.iter().zip(names).flat_map(|(collection, name)| collection.split('/').chain([name])).collect())
    }
}

#[async_trait]
impl Natives<Row> for Project {
    type Endpoint = Endpoint;

    fn rows(&self, endpoint: Endpoint, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Row, ProviderError>> { self.client.rows(endpoint.names.to_vec(), None) }

    async fn fetch(&self, endpoint: Endpoint, id: &str) -> Result<Option<Row>, ProviderError> {
        Ok(self.client.find(&endpoint.at(id)?, endpoint.query).await?.map(|native| Row { id: id.to_owned(), native }))
    }

    async fn erase<T: Sync>(&self, endpoint: Endpoint, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.submit(Method::DELETE, &endpoint.at(&found.identity.id)?, None, None).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn named(native: Value) -> Result<Row, ProviderError> { PROVIDER.decode::<Named>(&native).map(|held| Row { id: held.name, native }) }

pub fn snapshots(holders: BoxStream<'_, Result<Row, ProviderError>>) -> BoxStream<'_, Result<Row, ProviderError>> {
    let taken = holders.map(|holder| {
        let Row { id, native } = holder?;
        let held = PROVIDER.decode::<Named>(native)?.snapshots.unwrap_or_default().into_iter();
        Ok(stream::iter(held.map(move |snapshot| named(snapshot).map(|taken| Row { id: format!("{id}/{}", taken.id.rsplit('/').next().unwrap_or_default()), ..taken }))))
    });
    taken.try_flatten().boxed()
}
