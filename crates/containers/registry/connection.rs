use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::sync::{Arc, nonpoison::Mutex};

use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
use futures::future::OptionFuture;
use http::header::{AUTHORIZATION, HeaderValue, RETRY_AFTER, WWW_AUTHENTICATE};
use http::{Method, StatusCode, Uri, request::Parts};
use http_body_util::BodyExt;
use oci_client::client::{ClientConfig, ClientProtocol};
use oci_client::errors::{OciDistributionError, OciEnvelope};
use oci_client::transport::{Body, BoxError, EffectiveUrl, Request, Response};
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use reqwest::{Certificate, Url, redirect::Policy};
use tokio::sync::{self, Semaphore};
use tower::service_fn;

use crate::connection::challenge::Challenge;
use crate::credentials::{Credential, Credentials, Host};
use crate::errors::RegistryError;
use crate::manifest::decode;

// --- [MODULES] -------------------------------------------------------------------------

mod challenge;
mod packages;

// --- [VALUES] --------------------------------------------------------------------------

const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    Http,
    Authority(String),
}

#[derive(Debug, Clone, Default)]
struct Session {
    login: Option<Credential>,
    challenge: Option<Challenge>,
    authorization: Option<HeaderValue>,
}

#[derive(Debug)]
pub(crate) struct Registry {
    pub(crate) host: Host,
    pub(crate) uploads: Semaphore = Semaphore::const_new(4),
    requests: Semaphore = Semaphore::const_new(16),
    origin: Url,
    reading: reqwest::Client,
    writing: reqwest::Client,
    signing: reqwest::Client,
    credentials: Option<Arc<dyn Credentials>>,
    login: sync::Mutex<Option<Credential>> = sync::Mutex::const_new(None),
    sessions: Mutex<HashMap<String, Arc<sync::Mutex<Session>>>>,
    indexes_referrers: AtomicBool = AtomicBool::new(false),
}

impl Registry {
    pub(crate) fn open(host: Host, connection: Option<&Connection>, credentials: Option<Arc<dyn Credentials>>) -> Result<Self, RegistryError> {
        const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
        const READ_TIMEOUT: Duration = Duration::from_mins(2);
        const WRITE_TIMEOUT: Duration = Duration::from_mins(10);
        let (scheme, authority) = match connection {
            Some(Connection::Http) => ("http", None),
            Some(Connection::Authority(certificates)) => ("https", Some(certificates)),
            None => ("https", None),
        };
        let address = Reference::with_tag(host.to_string(), String::new(), String::new());
        let origin = format!("{scheme}://{}/", address.resolve_registry()).parse::<Url>().map_err(|source| io::Error::new(ErrorKind::InvalidInput, source))?;
        let clients = || {
            let trusted = authority.map(|certificates| Certificate::from_pem_bundle(certificates.as_bytes())).transpose()?.unwrap_or_default();
            let client = |timeout| reqwest::Client::builder().user_agent(USER_AGENT).connect_timeout(CONNECT_TIMEOUT).read_timeout(timeout).tls_certs_merge(trusted.clone());
            Ok::<_, reqwest::Error>([client(READ_TIMEOUT).build()?, client(WRITE_TIMEOUT).build()?, client(READ_TIMEOUT).redirect(Policy::none()).build()?])
        };
        match clients() {
            Ok([reading, writing, signing]) => Ok(Self { host, origin, reading, writing, signing, credentials, sessions: Mutex::default(), .. }),
            Err(source) => Err(RegistryError::malformed(format!("the settings of the connection to registry `{host}`"), source)),
        }
    }

    pub(crate) fn protocol(self: &Arc<Self>, repository: &str) -> oci_client::Client {
        let (registry, repository) = (Arc::clone(self), Arc::<str>::from(repository));
        let protocol = match self.origin.scheme() {
            "http" => ClientProtocol::Http,
            _ => ClientProtocol::Https,
        };
        let config = ClientConfig { platform_resolver: None, protocol, max_listing_pages: 0, user_agent: USER_AGENT, ..ClientConfig::default() };
        let transport = service_fn(move |request: Request| {
            let (registry, repository) = (Arc::clone(&registry), Arc::clone(&repository));
            async move {
                let mut answer = registry.within_limit(registry.send(&repository, request).await?)?;
                answer.headers_mut().remove(WWW_AUTHENTICATE);
                Ok::<_, BoxError>(answer)
            }
        });
        oci_client::Client::new_with_transport(config, transport)
    }

    pub(crate) fn indexes_referrers(&self) -> bool { self.indexes_referrers.load(Ordering::Relaxed) }

    // --- [SIGN_IN]

    fn session(&self, repository: &str) -> Arc<sync::Mutex<Session>> { Arc::clone(self.sessions.lock().entry(repository.to_owned()).or_default()) }

    pub(crate) async fn reader(&self, repository: &str) -> Option<Credential> { self.session(repository).lock().await.login.clone() }

    async fn login(&self, refused: Option<&Credential>) -> Result<Option<Credential>, RegistryError> {
        let mut known = self.login.lock().await;
        if known.is_none() || known.as_ref() == refused {
            let finding = self.credentials.as_ref().map(|credentials| credentials.find(&self.host));
            *known = OptionFuture::from(finding).await.transpose()?.flatten();
        }
        Ok(known.clone().filter(|login| Some(login) != refused))
    }

