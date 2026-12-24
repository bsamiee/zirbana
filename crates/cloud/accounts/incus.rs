use std::path::Path;

use async_trait::async_trait;
use reqwest::header::{ETAG, HeaderValue, IF_MATCH};
use reqwest::{Certificate, Identity, Method, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::http;
use crate::provider::{Operation, Progress, Provider};
use crate::resource::Location;
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Incus;

// --- [TYPES] ---------------------------------------------------------------------------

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

    pub async fn find<T>(&self, path: &[&str], query: &[(&str, &str)]) -> Result<Option<VersionedResource<T>>, ProviderError>
    where T: DeserializeOwned {
        match self.api.send(self.api.request(Method::GET, path.iter().copied())?.query(query)).await? {
            response
                if response.status == StatusCode::NOT_FOUND
                    && matches!(http::parse::<Failure>(&response.body), Ok(Failure { kind, error_code: 404, error }) if kind == "error" && !error.is_empty()) =>
                Ok(None),
            response => {
                let etag = response.headers.get(ETAG).cloned();
                response.decode::<Envelope<T>>().map(|answer| Some(VersionedResource { value: answer.metadata, etag }))
            }
        }
    }

    pub async fn submit(&self, method: Method, path: &[&str], etag: Option<HeaderValue>, body: Option<&impl Serialize>) -> Result<Option<Operation>, ProviderError> {
        let request = self.api.request(method, path.iter().copied())?;
        let request = match etag {
            Some(etag) => request.header(IF_MATCH, etag),
            None => request,
        };
        let request = match body {
            Some(body) => request.json(body),
            None => request,
        };
        let started = async {
            match self.api.send(request).await? {
                response if response.status == StatusCode::OK => Ok(None),
                response => response.decode::<Envelope<Background>>().map(|answer| Some(Operation::new(PROVIDER, answer.metadata.id.to_string().into()))),
            }
        };
        started.await.map_err(ProviderError::mutation)
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let id = operation.receipt::<Uuid>(PROVIDER)?;
        match self.find::<Background>(&["operations", &id.to_string()], &[]).await?.map(|found| found.value) {
            None => Ok(Progress::Expired),
            Some(found) if found.id != id => Err(ProviderError::sdk(PROVIDER, "identify the operation")(format!("requested {id}, received {}", found.id))),
            Some(Background { status_code: 100..=111 | 113..=199, .. }) => Ok(Progress::Pending { after: None }),
            Some(Background { status_code: 200, .. }) => Ok(Progress::Finished),
            Some(Background { status_code, err, .. }) => Ok(Progress::Failed { reason: format!("{id} returned {status_code}: {err}") }),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Project {
    pub client: Client,
    pub pool: Option<String>,
    pub location: Location,
}

impl Project {
    #[must_use]
    pub const fn new(client: Client, pool: Option<String>) -> Self { Self { client, pool, location: Location { region: None, zone: None } } }
}

#[async_trait]
impl Scope for Project {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.client.project().to_owned())) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

#[derive(Debug, Clone)]
pub struct VersionedResource<T> {
    pub value: T,
    pub etag: Option<HeaderValue>,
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
