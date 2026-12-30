use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::sync::{Arc, nonpoison::Mutex};

use backon::{ExponentialBuilder, Retryable};
use bytes::Bytes;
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
use tokio::time::Instant;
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

// --- [SESSIONS]

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Scope {
    repository: Arc<str>,
    mounted_from: Option<String>,
    method: Method,
}

impl Scope {
    fn new(repository: &Arc<str>, address: &Url, method: &Method) -> Self {
        let method = match method {
            &Method::HEAD => Method::GET,
            &(Method::POST | Method::PATCH) => Method::PUT,
            method => method.clone(),
        };
        let mounted_from = address.query_pairs().find_map(|(name, repository)| (name == "from").then(|| repository.into_owned()));
        Self { repository: Arc::clone(repository), mounted_from, method }
    }
}

#[derive(Debug, Clone)]
enum Account {
    Nobody,
    Anonymous,
    Login(Credential),
    OtherLogin(Credential),
}

impl Account {
    const fn login(&self) -> Option<&Credential> {
        match self {
            Self::Nobody | Self::Anonymous => None,
            Self::Login(login) | Self::OtherLogin(login) => Some(login),
        }
    }
}

#[derive(Debug, Clone)]
struct Session {
    account: Account = Account::Nobody,
    challenge: Option<Challenge> = None,
    authorization: Option<HeaderValue> = None,
    since: Instant,
}

impl Session {
    fn accepted(self) -> Self {
        match self.account {
            Account::OtherLogin(login) => Self { account: Account::Login(login), ..self },
            _ => self,
        }
    }
}

// --- [REGISTRIES]

#[derive(Debug)]
pub(crate) struct Registry {
    pub(crate) host: Host,
    pub(crate) uploads: Semaphore = Semaphore::const_new(4),
    requests: Semaphore = Semaphore::const_new(16),
    origin: Url,
    reading: reqwest::Client,
    writing: reqwest::Client,
    signing: reqwest::Client,
    credentials: Arc<dyn Credentials>,
    login: sync::Mutex<Option<Credential>> = sync::Mutex::const_new(None),
    sessions: Mutex<HashMap<Scope, Arc<sync::Mutex<Session>>>>,
    indexes_referrers: AtomicBool = AtomicBool::new(false),
}

