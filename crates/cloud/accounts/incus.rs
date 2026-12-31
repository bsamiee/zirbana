use std::{borrow::Cow, collections::BTreeMap, path::Path};

use async_trait::async_trait;
use futures::{future::join, stream::BoxStream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp, fmt::rfc2822::DateTimeParser};
use reqwest::header::{DATE, ETAG, HeaderValue, IF_MATCH};
use reqwest::{Certificate, Identity, Method, StatusCode, Url};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, value::RawValue};
use uuid::Uuid;

use crate::errors::{self, ProviderError, present};
use crate::http::{self, Client, Protocol, Response};
use crate::natives::{self, Kind, Natives};
use crate::operations::{Operation, Progress};
use crate::orders::{Guarantees, Idempotency, Submission};
use crate::polling::uncontended;
use crate::provider::Provider;
use crate::resource::{Condition, Location, Lookup, NativeScope, Observation};
use crate::supplier::{Scope, Supplier};

// --- [VALUES] --------------------------------------------------------------------------

pub const PROVIDER: Provider = Provider::Incus;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANSWERS]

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
    (!is_foreign).ok_or_else(|| ProviderError::Unusable { provider: PROVIDER, defect: "an answer that is none of its API", resource: answer.call.to_string() })?;
    let answer = answer.accepted()?;
    let Envelope { metadata } = answer.decode()?;
    let opened = Response { body: answer.body.slice_ref(metadata.get().as_bytes()), ..answer };
    let started = (opened.status == StatusCode::ACCEPTED).then(|| opened.decode::<Background>()).transpose()?;
    Ok(Response { operation: started.map_or_default(Operation::from), ..opened })
}

#[derive(Deserialize)]
struct Background {
    id: String,
    #[serde(rename = "status_code")]
    status: Status,
    err: String,
}

impl From<Background> for Operation {
    fn from(Background { id, .. }: Background) -> Self { Self::new(format!("operations/{id}")) }
}

impl From<Background> for Progress {
    fn from(Background { id, status, err }: Background) -> Self {
        match status {
            Status::Success => Self::Finished,
            status if status.is_final() || status == Status::Error => Self::Failed { reason: format!("operation {id} ended with {status}: {err}") },
            _ => Self::Pending { after: None },
        }
    }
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
    pub pool: Option<String> = None,
    pub member: Option<String> = None,
}

impl Project {
    pub fn unix(socket: &Path, name: &str) -> Result<Self, ProviderError> {
        let http = http::builder().unix_socket(socket).build().map_err(ProviderError::sdk(PROVIDER, "open an HTTP client"))?;
        let mut project = Self::new(http, Url::parse("http://localhost").map_err(ProviderError::sdk(PROVIDER, "address the Unix socket"))?, name)?;
        project.client.host = socket.display().to_string();
        Ok(project)
    }

    pub fn https(endpoint: Url, identity: &[u8], authority: Option<&[u8]>, name: &str) -> Result<Self, ProviderError> {
        let identity = Identity::from_pem(identity).map_err(ProviderError::sdk(PROVIDER, "decode the client identity"))?;
        let roots = authority.map(Certificate::from_pem_bundle).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the server CA"))?;
        let http = http::builder().https_only(true).identity(identity).tls_certs_merge(roots.into_iter().flatten()).build().map_err(ProviderError::sdk(PROVIDER, "open an HTTPS client"))?;
        Self::new(http, endpoint, name)
    }

    pub fn new(http: reqwest::Client, mut endpoint: Url, name: &str) -> Result<Self, ProviderError> {
        endpoint.set_path("/1.0");
        endpoint.set_fragment(None);
        endpoint.query_pairs_mut().clear().append_pair("project", name);
        Ok(Self { client: Client::new(PROVIDER, http, endpoint)?.with_protocol(Protocol { open, .. }), .. })
    }

    pub fn name(&self) -> Cow<'_, str> { project_of(&self.client.endpoint) }

    // --- [SERVERS]

    pub fn local_path(&self, address: &str) -> Option<String> {
        let place = Url::parse("http://localhost").ok()?.join(address).ok()?;
        (project_of(&place) == self.name()).then(|| place.path().to_owned())
    }

    pub async fn tasks(&self) -> Result<Vec<Task>, ProviderError> {
        let by_status = self.client.get::<BTreeMap<String, Vec<Task>>>(["operations"], &[("recursion", "1")]).await?;
        Ok(by_status.into_values().flatten().filter(|task| task.class == Class::Task && !task.status.is_final()).collect())
    }

    pub async fn members(&self) -> Result<Vec<Member>, ProviderError> { self.client.list(["cluster", "members"], [("recursion", "1")]).await }

    pub async fn booted_at(&self, member: &str) -> Result<Option<Timestamp>, ProviderError> {
        let response = self.client.send(self.client.request(Method::GET, ["cluster", "members", member, "state"])?).await?;
        let answered_at = response.headers.get(DATE).and_then(|date| DateTimeParser::new().parse_timestamp(date.to_str().ok()?).ok());
        let MemberState { sysinfo } = response.decode()?;
        Ok(answered_at.and_then(|at| at.checked_sub(SignedDuration::from_secs(sysinfo.uptime)).ok()))
    }

    // --- [ORDERS]

