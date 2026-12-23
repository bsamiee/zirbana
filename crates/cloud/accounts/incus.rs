use std::path::Path;

use reqwest::header::{ETAG, HeaderValue};
use reqwest::{Certificate, Identity, Method, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::http;
use crate::provider::{Progress, Provider};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    endpoint: Url,
    project: String,
}

impl Client {
    pub fn unix(socket: &Path, project: &str) -> Result<Self, ProviderError> {
        let http = http::builder().unix_socket(socket).build().map_err(ProviderError::Client)?;
        Self::new(http, Url::parse("http://localhost").map_err(ProviderError::sdk(PROVIDER, "bind the Unix socket URL"))?, project)
    }

    pub fn https(endpoint: Url, identity: &[u8], authority: Option<&[u8]>, project: &str) -> Result<Self, ProviderError> {
        let identity = Identity::from_pem(identity).map_err(ProviderError::sdk(PROVIDER, "decode the Incus client identity"))?;
        let roots = authority.map(Certificate::from_pem_bundle).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the Incus server CA"))?;
        let http = http::builder().https_only(true).identity(identity).tls_certs_merge(roots.into_iter().flatten()).build().map_err(ProviderError::Client)?;
        Self::new(http, endpoint, project)
    }

    pub fn new(http: reqwest::Client, mut endpoint: Url, project: &str) -> Result<Self, ProviderError> {
        (!endpoint.cannot_be_a_base() && endpoint.host().is_some()).ok_or_else(|| ProviderError::sdk(PROVIDER, "bind the API endpoint")("the endpoint must have a host and support path segments"))?;
        endpoint.set_path("/1.0");
        endpoint.set_fragment(None);
        endpoint.set_query(None);
        endpoint.query_pairs_mut().append_pair("project", project);
        Ok(Self { http, endpoint, project: project.to_owned() })
    }

    #[must_use]
    pub const fn project(&self) -> &str { self.project.as_str() }

    pub fn request(&self, method: Method, segments: &[&str]) -> Result<RequestBuilder, ProviderError> {
        let mut endpoint = self.endpoint.clone();
        match segments.iter().find(|&&segment| matches!(segment, "" | "." | "..")) {
            Some(segment) => Err(ProviderError::sdk(PROVIDER, "encode a path segment")(format!("{segment:?} cannot identify an API resource"))),
            None => {
                endpoint.path_segments_mut().map_err(|()| ProviderError::sdk(PROVIDER, "encode the API path")("the endpoint does not allow path segments"))?.extend(segments);
                Ok(self.http.request(method, endpoint))
            }
        }
    }

    pub async fn read<T>(&self, request: RequestBuilder) -> Result<T, ProviderError>
    where T: DeserializeOwned {
        http::read::<Envelope<T>>(PROVIDER, request).await.map(|answer| answer.metadata)
    }

    pub async fn find<T>(&self, segments: &[&str]) -> Result<Option<(T, Option<HeaderValue>)>, ProviderError>
    where T: DeserializeOwned {
        let response = http::send(PROVIDER, self.request(Method::GET, segments)?).await?;
        match response.status {
            StatusCode::NOT_FOUND => Ok(None),
            _ => {
                let etag = response.headers.get(ETAG).cloned();
                response.decode::<Envelope<T>>().map(|answer| Some((answer.metadata, etag)))
            }
        }
    }

    pub async fn find_named<T>(&self, segments: &[&str], name: &str, identity: impl FnOnce(&T) -> &str) -> Result<Option<(T, Option<HeaderValue>)>, ProviderError>
    where T: DeserializeOwned {
        match self.find::<T>(segments).await? {
            Some((resource, etag)) => match identity(&resource) {
                actual if actual == name => Ok(Some((resource, etag))),
                actual => Err(ProviderError::sdk(PROVIDER, "match the resource")(format!("requested {name}, received {actual}"))),
            },
            None => Ok(None),
        }
    }

    pub async fn submit(&self, request: RequestBuilder) -> Result<Option<OperationId>, ProviderError> {
        let response = http::send(PROVIDER, request).await.map_err(ProviderError::mutation)?;
        match response.status {
            StatusCode::OK => Ok(None),
            _ => response.decode::<Envelope<Operation>>().map(|answer| Some(OperationId { id: answer.metadata.id })).map_err(ProviderError::mutation),
        }
    }

    pub async fn start(&self, request: RequestBuilder) -> Result<OperationId, ProviderError> {
        self.submit(request).await?.ok_or_else(|| ProviderError::sdk(PROVIDER, "read the operation")("the response omitted an operation UUID").unconfirmed())
    }

    pub async fn operation(&self, operation: OperationId) -> Result<Progress, ProviderError> {
        let id = operation.id;
        let failed = ProviderError::sdk(PROVIDER, "complete the operation");
        match self.find::<Operation>(&["operations", &id.to_string()]).await? {
            None => Ok(Progress::Expired),
            Some((found, _)) if found.id != id => Err(ProviderError::sdk(PROVIDER, "match the operation ID")(format!("requested {id}, received {}", found.id))),
            Some((found, _)) => match found.status_code {
                100..=111 | 113..=199 => Ok(Progress::Pending),
                200 => Ok(Progress::Finished),
                401 => Err(failed(format!("{id} was cancelled"))),
                status => Err(failed(format!("{id} returned {status}: {}", found.err))),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationId {
    pub id: Uuid,
}

#[derive(Deserialize)]
struct Envelope<T> {
    metadata: T,
}

#[derive(Deserialize)]
struct Operation {
    id: Uuid,
    status_code: u16,
    err: String,
}
