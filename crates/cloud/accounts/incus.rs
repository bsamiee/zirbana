use std::{collections::BTreeMap, path::Path};

use async_trait::async_trait;
use derive_more::Deref;
use futures::{future::join, stream::BoxStream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp, fmt::rfc2822::DateTimeParser};
use reqwest::header::{DATE, ETAG, HeaderValue, IF_MATCH};
use reqwest::{Certificate, Identity, Method, StatusCode, Url};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, value::RawValue};
use uuid::Uuid;

use crate::errors::{ProviderError, present};
use crate::http::{self, Protocol, Response};
use crate::natives::{Kind, Natives};
use crate::operations::{Operation, Progress};
use crate::orders::Submission;
use crate::provider::Provider;
use crate::resource::{Condition, Location, Lookup, NativeScope, Observation};
use crate::supplier::{Scope, Supplier};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Incus;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Debug, Clone, Deref)]
pub struct Client {
    #[deref]
    api: http::Client,
    project: String,
}

impl Client {
    pub fn unix(socket: &Path, project: &str) -> Result<Self, ProviderError> {
        let http = http::builder().unix_socket(socket).build().map_err(ProviderError::sdk(PROVIDER, "open an HTTP client"))?;
        let mut client = Self::new(http, Url::parse("http://localhost").map_err(ProviderError::sdk(PROVIDER, "address the Unix socket"))?, project)?;
        client.api.host = socket.display().to_string();
        Ok(client)
    }

    pub fn https(endpoint: Url, identity: &[u8], authority: Option<&[u8]>, project: &str) -> Result<Self, ProviderError> {
        let identity = Identity::from_pem(identity).map_err(ProviderError::sdk(PROVIDER, "decode the client identity"))?;
        let roots = authority.map(Certificate::from_pem_bundle).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the server CA"))?;
        let http = http::builder().https_only(true).identity(identity).tls_certs_merge(roots.into_iter().flatten()).build().map_err(ProviderError::sdk(PROVIDER, "open an HTTPS client"))?;
        Self::new(http, endpoint, project)
    }

    pub fn new(http: reqwest::Client, mut endpoint: Url, project: &str) -> Result<Self, ProviderError> {
        endpoint.set_path("/1.0");
        endpoint.set_fragment(None);
        endpoint.query_pairs_mut().clear().append_pair("project", project);
        Ok(Self { api: http::Client::new(PROVIDER, http, endpoint)?.with_protocol(Protocol { open, .. }), project: project.to_owned() })
    }

    pub const fn project(&self) -> &str { self.project.as_str() }

    pub fn local_path(&self, address: &str) -> Option<String> {
        let place = Url::parse("http://localhost").ok()?.join(address).ok()?;
        let project = place.query_pairs().find_map(|(key, named)| (key == "project").then_some(named));
        (project.as_deref().unwrap_or("default") == self.project).then(|| place.path().to_owned())
    }

    pub async fn unfinished(&self) -> Result<Vec<Task>, ProviderError> {
        let by_status = self.get::<BTreeMap<String, Vec<Task>>>(["operations"], &[("recursion", "1")]).await?;
        Ok(by_status.into_values().flatten().filter(|task| task.class == Class::Task && !task.status.is_final()).collect())
    }

    pub async fn members(&self) -> Result<Vec<Member>, ProviderError> { self.list(["cluster", "members"], [("recursion", "1")]).await }

    pub async fn member(&self, name: &str) -> Result<Option<Member>, ProviderError> { self.find(["cluster", "members", name]).await }

    pub async fn booted_at(&self, member: &str) -> Result<Option<Timestamp>, ProviderError> {
        let response = self.send(self.request(Method::GET, ["cluster", "members", member, "state"])?).await?;
        let answered_at = response.headers.get(DATE).and_then(|date| DateTimeParser::new().parse_timestamp(date.to_str().ok()?).ok());
        let MemberState { sysinfo } = response.decode()?;
        Ok(answered_at.and_then(|at| at.checked_sub(SignedDuration::from_secs(sysinfo.uptime)).ok()))
    }
}

fn open(answer: Response) -> Result<Response, ProviderError> {
    #[derive(Deserialize)]
    struct Envelope<'body> {
        #[serde(borrow)]
        metadata: &'body RawValue,
    }
    #[derive(Deserialize)]
    struct Failure {
        error_code: u16,
    }
    let is_foreign = answer.status == StatusCode::NOT_FOUND && !answer.decode::<Failure>().is_ok_and(|failure| failure.error_code == 404);
    (!is_foreign).ok_or_else(|| answer.call.failed("read the answer", "the server knows no such path"))?;
    let answer = answer.accepted()?;
    let Envelope { metadata } = answer.decode()?;
    let opened = Response { body: answer.body.slice_ref(metadata.get().as_bytes()), ..answer };
    let started = (opened.status == StatusCode::ACCEPTED).then(|| opened.decode::<Background>()).transpose()?;
    Ok(Response { operation: started.map_or_default(|started| Operation::new(started.id)), ..opened })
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Class {
    Task,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, derive_more::Display, strum::FromRepr)]
#[repr(u16)]
#[serde(from = "u16")]
pub enum Status {
    Stopped = 102,
    Running = 103,
    Frozen = 110,
    Error = 112,
    Ready = 113,
    Success = 200,
    Failure = 400,
    Cancelled = 401,
    #[display("status {_0}")]
    #[strum(disabled)]
    Other(u16),
}

impl Status {
    const fn is_final(self) -> bool { matches!(self, Self::Success | Self::Failure | Self::Cancelled | Self::Other(200..)) }
}

impl From<u16> for Status {
    fn from(code: u16) -> Self { Self::from_repr(code).unwrap_or(Self::Other(code)) }
}