    pub async fn order<T: Kind<Self>>(&self, request: &T::Request<'_>, owner: Uuid, body: impl Future<Output = Result<Value, ProviderError>>) -> Result<Submission, ProviderError>
    where Self: Natives<T::Native, Endpoint = Endpoint> {
        let id = T::id(self, request, owner)?.ok_or_else(|| PROVIDER.uncreatable(owner))?;
        let (unfinished, body) = join(self.unfinished::<T>(&id), body).await;
        if let Some(operation) = unfinished? {
            return Ok(Submission::new(id, operation));
        }
        let creation = self.client.request(Method::POST, T::ENDPOINT.at(&id)?.into_iter().dropping_back(1))?.query(&[("target", &self.member)]);
        self.client.change(creation, Some(&body?)).await.map(|answer| Submission::new(id, answer.operation))
    }

    pub async fn ordered<T: Kind<Self>>(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError>
    where Self: Natives<T::Native, Endpoint = Endpoint> {
        let id = T::id(self, request, owner)?.ok_or_else(|| PROVIDER.uncreatable(owner))?;
        let Some(current) = Supplier::<T>::find_by_id(self, &id).await? else { return Ok(None) };
        let condition = self.unfinished::<T>(&id).await?.map_or(current.condition, |_| Condition::Pending);
        Ok(Some(Observation { condition, ..current }))
    }

    pub async fn unfinished<T: Kind<Self>>(&self, id: &str) -> Result<Option<Operation>, ProviderError>
    where Self: Natives<T::Native, Endpoint = Endpoint> {
        let path = Some(format!("/1.0/{}", T::ENDPOINT.at(id)?.join("/")));
        let is_worked_on = |task: &Task| task.resources.iter().flat_map(BTreeMap::values).flatten().any(|address| self.local_path(address) == path);
        let tasks = self.tasks().await?.into_iter().filter(is_worked_on);
        Ok(tasks.min_by_key(|task| task.created_at).map(|task| Operation::new(format!("operations/{}", task.id))))
    }

    // --- [CHANGES]

    pub async fn update<T: Kind<Self>>(&self, method: Method, id: &str, etag: Option<HeaderValue>, body: &Value) -> Result<Operation, ProviderError>
    where Self: Natives<T::Native, Endpoint = Endpoint> {
        let etag = etag.ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        let request = self.client.request(method, T::ENDPOINT.at(id)?)?.header(IF_MATCH, etag);
        self.client.change(request, Some(body)).await.map(|answer| answer.operation)
    }

    pub async fn revise<T, N: Send>(&self, method: Method, found: &Observation<T>, change: impl Fn(N) -> Result<Option<Value>, ProviderError> + Send + Sync) -> Result<Operation, ProviderError>
    where
        T: Kind<Self, Native = Row<N>>,
        Self: Natives<Row<N>, Endpoint = Endpoint>,
    {
        let send = async || {
            let Row { id, etag, native } = T::current(self, found).await?;
            match change(native)? {
                Some(body) => self.update::<T>(method.clone(), &id, etag, &body).await,
                None => Ok(Operation::default()),
            }
        };
        uncontended(self.limits(), errors::Status::Changed, send).await
    }
}

#[async_trait]
impl Scope for Project {
    fn provider(&self) -> Provider { PROVIDER }

    fn native_scope(&self, _: Option<&Location>) -> NativeScope { NativeScope { provider: PROVIDER.name(), location: Location::default() } }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(format!("{}/{}", self.client.host, self.name()))) }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> { self.client.progress::<Background>(receipt).await }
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
    pub query: &'static [(&'static str, &'static str)] = &[],
}

impl natives::Endpoint for Endpoint {}

impl Endpoint {
    pub fn at(self, id: &str) -> Result<Vec<&str>, ProviderError> {
        let names = id.split('/').collect::<Vec<_>>();
        (names.len() == self.names.len()).ok_or_else(|| PROVIDER.refuse(id, "its ID names each resource that holds it, then the resource itself"))?;
        Ok(self.names.iter().zip(names).flat_map(|(collection, name)| collection.split('/').chain([name])).collect())
    }
}

impl<N: DeserializeOwned + Clone + Send + Sync + 'static> Natives<Row<N>> for Project {
    type Endpoint = Endpoint;

    fn guarantees(_: Endpoint) -> Guarantees { Guarantees { idempotency: Idempotency::Name, .. } }

    fn rows(&self, endpoint: Endpoint, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<Row<N>, ProviderError>> { self.client.rows(endpoint.names.iter().copied(), [("recursion", "2")]) }

    async fn fetch(&self, endpoint: Endpoint, id: &str) -> Result<Option<Row<N>>, ProviderError> {
        let request = self.client.request(Method::GET, endpoint.at(id)?)?.query(endpoint.query);
        let Some(answer) = present(self.client.send(request).await)? else { return Ok(None) };
        let etag = answer.headers.get(ETAG).cloned();
        Ok(Some(Row { id: id.to_owned(), etag, native: answer.decode()? }))
    }

    async fn erase<T: Sync>(&self, endpoint: Endpoint, found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { self.client.delete(endpoint.at(&found.identity.id)?).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn project_of(address: &Url) -> Cow<'_, str> { address.query_pairs().find_map(|(key, name)| (key == "project").then_some(name)).unwrap_or(Cow::Borrowed("default")) }
