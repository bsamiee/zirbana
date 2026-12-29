use core::time::Duration;
use std::collections::{HashMap, hash_map::Entry};
use std::sync::Arc;

use bytes::Bytes;
use http::header::WWW_AUTHENTICATE;
use http_auth::parse_challenges;
use oci_client::client::{Certificate, CertificateEncoding, ClientConfig, ClientProtocol};
use oci_spec::distribution::Reference;
use reqwest::Url;
use tokio::sync::OnceCell;

use crate::client::Client;
use crate::credentials::{Credential, CredentialError, Host};
use crate::errors::{Refusal, RegistryError};

// --- [VALUES] --------------------------------------------------------------------------

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) const READ_TIMEOUT: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    Http,
    Authority(String),
}

#[derive(derive_more::Debug, Default)]
pub(crate) struct Registry {
    login: Arc<OnceCell<Option<Credential>>>,
    token_service: Arc<OnceCell<Url>>,
    #[debug(skip)]
    transports: HashMap<Session, oci_client::Client>,
    #[debug(skip)]
    pub(crate) documents: HashMap<Reference, Arc<OnceCell<Document>>>,
}

pub(crate) struct Document {
    pub(crate) bytes: Bytes,
    pub(crate) credential: Option<Credential>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Session {
    pub(crate) credential: Option<Credential>,
    token_service: Option<Url>,
    read_timeout: Option<Duration>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub(crate) fn session(&self, host: &Host, credential: Option<Credential>, read_timeout: Option<Duration>) -> Session {
        let token_service = self.registries.lock().get(host).and_then(|registry| registry.token_service.get().cloned());
        Session { credential, token_service, read_timeout }
    }

    // --- [RECOVERY]

    pub(crate) async fn recover(&self, host: &Host, session: Session, sign_ins: usize, failure: RegistryError) -> Result<(Session, usize), RegistryError> {
        match (failure.refusal(), session, sign_ins) {
            (Some(Refusal::UntrustedTokenService), session @ Session { token_service: None, .. }, _) => {
                let known = Arc::clone(&self.registries.lock().entry(host.clone()).or_default().token_service);
                let origin = known.get_or_try_init(async || self.token_service(host).await.ok_or(failure)).await?;
                Ok((Session { token_service: Some(origin.clone()), ..session }, sign_ins))
            }
            (Some(Refusal::Unauthorized), session, 0 | 1) => match self.login(host, session.credential.as_ref()).await? {
                None => Err(failure),
                credential => Ok((Session { credential, ..session }, sign_ins + 1)),
            },
            (Some(Refusal::RateLimited), session @ Session { credential: None, .. }, 0) => Ok((Session { credential: self.login(host, None).await?, ..session }, 1)),
            _ => Err(failure),
        }
    }

    pub(crate) async fn login(&self, host: &Host, refused: Option<&Credential>) -> Result<Option<Credential>, CredentialError> {
        let lookup = {
            let mut registries = self.registries.lock();
            let registry = registries.entry(host.clone()).or_default();
            registry.transports.retain(|session, _| session.credential.is_none() || session.credential.as_ref() != refused);
            match registry.login.get() {
                Some(Some(known)) if Some(known) != refused => return Ok(Some(known.clone())),
                Some(_) => registry.login = Arc::default(),
                None => (),
            }
            Arc::clone(&registry.login)
        };
        let current = lookup.get_or_try_init(|| self.credentials().find(host)).await?;
        Ok(current.clone().filter(|credential| Some(credential) != refused))
    }

    async fn token_service(&self, host: &Host) -> Option<Url> {
        let certificates = self.authority(host).iter().map(reqwest::Certificate::try_from).collect::<Result<Vec<_>, _>>().ok()?;
        let client = reqwest::Client::builder().tls_certs_merge(certificates).connect_timeout(CONNECT_TIMEOUT).read_timeout(READ_TIMEOUT).build().ok()?;
        let (_, scheme) = self.protocol(host);
        let response = client.get(format!("{scheme}://{host}/v2/")).send().await.ok()?;
        let challenges = parse_challenges(response.headers().get(WWW_AUTHENTICATE)?.to_str().ok()?).ok()?;
        let (_, realm) = challenges.iter().flat_map(|challenge| &challenge.params).find(|(name, _)| name.eq_ignore_ascii_case("realm"))?;
        realm.to_unescaped().parse::<Url>().ok()?.join("/").ok()
    }

    // --- [TRANSPORTS]

    pub(crate) fn transport(&self, host: &Host, session: &Session) -> Result<oci_client::Client, RegistryError> {
        let mut registries = self.registries.lock();
        match registries.entry(host.clone()).or_default().transports.entry(session.clone()) {
            Entry::Occupied(transport) => Ok(transport.get().clone()),
            Entry::Vacant(transport) => {
                let (protocol, _) = self.protocol(host);
                let config = ClientConfig {
                    platform_resolver: None,
                    protocol,
                    extra_root_certificates: self.authority(host).into_iter().collect(),
                    trusted_token_origins: HashMap::from([(host.to_string(), session.token_service.iter().cloned().collect())]),
                    use_monolithic_push: true,
                    connect_timeout: Some(CONNECT_TIMEOUT),
                    read_timeout: session.read_timeout,
                    ..ClientConfig::default()
                };
                let client = oci_client::Client::try_from(config).map_err(|source| RegistryError::Client { source: Box::new(source) })?;
                Ok(transport.insert(client).clone())
            }
        }
    }

    fn protocol(&self, host: &Host) -> (ClientProtocol, &'static str) {
        match self.connections.get(host) {
            Some(Connection::Http) => (ClientProtocol::Http, "http"),
            None if host.is_loopback() => (ClientProtocol::Http, "http"),
            Some(Connection::Authority(_)) | None => (ClientProtocol::Https, "https"),
        }
    }

    fn authority(&self, host: &Host) -> Option<Certificate> {
        match self.connections.get(host)? {
            Connection::Authority(certificate) => Some(Certificate { encoding: CertificateEncoding::Pem, data: certificate.clone().into_bytes() }),
            Connection::Http => None,
        }
    }
}