// --- [CLUSTERS]

#[derive(Debug, Clone, Deserialize)]
pub struct Member {
    pub server_name: String,
    pub status: MemberStatus,
    pub message: String,
    pub architecture: String,
    pub config: Option<BTreeMap<String, String>>,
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

#[derive(Debug, Clone)]
pub struct Project {
    pub client: Client,
    pub pool: Option<String>,
    pub member: Option<String>,
}

impl Project {
    pub const fn new(client: Client, pool: Option<String>) -> Self { Self { client, pool, member: None } }

    pub async fn post<T>(&self, id: String, body: Value) -> Result<Submission, ProviderError>
    where
        T: Kind<Self>,
        Self: Natives<T::Native, Endpoint = Endpoint>,
    {
        let collection = T::ENDPOINT.at(&id)?.into_iter().dropping_back(1);
        let request = self.client.request(Method::POST, collection)?.query(&[("target", &self.member)]).json(&body);
        self.client.send(request).await.map(|answer| Submission::new(id, answer.operation))
    }

    pub async fn update<T>(&self, method: Method, id: &str, etag: Option<HeaderValue>, body: &Value) -> Result<Operation, ProviderError>
    where
        T: Kind<Self>,
        Self: Natives<T::Native, Endpoint = Endpoint>,
    {
        let etag = etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        let request = self.client.request(method, T::ENDPOINT.at(id)?)?.header(IF_MATCH, etag).json(body);
        self.client.send(request).await.map(|answer| answer.operation)
    }

    pub async fn order<T>(&self, id: String, body: impl Future<Output = Result<Value, ProviderError>>) -> Result<Submission, ProviderError>
    where
        T: Kind<Self>,
        Self: Natives<T::Native, Endpoint = Endpoint>,
    {
        let (unfinished, body) = join(self.unfinished::<T>(&id), body).await;
        match unfinished? {
            Some(operation) => Ok(Submission::new(id, operation)),
            None => self.post::<T>(id, body?).await,
        }
    }

    pub async fn ordered<T>(&self, id: &str) -> Result<Option<Observation<T>>, ProviderError>
    where
        T: Kind<Self>,
        Self: Natives<T::Native, Endpoint = Endpoint>,
    {
        let Some(current) = Supplier::<T>::find(self, Lookup::Id(id)).await? else { return Ok(None) };
        let condition = self.unfinished::<T>(id).await?.map_or(current.condition, |_| Condition::Pending);
        Ok(Some(Observation { condition, ..current }))
    }

    pub async fn unfinished<T>(&self, id: &str) -> Result<Option<Operation>, ProviderError>
    where
        T: Kind<Self>,
        Self: Natives<T::Native, Endpoint = Endpoint>,
    {
        let path = Some(format!("/1.0/{}", T::ENDPOINT.at(id)?.join("/")));
        let is_worked_on = |task: &Task| task.resources.iter().flat_map(BTreeMap::values).flatten().any(|address| self.client.local_path(address) == path);
        let tasks = self.client.unfinished().await?.into_iter().filter(is_worked_on);
        Ok(tasks.min_by_key(|task| task.created_at).map(|task| Operation::new(task.id)))
    }
}

#[async_trait]
impl Scope for Project {
    fn provider(&self) -> Provider { PROVIDER }

    fn native_scope(&self, _: Option<&Location>) -> NativeScope { NativeScope { provider: PROVIDER.name(), location: Location::default() } }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(format!("{}/{}", self.client.host, self.client.project()))) }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> {
        let id = PROVIDER.decode::<String>(receipt)?;
        match self.client.find::<Background>(["operations", &id]).await? {
            None => Ok(Progress::Expired),
            Some(Background { status: Status::Success, .. }) => Ok(Progress::Finished),
            Some(Background { status, err, .. }) if status.is_final() || status == Status::Error => Ok(Progress::Failed { reason: format!("operation {id} ended with {status}: {err}") }),
            Some(_) => Ok(Progress::Pending { after: None }),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "Value", bound(deserialize = "N: DeserializeOwned"))]
pub struct Row<N> {
    pub id: String,
    pub etag: Option<HeaderValue>,
    pub native: N,
}

impl<N> Row<N> {
    pub fn below(self, holder: &str) -> Self { Self { id: format!("{holder}/{}", self.id), ..self } }
}

impl<N: DeserializeOwned> TryFrom<Value> for Row<N> {
    type Error = ProviderError;

    fn try_from(native: Value) -> Result<Self, ProviderError> {
        #[derive(Deserialize)]
        struct Named {
            #[serde(alias = "fingerprint")]
            name: String,
        }
        Ok(Self { id: PROVIDER.decode::<Named>(&native)?.name, etag: None, native: PROVIDER.decode(native)? })
    }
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
impl<N: DeserializeOwned + Clone + Send + Sync + 'static> Natives<Row<N>> for Project {
    type Endpoint = Endpoint;

    fn rows(&self, endpoint: Endpoint, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Row<N>, ProviderError>> { self.client.rows(endpoint.names.iter().copied(), [("recursion", "2")]) }

    async fn fetch(&self, endpoint: Endpoint, id: &str) -> Result<Option<Row<N>>, ProviderError> {
        let request = self.client.request(Method::GET, endpoint.at(id)?)?.query(endpoint.query);
        let Some(answer) = present(self.client.send(request).await)? else { return Ok(None) };
        let etag = answer.headers.get(ETAG).cloned();
        Ok(Some(Row { id: id.to_owned(), etag, native: answer.decode()? }))
    }

    async fn erase<T: Sync>(&self, endpoint: Endpoint, found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { self.client.delete(endpoint.at(&found.identity.id)?).await }
}