    async fn send(&self, repository: &str, request: Request) -> Result<Response, BoxError> {
        const LOOKUPS: usize = 2;
        let (parts, body) = request.into_parts();
        let body = body.collect().await?.to_bytes();
        let session = self.session(repository);
        let mut sent = if self.is_own(&parts.uri) { session.lock().await.clone() } else { Session::default() };
        let mut answer = self.exchange(&parts, &body, sent.authorization.as_ref()).await?;
        for lookups in 0..=LOOKUPS {
            let Some(refusal) = self.refusal(&answer) else { break };
            let mut known = session.lock().await;
            let login = match lookups {
                0 => known.login.clone(),
                _ => match self.login(sent.login.as_ref()).await? {
                    None if sent.login.is_none() && refusal != StatusCode::TOO_MANY_REQUESTS =>
                        return Err(RegistryError::Unauthorized { host: self.host.clone(), repository: repository.to_owned() }.into()),
                    None => break,
                    other => other,
                },
            };
            let offered = Challenge::read(&answer).map(|offered| offered.joined(known.challenge.as_ref()));
            let next = Session { login, challenge: offered.or_else(|| known.challenge.clone()), authorization: None };
            let is_covered = (&known.login, &known.challenge) == (&next.login, &next.challenge);
            sent = if is_covered && known.authorization != sent.authorization { known.clone() } else { Session { authorization: self.authorization(&next).await?, ..next } };
            if sent.authorization.is_some() {
                known.clone_from(&sent);
                drop(known);
                answer = self.exchange(&parts, &body, sent.authorization.as_ref()).await?;
            }
        }
        Ok(answer)
    }

    fn refusal(&self, answer: &Response) -> Option<StatusCode> {
        let is_own = answer.extensions().get::<EffectiveUrl>().is_some_and(|EffectiveUrl(address)| self.is_own(address));
        Some(answer.status()).filter(|status| is_own && matches!(*status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS))
    }

    fn is_own(&self, address: &Uri) -> bool { address.to_string().parse::<Url>().is_ok_and(|address| address.origin() == self.origin.origin()) }

    // --- [REQUESTS]

    async fn exchange(&self, parts: &Parts, body: &Bytes, authorization: Option<&HeaderValue>) -> Result<Response, BoxError> {
        let client = match parts.method {
            Method::GET | Method::HEAD | Method::DELETE => &self.reading,
            _ => &self.writing,
        };
        let mut request = reqwest::Request::try_from(http::Request::from_parts(parts.clone(), body.clone()))?;
        request.headers_mut().extend(authorization.map(|header| (AUTHORIZATION, header.clone())));
        let _permit = self.requests.acquire().await?;
        let answer = client.execute(request).await?;
        let address = answer.url().as_str().parse::<Uri>()?;
        let mut answer = http::Response::from(answer).map(Body::wrap);
        answer.extensions_mut().insert(EffectiveUrl(address));
        self.indexes_referrers.fetch_or(answer.headers().contains_key("oci-subject"), Ordering::Relaxed);
        Ok(answer)
    }

    fn within_limit(&self, answer: Response) -> Result<Response, RegistryError> {
        match answer.status() {
            StatusCode::TOO_MANY_REQUESTS => {
                let seconds = answer.headers().get(RETRY_AFTER).and_then(|pause| pause.to_str().ok()?.parse().ok());
                Err(RegistryError::RateLimited { host: self.host.clone(), retry_after: seconds.map(Duration::from_secs) })
            }
            _ => Ok(answer),
        }
    }

    pub(crate) async fn delete(&self, repository: &str, manifest: &Digest) -> Result<(), RegistryError> {
        let address = format!("{}v2/{repository}/manifests/{manifest}", self.origin);
        let request = http::Request::delete(&address).body(Body::empty()).map_err(io::Error::other)?;
        self.accepted(&address, self.send(repository, request).await).await.map(drop)
    }

    async fn accepted(&self, address: &str, answer: Result<Response, BoxError>) -> Result<Bytes, RegistryError> {
        let refused = RegistryError::refused(&address);
        let broken = |broken: BoxError| refused(OciDistributionError::TransportError(broken));
        let answer = self.within_limit(answer.map_err(broken)?)?;
        let status = answer.status();
        let body = answer.into_body().collect().await.map_err(broken)?.to_bytes();
        if status.is_success() {
            return Ok(body);
        }
        Err(refused(match decode::<OciEnvelope>(address, &body) {
            Ok(envelope) => OciDistributionError::RegistryError { code: status.as_u16(), envelope, url: address.to_owned() },
            Err(_) => OciDistributionError::ServerError { code: status.as_u16(), url: address.to_owned(), message: String::from_utf8_lossy(&body).into_owned() },
        }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn repeated<T, F: Future<Output = Result<T, RegistryError>>>(mut attempt: impl FnMut() -> F) -> Result<T, RegistryError> {
    const LONGEST_PAUSE: Duration = Duration::from_mins(1);
    let pause = |failure: &RegistryError, planned: Option<Duration>| match failure {
        RegistryError::RateLimited { retry_after: Some(least), .. } => planned.filter(|_| *least <= LONGEST_PAUSE).map(|planned| planned.max(*least)),
        failure => planned.filter(|_| matches!(failure.kind(), ErrorKind::Interrupted | ErrorKind::ResourceBusy)),
    };
    (|| Box::pin(attempt())).retry(ExponentialBuilder::default().with_jitter()).adjust(pause).await
}