impl Registry {
    pub(crate) fn open(host: Host, connection: Option<&Connection>, credentials: Arc<dyn Credentials>) -> Result<Self, RegistryError> {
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
            Err(source) => Err(RegistryError::Connection { host, source }),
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
            async move { registry.send(&repository, request).await }
        });
        oci_client::Client::new_with_transport(config, transport)
    }

    pub(crate) fn indexes_referrers(&self) -> bool { self.indexes_referrers.load(Ordering::Relaxed) }

    // --- [SIGN_IN]

    async fn signed(&self, scope: &Scope, parts: &Parts, body: &Bytes) -> Result<Response, BoxError> {
        let (started, shared) = (Instant::now(), self.session(scope));
        let mut session = shared.lock().await.clone();
        let mut answer = self.exchange(parts, body, session.authorization.as_ref()).await;
        while let Some(refusal) = self.refusal(&answer) {
            let mut current = shared.lock().await;
            if current.since > session.since {
                session.clone_from(&current);
            } else {
                let challenge = answer.as_ref().ok().and_then(Challenge::read).or_else(|| session.challenge.clone());
                let Some((account, challenge)) = self.successor(scope, refusal, &session, challenge.as_ref(), started).await?.zip(challenge) else { break };
                let authorization = self.authorization(&challenge, account.login()).await;
                session = Session { account, challenge: Some(challenge), authorization: None, since: Instant::now() };
                match authorization {
                    Ok(authorization) => session.authorization = Some(authorization),
                    Err(refused) => {
                        answer = Err(refused);
                        continue;
                    }
                }
                *current = session.clone().accepted();
            }
            drop(current);
            answer = self.exchange(parts, body, session.authorization.as_ref()).await;
        }
        answer
    }

    fn refusal(&self, answer: &Result<Response, BoxError>) -> Option<StatusCode> {
        let status = match answer {
            Ok(answer) => answer.extensions().get::<Url>().filter(|address| self.is_own(address)).map(|_| answer.status()),
            Err(failure) => match failure.downcast_ref::<RegistryError>() {
                Some(RegistryError::TokenService { status, .. }) => Some(*status),
                _ => None,
            },
        };
        status.filter(|status| matches!(*status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS))
    }

    async fn successor(&self, scope: &Scope, refusal: StatusCode, session: &Session, challenge: Option<&Challenge>, started: Instant) -> Result<Option<Account>, RegistryError> {
        match (refusal, &session.account) {
            (StatusCode::UNAUTHORIZED, Account::Nobody) if matches!(challenge, Some(Challenge::Bearer { .. })) => match scope.method {
                Method::GET => Ok(Some(Account::Anonymous)),
                _ => Ok(Some(self.login(None).await?.map_or(Account::Anonymous, Account::Login))),
            },
            (StatusCode::UNAUTHORIZED, account @ (Account::Anonymous | Account::Login(_))) if session.since < started => Ok(Some(account.clone())),
            (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, Account::Nobody | Account::Anonymous) => match self.login(None).await? {
                Some(login) => Ok(Some(Account::Login(login))),
                None => Err(RegistryError::Unauthorized { host: self.host.clone(), repository: scope.repository.to_string() }),
            },
            (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, Account::Login(refused)) => Ok(self.login(Some(refused)).await?.map(Account::OtherLogin)),
            (StatusCode::TOO_MANY_REQUESTS, Account::Nobody | Account::Anonymous) => Ok(self.login(None).await?.map(Account::Login)),
            _ => Ok(None),
        }
    }

    async fn login(&self, refused: Option<&Credential>) -> Result<Option<Credential>, RegistryError> {
        let is_other = |login: &Credential| refused.is_none_or(|refused| refused.basic() != login.basic());
        let mut known = self.login.lock().await;
        if !known.as_ref().is_some_and(is_other) {
            *known = self.credentials.find(&self.host).await?;
        }
        Ok(known.clone().filter(is_other))
    }

    pub(crate) async fn reader(&self, repository: &str) -> Option<Credential> {
        let scope = Scope { repository: repository.into(), mounted_from: None, method: Method::GET };
        self.session(&scope).lock().await.account.login().cloned()
    }

    fn session(&self, scope: &Scope) -> Arc<sync::Mutex<Session>> {
        Arc::clone(self.sessions.lock().entry(scope.clone()).or_insert_with(|| Arc::new(sync::Mutex::new(Session { since: Instant::now(), .. }))))
    }

    // --- [REQUESTS]

    async fn send(&self, repository: &Arc<str>, request: Request) -> Result<Response, BoxError> {
        let (parts, body) = request.into_parts();
        let body = body.collect().await?.to_bytes();
        let address = parts.uri.to_string().parse::<Url>()?;
        let answer = if self.is_own(&address) { self.signed(&Scope::new(repository, &address, &parts.method), &parts, &body).await? } else { self.exchange(&parts, &body, None).await? };
        let mut answer = self.within_limit(answer)?;
        answer.headers_mut().remove(WWW_AUTHENTICATE);
        Ok(answer)
    }

    async fn exchange(&self, parts: &Parts, body: &Bytes, authorization: Option<&HeaderValue>) -> Result<Response, BoxError> {
        let client = match parts.method {
            Method::GET | Method::HEAD | Method::DELETE => &self.reading,
            _ => &self.writing,
        };
        let mut request = reqwest::Request::try_from(http::Request::from_parts(parts.clone(), body.clone()))?;
        request.headers_mut().extend(authorization.map(|header| (AUTHORIZATION, header.clone())));
        let _permit = self.requests.acquire().await?;
        let answer = client.execute(request).await?;
        let address = answer.url().clone();
        let mut answer = http::Response::from(answer).map(Body::wrap);
        answer.extensions_mut().insert(EffectiveUrl(address.as_str().parse::<Uri>()?));
        answer.extensions_mut().insert(address);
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

    fn is_own(&self, address: &Url) -> bool { address.origin() == self.origin.origin() }

    pub(crate) async fn delete(&self, repository: &str, manifest: &Digest) -> Result<(), RegistryError> {
        let address = format!("{}v2/{repository}/manifests/{manifest}", self.origin);
        let request = http::Request::delete(&address).body(Body::empty()).map_err(io::Error::other)?;
        self.accepted(&address, self.send(&repository.into(), request).await).await.map(drop)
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
